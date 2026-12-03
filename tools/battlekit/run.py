#!/usr/bin/env python3
"""Play a battle-kit replay headless on a COPY of one save (docs/harness.md, "Battle kit").

    python -I tools/battlekit/run.py --exe ffx-rust.exe --game-dir DIR --save SLOT
        [--saves-from DIR] [--replay tools/replays/battlekit-field-battle.txt]
        [--out DIR] [--budget N] [--timeout SECONDS] [--cmds "Bribe,Summon 1"]

The save is copied into a fresh documents folder under --out, with the sandbox's
tools/sandbox/GameSetting.ini as its settings (never the player's), and the
game is started on it with `--gfx-null`, the virtual clock, `--skip-opening`, `FFX_HOST_PLATFORM=headless` and `FFX_RUST_AUDIO_OUT=0`:
no window, no sound, no real input, and the player's saves are never written. `{SAVE}` and
`{CMDS}` in the replay are replaced by the slot and the command list. Prints the summary
line(s) of the run as JSON and exits 0 when the battle was won or escaped and the field is back.
Run it through slot.py like any game run. Standard library only.
"""
import argparse
import json
import os
import shutil
import subprocess
import sys
import time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import parse_summary  # noqa: E402

SANDBOX_INI = HERE.parent / "sandbox" / "GameSetting.ini"
REL = Path("Square Enix") / "FINAL FANTASY X&X-2 HD Remaster"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--exe", required=True, help="ffx-rust.exe")
    ap.add_argument("--game-dir", required=True)
    ap.add_argument("--save", required=True, type=int, help="slot, copied from --saves-from")
    ap.add_argument("--saves-from", default=str(Path.home() / "Documents" / REL),
                    help="a documents folder to copy the save from (read only)")
    ap.add_argument("--replay", default=str(HERE.parent / "replays" / "battlekit-field-battle.txt"))
    ap.add_argument("--out", default=str(HERE / "out"))
    ap.add_argument("--budget", type=int, default=570, help="the game's own wall-clock budget, seconds")
    ap.add_argument("--timeout", type=int, default=590, help="kill the game after this many seconds")
    ap.add_argument("--cmds", default="", help="the autobattle command list")
    args = ap.parse_args()

    out = Path(args.out)
    shutil.rmtree(out, ignore_errors=True)
    docs = out / "documents"
    dest = docs / REL
    (dest / "FINAL FANTASY X").mkdir(parents=True)
    src = Path(args.saves_from)
    shutil.copy2(src / "FINAL FANTASY X" / f"ffx_{args.save:03d}", dest / "FINAL FANTASY X")
    # the sandbox's settings, never the player's: the key bindings decide which pad bit confirms
    # (docs/harness.md, "Sandbox settings"); the game's parser knows only key=value lines
    ini = SANDBOX_INI.read_text(encoding="utf-8").splitlines()
    (dest / "GameSetting.ini").write_text(
        "\n".join(l for l in ini if l.strip() and not l.lstrip().startswith("#")) + "\n",
        encoding="utf-8")
    text = Path(args.replay).read_text(encoding="utf-8")
    text = text.replace("{SAVE}", str(args.save)).replace("{CMDS}", args.cmds)
    script = out / "replay.txt"
    script.write_text(text, encoding="utf-8")

    env = dict(os.environ, FFX_RUST_AUDIO_OUT="0", FFX_HOST_PLATFORM="headless",
               FFX_HOST_NOTES="1", FFX_HOST_GFX="null")
    log = out / "run.log"
    cmd = [args.exe, "--game-dir", args.game_dir, "--documents", str(docs), "--gfx-null",
           "--replay", str(script), "--budget", str(args.budget),
           "--clock", "virtual", "--skip-opening"]
    t0 = time.time()
    with open(log, "w", encoding="utf-8") as f:
        p = subprocess.Popen(cmd, stdout=f, stderr=subprocess.STDOUT, env=env)
        try:
            code = p.wait(timeout=args.timeout)
        except subprocess.TimeoutExpired:
            # only the process started here, by its PID
            subprocess.run(["taskkill", "/PID", str(p.pid), "/T", "/F"], check=False)
            code = "timeout"
    sums = parse_summary.parse_text(log.read_text(encoding="utf-8", errors="replace"))
    ok = bool(sums) and sums[-1].get("result") in ("win", "escape") and sums[-1].get("field") == "yes"
    print(json.dumps({"exit": code, "seconds": round(time.time() - t0), "log": str(log),
                      "settings": str(SANDBOX_INI), "summaries": sums, "ok": ok}))
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
