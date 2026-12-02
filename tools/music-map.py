#!/usr/bin/env python3
"""Music id -> FMOD event map of FFX.exe, with who uses each id
(docs/formats/music-map.md).

usage: music-map.py <ffx.exe> <scan.json> > map.md       ($FFX_GAME_DIR set)

<scan.json> is the output of music-script-scan.py. Reads, from the game
folder: FFX.exe (`g_FmodMusic_EventByMusicId`, 0xb6 i32 at 0x00b4f1c8),
`ffx_music.fev` (event order = STRR order, checked against the LGCY events),
the 397 `.ebp` headers (music word at sound table +0x38). Writes Markdown.
Python 3, standard library only. Prints names and ids only.
"""
import collections, json, os, struct, subprocess, sys

exe, scan = sys.argv[1], sys.argv[2]
game = os.environ["FFX_GAME_DIR"]
vbf = os.path.join(game, "data", "FFX_Data.vbf")


def cat(p):
    return subprocess.run([exe, "vbf", "cat", vbf, p], capture_output=True, check=True).stdout


# FMOD event names, in event order
fev = cat("ffx_data/gamedata/ps3data/sound_pc/music/ffx_music.fev")
i = fev.find(b"STRR"); b = i + 8
n = struct.unpack_from("<I", fev, b)[0]
offs = struct.unpack_from("<%dI" % n, fev, b + 4); base = b + 4 + 4 * n
strr = [fev[base + o:fev.index(b"\0", base + o)].decode() for o in offs]
events = strr[2:2 + 89]
assert strr[1] == "music"

# the id table in FFX.exe
img = open(os.path.join(game, "FFX.exe"), "rb").read()
va = 0x00B4F1C8  # .data: rva 0x80a000.. file 0x80a000 - see below
pe = struct.unpack_from("<I", img, 0x3C)[0]
nsec = struct.unpack_from("<H", img, pe + 6)[0]
osz = struct.unpack_from("<H", img, pe + 20)[0]
tbl = None
for k in range(nsec):
    o = pe + 24 + osz + 40 * k
    vs, rva, rs, rp = struct.unpack_from("<IIII", img, o + 8)
    if rva <= va - 0x400000 < rva + rs:
        tbl = struct.unpack_from("<182i", img, rp + va - 0x400000 - rva)
assert tbl

# the shipped scripts' music calls
S = json.load(open(scan))
kind = lambda f: "mon" if "/battle/mon/" in f else "field"
uses = collections.defaultdict(lambda: collections.defaultdict(set))  # id -> role -> {script}
dyn = collections.defaultdict(set)
for f, calls in S.items():
    nm = os.path.basename(f).rsplit(".", 1)[0]
    for nid, name, role, arg in calls:
        if role == "vol" or name.startswith("MusicTempo"):
            continue
        if isinstance(arg, int):
            uses[arg][role].add(nm)
        elif role in ("play", "load"):
            dyn[nm].add(name)

# event header music words
hdr = collections.defaultdict(list)
for line in subprocess.run([exe, "script", "list"], capture_output=True, text=True).stdout.split():
    if not line.endswith(".ebp"):
        continue
    d = cat(line)
    h = struct.unpack_from("<I", d, 4)[0]
    off = struct.unpack_from("<I", d, h + 0x2C)[0]
    if off:
        w = struct.unpack_from("<I", d, h + off + 0x38)[0]
        if w & 0x80000000:
            hdr[w & 0xFFFF].append((os.path.basename(line)[:-4], (w >> 16) & 0x7FFF))

# battle and event code: ids fixed in FFX.exe (scan of calls with a literal)
CODE = {16: "battle music slot (Atel_BattleMusicStep 0x00862470: SndMusicStop/ReplayPointClear 0x10)",
        138: "victory fanfare (0x8a; battle end, 0x00862575 0x0086da6f 0x00872dcd 0x008baf4e)",
        140: "game over (0x8c; battle end, docs/formats/battle.md)"}

# the Luca sphere theater's track list (lchb1200 shared data, V18): 92 ids from "130, 48, 161"
lc = cat("ffx_ps2/ffx/master/jppc/event/obj/lc/lchb1200/lchb1200.ebp")
j = lc.find(bytes([130, 48, 161]))
jukebox = {m: k + 1 for k, m in enumerate(lc[j:j + 92])}
DEBUG = ("test", "dbg_", "scene", "full_", "cn_", "psv", "200thunder", "loopdemo", "gameover")
is_dbg = lambda s: s.startswith(DEBUG)

ev_ids = collections.defaultdict(list)
for mid, e in enumerate(tbl):
    if e >= 0:
        ev_ids[e].append(mid)

print("| Event | Name | Music id(s) | Field scripts (play/load) | Event header | Code | Theater |")
print("|---|---|---|---|---|---|---|")
noid, dbg_only, jb_only = [], [], []
for e, name in enumerate(events):
    ids = ev_ids.get(e, [])
    if not ids:
        noid.append((e, name)); continue
    fs, hs, cs, jb = set(), [], [], []
    for mid in ids:
        for role in ("play", "load"):
            fs |= uses[mid].get(role, set())
        hs += [x[0] for x in hdr.get(mid, ())]
        if mid in CODE: cs.append(CODE[mid].split(" (")[0])
        if mid in jukebox: jb.append("M%02d" % jukebox[mid])
    real = {x for x in fs if not is_dbg(x)} | set(hs) | set(cs)
    if not real:
        (dbg_only if (fs or hs) else jb_only).append((e, name, ids, sorted(fs), jb))
    cut = lambda L: ", ".join(sorted(L)[:6]) + (" +%d" % (len(L) - 6) if len(L) > 6 else "")
    print("| %d | `%s` | %s | %s | %s | %s | %s |" % (e, name, ", ".join(map(str, ids)), cut(fs) or "-", cut(hs) or "-", ", ".join(cs) or "-", ", ".join(jb) or "-"))
print()
print("Events no music id maps to:", ", ".join("%d `%s`" % x for x in noid) or "none")
print("Events started only by debug or test scripts:", "; ".join("%d `%s` (ids %s, %s%s)" % (e, n, i, ", ".join(f), ", theater " + ",".join(j) if j else "") for e, n, i, f, j in dbg_only) or "none")
print("Events no script, header or code starts (reached only through the Luca theater list):", "; ".join("%d `%s` (id %s, %s)" % (e, n, i, ",".join(j) or "not in the list") for e, n, i, f, j in jb_only) or "none")
mapped = [m for m, e in enumerate(tbl) if e >= 0]
rng, st = [], mapped[0]
for a, b2 in zip(mapped, mapped[1:] + [None]):
    if b2 != a + 1:
        rng.append("%d" % st if st == a else "%d-%d" % (st, a)); st = b2
print("Ids with an event (%d of 182): %s" % (len(mapped), ", ".join(rng)))
print("Ids sharing an event:", "; ".join("%s -> %d" % (ids, e) for e, ids in sorted(ev_ids.items()) if len(ids) > 1))
print()
print("Ids with a literal use but no event:", sorted(m for m in uses if (m >= 182 or tbl[m] < 0) and m != 256))
print("Scripts that start music from a variable:", ", ".join(sorted(dyn)))
