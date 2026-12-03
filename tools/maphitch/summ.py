#!/usr/bin/env python3
"""Per-load stats of trans.py runs; standard library only.   python -I summ.py RUN [RUN ...]"""
import json
import sys
from pathlib import Path

for run in sys.argv[1:]:
    r = json.loads((Path(run) / "result.json").read_text(encoding="utf-8"))
    print(f"{run}: ok={r['ok']} error={r.get('error')} extra={r.get('env_extra')}")
    for l in r["loads"]:
        print("  slot {slot:>3} flips {flips:>5} p50 {p50:6.2f} p95 {p95:6.2f} p99 {p99:6.2f} max {max:7.1f} "
              ">25 {over25:>3} lost {lost_ms:7.1f} last_long {last_long_ms:7.0f} ticks {ticks}".format(**l))
