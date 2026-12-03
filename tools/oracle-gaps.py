#!/usr/bin/env python3
"""Hooks that no ffx-oracle test names: a first cut at where a port has no
parity test.

A hook counts as named when any file under crates/ffx-oracle holds its
address as a hex literal (underscores ignored), its `ffx.sym` name, or the
last path segment of the Rust function its shim calls (seven letters or
more). Tests that reach a port through a table, a loop over addresses or a
parent function are named by none of these, so the list overstates the
gaps: read each entry's callers before writing a test.

  tools/oracle-gaps.py                counts per port crate
  tools/oracle-gaps.py --crate PREFIX the hooks whose port path starts with PREFIX
"""
import argparse
import collections
import csv
import io
import pathlib
import re
import subprocess
import sys

REPO = pathlib.Path(__file__).resolve().parent.parent


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--crate")
    args = ap.parse_args()
    out = subprocess.run([sys.executable, str(REPO / "tools/hook-map.py")], check=True,
                         capture_output=True, text=True, encoding="utf-8",
                         env={**__import__("os").environ, "PYTHONUTF8": "1"}).stdout
    rows = list(csv.DictReader(io.StringIO(out), delimiter="\t"))
    src = "\n".join(p.read_text(encoding="utf-8", errors="ignore")
                    for p in (REPO / "crates/ffx-oracle").rglob("*.rs"))
    norm = re.sub(r"(?<=[0-9a-fA-F])_(?=[0-9a-fA-F])", "", src).lower()
    hexes = {int(h, 16) for h in re.findall(r"0x([0-9a-f]{6,8})\b", norm)}
    idents = set(re.findall(r"[a-z_0-9]{4,}", norm))
    gaps = []
    for r in rows:
        if int(r["address"], 16) in hexes or r["name"].lower() in idents:
            continue
        tail = r["port"].split("::")[-1].lower()
        if len(tail) >= 7 and tail in idents and tail not in ("listed", "bridge"):
            continue
        gaps.append(r)
    if args.crate:
        for r in gaps:
            if r["port"].startswith(args.crate):
                print(r["address"], r["name"], r["port"], sep="\t")
        return
    print(f"{len(rows)} hooks, {len(gaps)} named by no oracle test")
    for k, n in collections.Counter(r["port"].split("::")[0] for r in gaps).most_common():
        print(f"{n:6}  {k}")


if __name__ == "__main__":
    main()
