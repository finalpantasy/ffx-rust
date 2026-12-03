#!/usr/bin/env python3
"""Scan every shipped script (`ffx script disasm`) for the music natives and
the music id each call passes (docs/formats/music-map.md).

usage: music-script-scan.py <ffx.exe> <out.json>      ($FFX_GAME_DIR set)

For every native that takes a music id first, the id is the literal `pushimm`
that pushed it (arguments are pushed in order, so for an n-argument native it
is the n-th instruction back); anything else (a variable, an expression) is
recorded as "dyn" with the instruction that pushed it.
"""
import json, re, subprocess, sys

# native id -> (name, argument count, role)
NATIVES = {
    0x0102: ("MusicLoad", 1, "load"),
    0x0104: ("MusicPlay", 1, "play"),
    0x0166: ("MusicStart", 1, "play"),
    0x017C: ("MusicMultiStart", 1, "play"),
    0x017D: ("MusicMultiStart2", 1, "play"),
    0x017E: ("MusicCrossStart", 2, "play"),
    0x01E7: ("MusicPhraseStart", 2, "play"),
    0x0103: ("MusicClearIfTrack", 1, "stop"),
    0x016D: ("MusicStop", 1, "stop"),
    0x01F8: ("MusicFadeOutTrack", 2, "stop"),
    0x016A: ("MusicVolumeDirect", 2, "vol"),
    0x016B: ("MusicVolumeTranslate", 3, "vol"),
    0x0185: ("MusicTempoTranslate", 2, "vol"),
    0x0187: ("MusicPitchTranslate", 3, "vol"),
}
PUSH = re.compile(r"^\s+(push\w*)\s*(.*?)\s*(;.*)?$")
FUNC = re.compile(r"^\s+func_facc\s+0x([0-9a-fA-F]+)")


def scan(text):
    out = []
    ins = []  # instruction lines of the current worker, in order
    for line in text.splitlines():
        s = line.strip()
        if not s or s.endswith(":") or s.startswith(";") or s.startswith("worker"):
            if s.startswith("worker") or s.endswith(":"):
                pass
            continue
        m = FUNC.match(line)
        if m:
            nid = int(m.group(1), 16)
            if nid in NATIVES:
                name, n, role = NATIVES[nid]
                a = ins[-n] if len(ins) >= n else ""
                mm = re.match(r"pushimm\s+(-?\d+)", a)
                out.append((nid, name, role, int(mm.group(1)) if mm else "dyn:" + a))
        ins.append(s)
        if len(ins) > 8:
            ins.pop(0)
    return out


def main():
    exe, dest = sys.argv[1], sys.argv[2]
    paths = subprocess.run([exe, "script", "list"], capture_output=True, text=True, check=True).stdout.split()
    res = {}
    for p in paths:
        t = subprocess.run([exe, "script", "disasm", p], capture_output=True, text=True).stdout
        r = scan(t)
        if r:
            res[p] = r
    json.dump(res, open(dest, "w"))
    print(len(paths), "scripts,", sum(len(v) for v in res.values()), "music calls in", len(res))


main()
