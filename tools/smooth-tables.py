#!/usr/bin/env python3
"""Compares the game's own morph manager state between two runs of the fps-unlock mod.

    python3 -I tools/smooth-tables.py RUN_A RUN_B      # A/B: the UV change off and on, same scenario
    python3 -I tools/smooth-tables.py RUN              # one run: the mod's writes were put back exactly

Each RUN is a folder with `smooth.tsv.side.tsv` (YUTA_FPS_UNLOCK_SMOOTH_TRACE). On tick frames the mod writes
two `tab` lines: `start` (after it put its between-tick writes back, before the game's update) and `end` (after the
game's update, before the mod's placing): a hash of every weight and UV slot of g_MorphManager's four tables.

With two runs: the `end` hashes, tick by tick, from each run's first tick with a populated manager (the load before
it registers no slots and may take a tick more in one run), compared one for one up to the shorter run. Equal on
every tick = the game computed the same state.
With one run: each `start` against the `end` of the tick frame before it (the load that fills the tables is left out); equal = the restore was exact.
"""
import sys
from pathlib import Path


def load(run):
    rows = []
    for line in (Path(run) / "smooth.tsv.side.tsv").read_text(encoding="utf-8").splitlines()[1:]:
        c = line.split("\t")
        if len(c) >= 6 and c[2] == "tab":
            rows.append((int(c[0]), c[3], c[4], int(c[5])))
    return rows


def ends(rows):
    return [(h, n) for _, phase, h, n in rows if phase == "end"]


def main(argv):
    if len(argv) == 3:
        a, b = ends(load(argv[1])), ends(load(argv[2]))
        a = a[next((i for i, x in enumerate(a) if x[1] > 0), len(a)):]
        b = b[next((i for i, x in enumerate(b) if x[1] > 0), len(b)):]
        if not a or not b:
            print("no tick with a populated manager in a run: nothing to compare (the scene registers no morph entries)")
            return 0
        n = min(len(a), len(b))
        bad = [i for i in range(n) if a[i] != b[i]]
        print(f"ticks compared {n} (runs have {len(a)} and {len(b)}); differing {len(bad)}; "
              f"slots per tick {min(x[1] for x in a)}..{max(x[1] for x in a)}; distinct states in the first run {len({x[0] for x in a})}")
        if bad:
            print("first differing ticks:", bad[:20])
        return 1 if bad else 0
    if len(argv) == 2:
        rows = load(argv[1])
        last_end, last_n = None, 0
        pairs = bad = 0
        for _, phase, h, n in rows:
            if phase == "start" and last_end is not None and n > 0 and last_n > 0:
                pairs += 1
                bad += h != last_end
            if phase == "end":
                last_end, last_n = h, n
        print(f"tick frames {sum(1 for r in rows if r[1] == 'end')}; start-after-end pairs {pairs}; differing {bad}")
        return 1 if bad else 0
    print(__doc__)
    return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv))
