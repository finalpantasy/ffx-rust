#!/usr/bin/env python3
"""Frame pacing through map changes, on a HIDDEN desktop; standard library only.

Needs local helper modules that are not in the repo (set MAPHITCH_HELPERS, see below) and a
play stage: a folder with ffx-rust.exe and the launcher .cmd (--cmd).

    python -I trans.py --stage DIR --out DIR --slot 10 --slot 22 [--loads 6] [--window 12]
                       [--res 3840x2160] [--frame-ms 6.9] [--cmd play-vulkan.cmd] [--frametime] [--sample] [--env K=V ...]

After the title, it loads the first --slot, lets it settle, then loads the slots in turn (the
second, the first, the second, ...) --loads times. Each load is one window: `pacing start` just
before the harness's `loadsave`, `pacing stop FILE` --window seconds later. Per window it writes
OUT/load-N.pacing (one line per interval: its number, ms since the window's start, ms since the
previous flip), and OUT/result.json has for each load the flips, P50/P99/max and the time in
intervals over 2.5 frames and over 4 frames ("lost_ms": the time beyond one frame spent in the long
ones). The frame is the window's median interval, or --frame-ms. The keys keep the old names over25
and over40 (they were 25 and 40 ms at 100 flips a second).
--frametime adds a `frametime` window per load (OUT/load-N.frametime) and --sample the host
sampler's window (OUT/sample.load-N.*; sets FFX_HOST_SAMPLE). The game runs on a COPY of the
settings folder with the audio device silent; the real saves are never written. Run it through slot.py.
"""
import argparse
import ctypes
import json
import os
import re
import shutil
import subprocess
import sys
import time
from pathlib import Path

# The helper modules are not in this repo: soak.py (which imports the Windows-desktop helper rw.py
# and the harness helper rc.py) lives in the author's local soak and bench folders.
# MAPHITCH_HELPERS lists the directories holding them, separated by os.pathsep.
_helpers = [d for d in os.environ.get("MAPHITCH_HELPERS", "").split(os.pathsep) if d]
if not _helpers:
    sys.exit("trans.py needs MAPHITCH_HELPERS: directories holding the local soak.py, rw.py and rc.py "
             "helpers (see docs/host.md, 'Map-change hitches')")
for _d in reversed(_helpers):
    sys.path.insert(0, _d)
try:
    import soak as sk  # noqa: E402
except ImportError as e:
    sys.exit(f"trans.py: cannot import soak from MAPHITCH_HELPERS={os.pathsep.join(_helpers)}: {e}")

rw, rc = sk.rw, sk.rc
user32 = rw.user32
SLOT_MAP = sk.SLOT_MAP


