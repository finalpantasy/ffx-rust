#!/usr/bin/env python3
"""Print the battle kit's summary line (docs/harness.md, "Battle kit") of each log as JSON.

    python -I tools/battlekit/parse_summary.py LOG...

One JSON object per log (`{"log": ..., "summaries": [{key: value, ...}, ...]}`); a log with
no summary line gets an empty list. Exit status 1 when no log had one.
"""
import json
import sys

MARK = "battlekit: summary"


def parse_text(text):
    out = []
    for line in text.splitlines():
        at = line.find(MARK)
        if at < 0:
            continue
        pairs = (kv.split("=", 1) for kv in line[at + len(MARK):].split() if "=" in kv)
        out.append({k: v for k, v in pairs})
    return out


def main(argv):
    found = False
    for path in argv:
        with open(path, encoding="utf-8", errors="replace") as f:
            s = parse_text(f.read())
        found = found or bool(s)
        print(json.dumps({"log": path, "summaries": s}))
    return 0 if found else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
