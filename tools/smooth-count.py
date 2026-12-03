#!/usr/bin/env python3
"""Counts, per motion kind, how many drawn frames repeat the frame before (stepping) and how many advance.

    python3 -I tools/smooth-count.py OUT_DIR [segment ...]

OUT_DIR holds `smooth.tsv` (the fps-unlock mod's YUTA_FPS_UNLOCK_SMOOTH_TRACE: what the renderer was handed
each frame), `framehash.tsv` (FFX_HOST_GFX_FRAMEHASH: a hash of each presented picture) and `result.json`
(`segments`: line ranges of each scene). The world ticks 30 times a second, so the frames are cut into windows at
the frames that ran a tick. A window in which a value changed at all is a moving window; in it, a value stepping
at 30 Hz changes once (about 1 frame in 5 at 144 fps), a smooth one on every frame. The table gives, per value, the
moving windows' frames, the frames that advanced, and the percentage (100 is smooth).
"""
import json
import sys
from pathlib import Path


def read_tsv(path):
    rows = [l.rstrip("\n").split("\t") for l in Path(path).read_text(encoding="utf-8").splitlines()]
    return rows[0], rows[1:]


def windows(ticks):
    """Index ranges [a, b) of frames from one tick frame to the next."""
    cuts = [i for i, t in enumerate(ticks) if t > 0]
    return [(cuts[k], cuts[k + 1]) for k in range(len(cuts) - 1)]


EPS = 1e-3  # world units or degrees: the interpolation's own float noise is far below


def advance(values, wins, eps=EPS):
    """values: tuples of floats. A change is any element moving more than EPS."""
    frames = adv = 0
    for a, b in windows_iter(wins):
        seg = values[a:b + 1]
        changes = sum(1 for x, y in zip(seg, seg[1:]) if max(abs(p - q) for p, q in zip(x, y)) > eps)
        if changes == 0:
            continue
        frames += b - a
        adv += changes
    return frames, adv


def windows_iter(wins):
    return wins


MORPH = {}
SLOTS = {}  # frame -> (entries, weight sum, UV scroll sum) of the morph manager's tables as the update will read them


def load_morph(path):
    """Per frame, the sum of the morph weights the game was handed (the side file of the mod's trace)."""
    if not path.exists():
        return
    for line in path.read_text(encoding="utf-8").splitlines()[1:]:
        c = line.split("	")
        if len(c) > 4 and c[2] == "morph":
            MORPH[int(c[0])] = MORPH.get(int(c[0]), 0.0) + float(c[4])
        elif len(c) > 5 and c[2] == "slots":
            SLOTS[int(c[0])] = (int(c[3]), float(c[4]), float(c[5]))


def table(rows, name):
    ticks = [int(r[4]) for r in rows]
    ms = [float(r[1]) for r in rows]
    wins = windows(ticks)
    secs = (ms[-1] - ms[0]) / 1000 if len(ms) > 1 else 0
    kinds = {k: sum(1 for r in rows if r[2] == k) for k in sorted({r[2] for r in rows})}
    out = [f"{name}: {len(rows)} frames, {sum(ticks)} ticks = {30 * len(rows) / max(sum(ticks), 1):.1f} frames per 30 ticks, "
           f"kinds {kinds}, part matrix on {sum(1 for r in rows if r[6] == '1')}, movie on {sum(1 for r in rows if r[7] == '1')}"]
    f = lambda r, *ix: tuple(float(r[i]) for i in ix)  # noqa: E731
    side = [("morph weights set", 15), ("material UVs set", 16)]
    out.append("  per frame, mean calls of the field code: " + ", ".join(
        f"{n} {sum(float(r[i]) for r in rows) / len(rows):.2f}" for n, i in side))
    streams = {"camera": [f(r, 9, 10, 11, 12, 13) for r in rows], "uv.drawn": [f(r, 17) for r in rows]}
    if MORPH and all(int(r[0]) in MORPH or int(r[0]) < 6000 for r in rows) and int(rows[-1][0]) < 6000:
        streams["morph.sum"] = [(MORPH.get(int(r[0]), 0.0),) for r in rows]
    if SLOTS and all(int(r[0]) in SLOTS for r in rows):
        streams["slots.weights"] = [(SLOTS[int(r[0])][1],) for r in rows]
        streams["slots.uvscroll"] = [(SLOTS[int(r[0])][2],) for r in rows]
        out.append(f"  morph manager entries in the tables: {max(SLOTS[int(r[0])][0] for r in rows)}")
    nchr = max((int(r[18]) for r in rows), default=0)
    for k in range(min(nchr, 8)):
        base = 19 + 7 * k
        if all(len(r) > base + 6 for r in rows):
            streams[f"chr{k}.root"] = [f(r, base + 1, base + 2, base + 3, base + 4) for r in rows]
            streams[f"chr{k}.bones"] = [f(r, base + 5, base + 6) for r in rows]
    for s, v in streams.items():
        fr, a = advance(v, wins, 1e-6 if s in ("uv.drawn", "morph.sum", "slots.weights", "slots.uvscroll") else EPS)
        if fr:
            out.append(f"  {s:12s} moving frames {fr:6d}  advanced {a:6d}  {100 * a / fr:5.1f}%")
    return chr(10).join(out)


def hash_table(rows, name):
    h = [r[2] for r in rows]
    ms = [float(r[1]) for r in rows]
    secs = (ms[-1] - ms[0]) / 1000 if len(ms) > 1 else 0
    changed = sum(1 for x, y in zip(h, h[1:]) if x != y)
    return (f"{name}: picture changed on {changed} of {max(len(h) - 1, 0)} presents "
            f"({100 * changed / max(len(h) - 1, 1):.1f}%), {len(h) / secs if secs else 0:.1f} presents/s")


def main():
    out = Path(sys.argv[1])
    only = set(sys.argv[2:])
    segs = json.loads((out / "result.json").read_text(encoding="utf-8"))["segments"]
    _, srows = read_tsv(out / "smooth.tsv")
    load_morph(out / "smooth.tsv.side.tsv")
    _, hrows = read_tsv(out / "framehash.tsv") if (out / "framehash.tsv").exists() else (None, [])
    for name, seg in segs.items():
        if only and name not in only:
            continue
        a, b = seg["smooth"]
        if b - a > 3:
            print(table(srows[a:b], name))
        a, b = seg["hash"]
        if hrows and b - a > 3:
            print(hash_table(hrows[a:b], name))


if __name__ == "__main__":
    main()