def stats_of(path, frame_ms=None):
    """Stats of a `pacing stop FILE` timeline. A long interval is one over 2.5 frames, and the time
    it "loses" is what it takes beyond one frame. frame_ms defaults to the window's median interval."""
    iv = []
    for line in Path(path).read_text().splitlines():
        w = line.split()
        if len(w) == 3 and w[0] != "#":
            iv.append((float(w[1]), float(w[2])))
    d = sorted(x[1] for x in iv)
    n = len(d)
    if not n:
        return {}
    q = lambda p: d[min(n - 1, -(-p * n // 100) - 1)]  # noqa: E731
    frame = frame_ms or q(50)
    long_ms = 2.5 * frame
    return {"flips": n + 1, "p50": q(50), "p95": q(95), "p99": q(99), "max": d[-1],
            "frame_ms": round(frame, 3), "over25": sum(1 for x in d if x > long_ms), "over40": sum(1 for x in d if x > 4 * frame),
            "lost_ms": round(sum(x - frame for x in d if x > long_ms), 1),
            "span_ms": round(iv[-1][0], 1),
            "last_long_ms": max((a for a, b in iv if b > long_ms), default=0)}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--stage", required=True)
    ap.add_argument("--cmd", default="play-vulkan.cmd")
    ap.add_argument("--out", required=True)
    ap.add_argument("--slot", type=int, action="append", default=[])
    ap.add_argument("--loads", type=int, default=6)
    ap.add_argument("--window", type=float, default=12.0)
    ap.add_argument("--res", default="3840x2160")
    ap.add_argument("--frame-ms", type=float, default=None, help="frame time for the long-interval cut-offs (default: each window's median)")
    ap.add_argument("--budget", type=int, default=540)
    ap.add_argument("--frametime", action="store_true")
    ap.add_argument("--sample", action="store_true")
    ap.add_argument("--shots", default="", help="ticks after a lockstep load to shoot at, e.g. 4,12,24,48,96")
    ap.add_argument("--shot-loads", type=int, default=1)
    ap.add_argument("--env", action="append", default=[])
    ap.add_argument("--set", action="append", default=[])
    args = ap.parse_args()
    play = Path(args.stage).resolve()
    out = Path(args.out).resolve()
    if out.exists():
        shutil.rmtree(out)
    out.mkdir(parents=True)
    docs = out / "docs"
    settings = docs / rc.SAVE_REL
    shutil.copytree(sk.REAL_SETTINGS, settings)
    real_before = sk.tree(sk.REAL_SETTINGS)
    result = {"cmd": args.cmd, "slots": args.slot, "ok": False, "exe_sha256": rc.sha256(play / "ffx-rust.exe"),
              "loads": []}
    sets = [f"PLAY_RES={args.res}"] + args.set
    text = (play / args.cmd).read_text(encoding="ascii")
    for kv in sets:
        k, _, v = kv.partition("=")
        text, n = re.subn(rf"(?mi)^(?:rem )?set {k}=.*$", f"set {k}={v}", text)
        if not n:
            text = text.replace("@echo off", f"@echo off\r\nset {k}={v}", 1)
    tmp = play / f".maphitch-{os.getpid()}.cmd"
    tmp.write_text(text, encoding="ascii")
    env = os.environ.copy()
    env.update(PLAY_PRINT_ONLY=str(out / "launch.json"), PLAY_DOCS_ROOT=str(docs), PLAY_BACKUP_ROOT=str(out / "backup"))
    try:
        s = subprocess.run(["cmd", "/c", str(tmp)], env=env, capture_output=True, text=True, timeout=120)
    finally:
        tmp.unlink(missing_ok=True)
    if s.returncode != 0:
        print("script failed:", (s.stdout + s.stderr)[-600:])
        return 1
    launch = json.loads((out / "launch.json").read_text(encoding="utf-8"))
    result["backend"] = launch.get("backend")
    ini = settings / "GameSetting.ini"
    ini.write_text(ini.read_text(encoding="ascii").replace("Mute=Off", "Mute=On"), encoding="ascii")
    saves_before = sk.tree(settings / "FINAL FANTASY X")
    port = rc.free_port()
    genv = {k: v for k, v in os.environ.items()
            if not k.upper().startswith(("FFX_", "YUTA_", "STEAMAPPID", "STEAMGAMEID", "WGPU_"))}
    genv.update(launch["env"])
    genv.update(FFX_HARNESS=str(port), FFX_HARNESS_BACKGROUND="1", FFX_HOST_INPUT="0", FFX_RUST_AUDIO_OUT="0")
    if args.sample:
        genv["FFX_HOST_SAMPLE"] = str(out / "sample")
    for kv in args.env:
        k, _, v = kv.partition("=")
        genv[k] = v
    result["env_extra"] = args.env
    command = [launch["exe"]] + launch["args"]
    name = f"ffx-maphitch-{os.getpid()}"
    hdesk = user32.CreateDesktopW(name, None, None, 0, rw.GENERIC_ALL, None)
    if not hdesk:
        raise ctypes.WinError(ctypes.get_last_error())
    started = time.monotonic()
    deadline = started + args.budget
    log_path = out / "run.log"
    game = rw.Game(command, launch["cwd"], genv, log_path, name)
    hlog = open(out / "harness.log", "w", encoding="utf-8")
    hwnd = None
    hn = None

    def expired():
        return time.monotonic() >= deadline or game.poll() is not None

    def map_id():
        m = hn.ok(f"read {rc.MAP} 2")
        return int(m[2:4] + m[0:2], 16)

    def wait_map(want, seconds):
        end = time.monotonic() + seconds
        while time.monotonic() < end and not expired():
            if map_id() == want:
                return True
            time.sleep(0.25)
        return False

    def settle(seconds=45):
        end = time.monotonic() + seconds
        while time.monotonic() < end and not expired():
            f0, t0 = int(hn.ok("frame")), time.monotonic()
            time.sleep(2.0)
            if (int(hn.ok("frame")) - f0) / (time.monotonic() - t0) >= 20:
                return True
        return False

    try:
        hn = rc.Harness(port, hlog, started + 90)
        hn.ok("ping")
        while True:
            st = sk.fields(hn.ok("stats"))
            if st.get("flips", 0) >= 1 and st.get("presents", 0) >= 1:
                break
            if expired():
                raise RuntimeError("no first flip")
            time.sleep(0.5)
        wins = rw.on_desktop(hdesk, lambda: rw.game_windows(hdesk, game.pid))
        hwnd = next((hw for hw, c, v in wins if v), None)
        if not wait_map(0x015C, 150):
            raise RuntimeError("the title did not come up")
        for _ in range(60):
            m = hn.ok(f"read {rc.MAP} 2")
            if m == "1700" and hn.ok(f"read {rc.TITLE_BUSY} 4") == "00000000":
                break
            hn.ok("press start 3 20")
        else:
            raise RuntimeError("the title menu did not come up")
        slots = args.slot or [10, 22]
        r = hn(f"loadsave {slots[0]}")
        ok = wait_map(SLOT_MAP.get(slots[0], -1), 120)
        print(f"first load {slots[0]} -> {r[:60]} map ok={ok}", flush=True)
        settle()
        time.sleep(3)
        for i in range(args.loads):
            slot = slots[(i + 1) % len(slots)]
            hn.ok("pacing start")
            hn.ok("timing")
            if args.frametime:
                hn.ok("frametime start")
            if args.sample:
                hn.ok("sample reset")
            t0 = time.monotonic()
            fr0 = int(hn.ok("frame"))
            r = hn(f"loadsave {slot}")
            t_cmd = time.monotonic() - t0
            reached = None
            while time.monotonic() - t0 < args.window and not expired():
                if reached is None and map_id() == SLOT_MAP.get(slot, -1):
                    reached = time.monotonic() - t0
                time.sleep(0.1)
            tl = out / f"load-{i}.pacing"
            rep = hn.ok(f"pacing stop {tl}")
            timing = hn.ok("timing")
            if args.frametime:
                (out / f"load-{i}.frametime").write_text(hn.ok("frametime stop"), encoding="utf-8")
            if args.sample:
                hn.ok(f"sample stop load-{i}")
            st = stats_of(tl, args.frame_ms)
            st["ticks"] = int(hn.ok("frame")) - fr0
            st.update(slot=slot, loadsave_cmd_s=round(t_cmd, 2),
                      map_reached_s=None if reached is None else round(reached, 2), timing=timing)
            result["loads"].append(st)
            print(f"load {i} slot {slot}: " + json.dumps({k: v for k, v in st.items() if k != "timing"}), flush=True)
            settle()
            time.sleep(2)
        ticks = [int(x) for x in args.shots.split(",") if x]
        for i in range(args.shot_loads if ticks else 0):
            slot = slots[(i + 1) % len(slots)]
            r = hn(f"loadsave {slot} lockstep")
            print(f"shot load {i} slot {slot}: {r[:70]}", flush=True)
            prev = 0
            for k in ticks:
                hn.ok(f"wait {k - prev}")
                prev = k
                rep = hn.ok(f"shot {out / f'shot-{i}-{k:04d}.bmp'}")
                result.setdefault("shots", []).append({"load": i, "slot": slot, "tick": k, "reply": rep})
            hn.ok("lockstep off")
            settle()
            time.sleep(2)
        result["ok"] = True
    except Exception as e:  # noqa: BLE001
        result["error"] = f"{type(e).__name__}: {e}"
        print("error:", result["error"], flush=True)
    finally:
        try:
            if hn:
                (out / "notes.txt").write_text(hn("notes"), encoding="utf-8")
        except Exception:  # noqa: BLE001
            pass
        try:
            if hwnd and game.poll() is None:
                rw.on_desktop(hdesk, lambda: user32.PostMessageW(hwnd, 0x0010, 0, 0))
                result["exit"] = game.wait(30)
        except Exception:  # noqa: BLE001
            pass
        game.end()
        hlog.close()
        user32.CloseDesktop(hdesk)
    result["saves_in_copy_changed"] = sk.tree(settings / "FINAL FANTASY X") != saves_before
    result["real_saves_unchanged"] = sk.tree(sk.REAL_SETTINGS) == real_before
    log = log_path.read_text(encoding="utf-8", errors="replace") if log_path.exists() else ""
    result["real_window_lines"] = [l[:200] for l in log.splitlines() if "a real one" in l][:5]
    result["hitch_lines"] = [l[:400] for l in log.splitlines() if "hitch:" in l][:60]
    (out / "result.json").write_text(json.dumps(result, indent=1), encoding="utf-8")
    return 0 if result["ok"] and result["real_saves_unchanged"] else 1


if __name__ == "__main__":
    sys.exit(main())
