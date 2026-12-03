"""Per-cycle summary of a soak run: python -I fpscheck.py RUN_DIR... (the min and median fps of the moving windows, the swf draws kept and the memory)."""
import json, os, re, statistics, sys

# a bare TAG is looked up in $RUNS (default $WS/asyncfix-runs, as in run.sh)
RUNS = os.environ.get("RUNS") or os.path.join(os.environ.get("WS", "A:/dev/ffx-rust-claude"), "asyncfix-runs")

for d in sys.argv[1:]:
    p = d if os.path.isdir(d) else os.path.join(RUNS, d)
    r = json.load(open(p + "/result.json")) if os.path.exists(p + "/result.json") else {"soak": json.load(open(p + "/soak_partial.json"))}
    s = r["soak"]
    fps = []
    kept = drawn = 0
    for c in s["cycles"]:
        m = re.search(r"updates_per_s [\d.]+ flip_returns \d+ flip_returns_per_s ([\d.]+)", c.get("move_pacing", ""))
        if m:
            fps.append(float(m.group(1)))
        ft = c.get("ft", "")
        k = re.search(r"tally swf_draw_kept (\d+)", ft)
        n = re.search(r"wait render swf_draw 0x0 - (\d+)", ft)
        kept += int(k.group(1)) if k else 0
        drawn += int(n.group(1)) if n else 0
    mem = [m[2] for m in s["mem"]]
    print(f"{os.path.basename(p)}: cycles {len(s['cycles'])} secs {s.get('secs')} fps min {min(fps):.0f} median {statistics.median(fps):.0f} last3 {[round(x) for x in fps[-3:]]}"
          f" | swf draws {drawn} kept {kept} | private MB start {mem[0]} end {mem[-1]} max {max(mem)} | stalls {len(s['stalls'])} errors {len(s['errors'])}")
