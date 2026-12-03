#!/usr/bin/env python3
"""Compare the lockstep shots of two trans.py runs; standard library, numpy used when installed.

    python -I shotdiff.py RUN_A RUN_B

For every shot-L-TTTT.bmp both runs have: the pixel count that differs, the largest channel
difference, and whether the files are byte-identical. Exit 0 when every pair is identical. Two runs of
the same build on the real clock do not give identical shots, so a difference is not a finding by itself.
Example (2026-12-02, 4K, runs ab-A1 and ab-A2 of the same build, shot-0-*.bmp): none of the 5 shots is
identical (ticks 4 and 12: all 8,294,400 pixels differ; ticks 24, 48 and 96: 2.3-2.5 million). Without numpy a pair of 4K shots takes minutes: rows
that match are skipped, but a differing row is compared pixel by pixel.
"""
import struct
import sys
from pathlib import Path

try:
    import numpy as np
except ImportError:
    np = None


def read_bmp(path):
    b = Path(path).read_bytes()
    off = struct.unpack_from("<I", b, 10)[0]
    w, h, _planes, bpp = struct.unpack_from("<iiHH", b, 18)
    top_down = h < 0
    h = abs(h)
    px = bpp // 8
    row = (w * px + 3) & ~3
    return w, h, px, [b[off + (y * row):off + (y * row) + w * px] for y in range(h)], top_down


def main():
    a, b = Path(sys.argv[1]), Path(sys.argv[2])
    names = sorted(p.name for p in a.glob("shot-*.bmp") if (b / p.name).exists())
    bad = 0
    for n in names:
        pa, pb = (a / n).read_bytes(), (b / n).read_bytes()
        if pa == pb:
            print(f"{n}: identical")
            continue
        wa, ha, px, ra, _ = read_bmp(a / n)
        wb, hb, _, rb, _ = read_bmp(b / n)
        if (wa, ha) != (wb, hb):
            print(f"{n}: sizes differ {wa}x{ha} vs {wb}x{hb}")
            bad += 1
            continue
        if np is not None:
            ia = np.array([np.frombuffer(r, np.uint8) for r in ra]).astype(np.int16)
            ib = np.array([np.frombuffer(r, np.uint8) for r in rb]).astype(np.int16)
            step = np.abs(ia - ib).reshape(ha, wa, px)
            diff, worst = int((step.max(axis=2) > 0).sum()), int(step.max())
            print(f"{n}: {diff} of {wa * ha} pixels differ, largest channel step {worst}")
            bad += 1
            continue
        diff = worst = 0
        for ya, yb in zip(ra, rb):
            if ya == yb:
                continue
            for x in range(wa):
                pa_, pb_ = ya[x * px:x * px + px], yb[x * px:x * px + px]
                if pa_ != pb_:
                    diff += 1
                    worst = max(worst, max(abs(p - q) for p, q in zip(pa_, pb_)))
        print(f"{n}: {diff} of {wa * ha} pixels differ, largest channel step {worst}")
        bad += 1
    print(f"{len(names)} shots, {bad} differ")
    return 1 if bad or not names else 0


if __name__ == "__main__":
    sys.exit(main())
