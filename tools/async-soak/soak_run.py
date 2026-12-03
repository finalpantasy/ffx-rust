#!/usr/bin/env python3
"""Soak: repeated map loads on the hidden desktop (README.md); standard library only.

    python -I soak_run.py --cmd play-vulkan.cmd --out DIR --phases soak:690 --slot 29 --map 18         [--set PLAY_RES=3840x2160 ...] [--env NAME=VALUE ...]

It runs the real .cmd with PLAY_PRINT_ONLY (backup, ini and mod settings are written for real,
into a COPY of the Documents settings folder; the game is not started), then starts the
printed command on a desktop made with CreateDesktopW that is never switched to, with the
harness port added. Nothing appears on the monitor; no real mouse or keyboard is used.
Writes OUT/result.json (OUT/soak_partial.json after each cycle). Run it through slot.py (run.sh does).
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

# WS: the workspace folder (slot.py, bench/); ASYNCSOAK_STAGE: the stage
WS = Path(os.environ.get("WS", "A:/dev/ffx-rust-claude"))
PLAY = Path(os.environ.get("ASYNCSOAK_STAGE", str(WS / "asyncsoak-stage")))
sys.path.insert(0, str(WS / "bench" / "winpresent"))
sys.path.insert(0, str(WS / "bench"))
import run_windowed as rw  # noqa: E402
import run_case as rc  # noqa: E402

user32 = rw.user32
import ctypes.wintypes as wt  # noqa: E402
user32.PostMessageW.argtypes = [wt.HWND, wt.UINT, wt.WPARAM, wt.LPARAM]
REAL_SETTINGS = Path(os.path.expanduser("~/Documents")) / rc.SAVE_REL


def tree(root):
    return {p.relative_to(root).as_posix(): rc.sha256(p) for p in sorted(Path(root).rglob("*")) if p.is_file()}


def grid_diff(a, b):
    tot = n = 0
    for ra, rb in zip(a, b):
        for pa, pb in zip(ra, rb):
            tot += sum(abs(x - y) for x, y in zip(pa, pb))
            n += 3
    return round(tot / max(n, 1), 3)


import threading, random


class _PMC(ctypes.Structure):
    _fields_ = [("cb", ctypes.c_ulong), ("PageFaultCount", ctypes.c_ulong), ("PeakWorkingSetSize", ctypes.c_size_t),
                ("WorkingSetSize", ctypes.c_size_t), ("QuotaPeakPagedPoolUsage", ctypes.c_size_t),
                ("QuotaPagedPoolUsage", ctypes.c_size_t), ("QuotaPeakNonPagedPoolUsage", ctypes.c_size_t),
                ("QuotaNonPagedPoolUsage", ctypes.c_size_t), ("PagefileUsage", ctypes.c_size_t),
                ("PeakPagefileUsage", ctypes.c_size_t), ("PrivateUsage", ctypes.c_size_t)]


def mem_mb(pid):
    k32 = ctypes.WinDLL("kernel32", use_last_error=True)
    ps = ctypes.WinDLL("psapi", use_last_error=True)
    k32.OpenProcess.restype = ctypes.c_void_p
    h = k32.OpenProcess(0x1000 | 0x0010, False, pid)
    if not h:
        return None
    pmc = _PMC()
    pmc.cb = ctypes.sizeof(pmc)
    ps.GetProcessMemoryInfo.argtypes = [ctypes.c_void_p, ctypes.POINTER(_PMC), ctypes.c_ulong]
    ok = ps.GetProcessMemoryInfo(h, ctypes.byref(pmc), pmc.cb)
    k32.CloseHandle.argtypes = [ctypes.c_void_p]
    k32.CloseHandle(h)
    if not ok:
        return None
    return {"ws": round(pmc.WorkingSetSize / 1048576), "private": round(pmc.PrivateUsage / 1048576)}


def thread_cpu(pid):
    """{os thread id: (name, cpu ms)} of a process, by GetThreadTimes."""
    k32 = ctypes.WinDLL("kernel32", use_last_error=True)
    k32.CreateToolhelp32Snapshot.restype = ctypes.c_void_p
    k32.OpenThread.restype = ctypes.c_void_p
    k32.OpenThread.argtypes = [ctypes.c_ulong, ctypes.c_int, ctypes.c_ulong]
    k32.CloseHandle.argtypes = [ctypes.c_void_p]
    k32.GetThreadTimes.argtypes = [ctypes.c_void_p] + [ctypes.c_void_p] * 4
    k32.GetThreadDescription.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_wchar_p)]
    snap = k32.CreateToolhelp32Snapshot(0x4, 0)

    class TE(ctypes.Structure):
        _fields_ = [("sz", ctypes.c_ulong), ("u", ctypes.c_ulong), ("tid", ctypes.c_ulong), ("owner", ctypes.c_ulong), ("b", ctypes.c_long), ("d", ctypes.c_long), ("f", ctypes.c_ulong)]

    te = TE()
    te.sz = ctypes.sizeof(te)
    out = {}
    k32.Thread32First.argtypes = k32.Thread32Next.argtypes = [ctypes.c_void_p, ctypes.POINTER(TE)]
    ok = k32.Thread32First(snap, ctypes.byref(te))
    while ok:
        if te.owner == pid:
            h = k32.OpenThread(0x800, False, te.tid)
            if h:
                ft = [ctypes.c_ulonglong() for _ in range(4)]
                if k32.GetThreadTimes(h, *[ctypes.byref(x) for x in ft]):
                    name = ctypes.c_wchar_p()
                    k32.GetThreadDescription(h, ctypes.byref(name))
                    out[te.tid] = (name.value or "", round((ft[2].value + ft[3].value) / 10000))
                k32.CloseHandle(h)
        ok = k32.Thread32Next(snap, ctypes.byref(te))
    k32.CloseHandle(snap)
    return out


def soak_phase(hn, port, secs, slots, pid, out):
    wd = {"phase": "start", "stalls": [], "max_gap_s": 0.0, "polls": 0, "mem": [], "errors": []}
    stop = threading.Event()

    def watch():
        try:
            h2 = rc.Harness(port, open(out / "watch.log", "w"), time.monotonic() + 10)
            last = None
            last_t = time.monotonic()
            t_mem = 0
            prev = {}
            while not stop.is_set():
                t = time.monotonic()
                st = rc.fields(h2.ok("stats"))
                wd["polls"] += 1
                key = (st.get("flips"), st.get("presents"), st.get("frame"))
                if key != last:
                    gap = t - last_t
                    if last is not None:
                        wd["max_gap_s"] = max(wd["max_gap_s"], round(gap, 3))
                        if gap > 1.0:
                            wd["stalls"].append({"at_s": round(t - t0, 1), "gap_s": round(gap, 2), "phase": wd["phase"]})
                    last, last_t = key, t
                if t - t_mem >= 10:
                    t_mem = t
                    try:
                        g = subprocess.run(["nvidia-smi", "--query-gpu=memory.used,utilization.gpu", "--format=csv,noheader,nounits"], capture_output=True, text=True, timeout=5).stdout.strip()
                        wd.setdefault("vram", []).append([round(t - t0), int(g.split(",")[0]), int(g.split(",")[1])])  
                    except Exception:  # noqa: BLE001
                        pass
                    try:
                        cur = thread_cpu(pid)
                        d = sorted(((v[1] - prev.get(k, (0, 0))[1], k, v[0]) for k, v in cur.items()), reverse=True)[:5]
                        wd.setdefault("cpu", []).append([round(t - t0), [[ms, tid, nm] for ms, tid, nm in d if ms > 0]])
                        prev = cur
                    except Exception as e:  # noqa: BLE001
                        wd["errors"].append(f"cpu {type(e).__name__}: {e}")
                    m = mem_mb(pid)
                    if m:
                        wd["mem"].append([round(t - t0), m["ws"], m["private"]])
                time.sleep(0.1)
            # a final gap still open when the watcher stops
            gap = time.monotonic() - last_t
            if gap > 1.0:
                wd["stalls"].append({"at_s": round(time.monotonic() - t0, 1), "gap_s": round(gap, 2), "phase": wd["phase"] + "(end)"})
        except Exception as e:  # noqa: BLE001
            wd["errors"].append(f"watch {type(e).__name__}: {e}")

    t0 = time.monotonic()
    th = threading.Thread(target=watch, daemon=True)
    th.start()
    cycles = []
    # SOAK_SEED=N: the same random walk in every run (the sync and the async
    # run of one script press the same buttons)
    if os.environ.get("SOAK_SEED"):
        random.seed(int(os.environ["SOAK_SEED"]))
    dirs = ["up", "right", "down", "left"]
    n = 0
    t_end = t0 + secs

    def cmd(c, lim=300):
        try:
            return hn(c)[:lim]
        except Exception as e:  # noqa: BLE001
            wd["errors"].append(f"{c}: {type(e).__name__}: {e}")
            return "EXC " + str(e)[:120]

    bats = [x for x in slots if x.startswith("d")]
    slots = [x for x in slots if not x.startswith("d")]
    while time.monotonic() < t_end:
        if bats and time.monotonic() >= t_end - 210:
            slot = bats[0]
            bats = []
            final = True
        else:
            if time.monotonic() >= t_end - 210:
                break
            slot = slots[n % len(slots)]
            final = False
        cyc = {"n": n, "slot": slot, "t": round(time.monotonic() - t0)}
        wd["phase"] = f"load{slot}"
        if n > 0 or True:
            cyc["map_before"] = cmd(f"read {rc.MAP} 2")
            cyc["load"] = cmd(f"devsave {slot[1:]}" if slot.startswith("d") else f"loadsave {slot}")
            cmd("wait 30")
            time.sleep(3.0)
            cyc["map_after"] = cmd(f"read {rc.MAP} 2")
        if os.environ.get("SOAK_PROBE"):
            cyc["field"] = cmd("waitstate field 60")
            cycles.append(cyc)
            n += 1
            continue
        wd["phase"] = f"settle{slot}"
        for _try in range(10):
            cmd("pacing start")
            time.sleep(2.0)
            pr = rc.fields(cmd("pacing stop").removeprefix("ok ") if False else (cmd("pacing stop")[3:] or ""))
            if float(pr.get("updates_per_s", 0) or 0) > 20 or time.monotonic() > t_end:
                break
        wd["phase"] = f"move{slot}"
        cmd("pacing start")
        tm = time.monotonic() + (0 if slot.startswith("d") else 14)
        i = random.randrange(4)
        mode = os.environ.get("SOAK_INPUT", "random")
        if mode == "menu":
            # the save screen held open (the load point is next to a save sphere; a full-screen Flash movie), the cursor
            # moving down and up once a second, then closed
            cmd("press circle 3 10")
            time.sleep(3.0)
            cmd("pacing stop")
            cmd("pacing start")
            tm = time.monotonic() + 10
            while time.monotonic() < tm and time.monotonic() < t_end:
                cmd(f"press {dirs[2 - (i % 2) * 2]} 3 10")
                i += 1
                time.sleep(1.0)
            pr = cmd("pacing stop")
            cyc["move_pacing"] = pr[:260]
            cmd("frametime start")
            time.sleep(4.0)
            cyc["ft"] = cmd("frametime stop", 6000)
            cmd("press cross 3 10")
            time.sleep(1.0)
            cmd("press cross 3 10")
            time.sleep(1.0)
            tm = 0
        while time.monotonic() < tm and time.monotonic() < t_end:
            cmd(f"press {dirs[i % 4]} {random.choice((20, 45, 70))} 4")
            # SOAK_INPUT=nocircle: the random walk never presses the
            # confirm button, so it opens no menu or save screen
            if mode == "random" and random.random() < 0.3:
                cmd("press circle 3 6")
            i += random.choice((0, 1, 1, 3))
        if mode != "menu":
            pr = cmd("pacing stop")
            cyc["move_pacing"] = pr[:260]
        if not slot.startswith("d") and mode != "menu":
            cmd("frametime start")
            time.sleep(4.0)
            ft = cmd("frametime stop", 6000)
            cyc["ft"] = ft[:6000]
            if os.environ.get("SOAK_SAMPLE") == "1":
                # SOAK_SAMPLE=1 with --env FFX_HOST_SAMPLE=<prefix>: where each game thread is, 3 s
                cmd("sample reset")
                time.sleep(3.0)
                cyc["sample"] = cmd(f"sample stop c{n}", 400)
            # every game thread's stack and what each waits on (SOAK_STACKS=0 leaves it out)
            if os.environ.get("SOAK_STACKS", "1") == "1":
                cyc["stacks"] = cmd("stacks", 6000)
                cyc["threads"] = cmd("threads", 3000)
        if slot.startswith("d") and time.monotonic() < t_end - 40:
            wd["phase"] = f"battle{slot}"
            cyc["battle_wait"] = cmd("waitstate battle 1500")
            if not cyc["battle_wait"].startswith("ok"):
                cyc["encounter"] = cmd("encounter frames=" + os.environ.get("SOAK_ENCF", "1500") + "")
                cyc["battle_wait"] = cmd("waitstate battle 20")
            if cyc["battle_wait"].startswith("ok") and "timeout" not in cyc["battle_wait"].lower():
                cyc["autobattle"] = cmd("autobattle turns=30 frames=3000")
                cyc["field_after"] = cmd("waitstate field 600")
        cyc["heap"] = cmd("heap")
        cycles.append(cyc)
        n += 1
        # a run the slot cuts off at its time limit still leaves its cycles
        (out / "soak_partial.json").write_text(json.dumps({**wd, "cycles": cycles}, indent=1), encoding="utf-8")
        if final:
            break
    wd["phase"] = "end"
    stop.set()
    th.join(5)
    wd["cycles"] = cycles
    wd["secs"] = round(time.monotonic() - t0, 1)
    return wd


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--cmd", required=True)
    ap.add_argument("--out", required=True)
    ap.add_argument("--set", action="append", default=[])
    ap.add_argument("--skip-opening", action="store_true")
    ap.add_argument("--title-only", action="store_true")
    ap.add_argument("--window", type=float, default=10.0)
    ap.add_argument("--quit", default="wm_close", choices=("wm_close", "harness"))
    ap.add_argument("--budget", type=int, default=240)
    ap.add_argument("--phases", default="pace")
    ap.add_argument("--env", action="append", default=[])
    ap.add_argument("--ini", action="append", default=[])
    ap.add_argument("--slot", type=int, required=True)
    ap.add_argument("--map", type=int, required=True)
    ap.add_argument("--detload", action="store_true", help="loadsave in lockstep, no real-time settle (deterministic shots)")
    args = ap.parse_args()

    out = Path(args.out).resolve()
    if out.exists():
        shutil.rmtree(out)
    out.mkdir(parents=True)
    docs = out / "docs"
    settings = docs / rc.SAVE_REL
    shutil.copytree(REAL_SETTINGS, settings)
    saves_before = tree(settings / "FINAL FANTASY X")
    original_before = tree(settings)
    result = {"cmd": args.cmd, "set": args.set, "ok": False}

    # 1. the real script, print-only, against the copy
    text = (PLAY / args.cmd).read_text(encoding="ascii")
    for kv in args.set:
        k, _, v = kv.partition("=")
        text, n = re.subn(rf"(?mi)^(?:rem )?set {k}=.*$", f"set {k}={v}", text)
        if not n:
            text = text.replace("@echo off", f"@echo off\r\nset {k}={v}", 1)
    tmp = PLAY / f".hidden-{os.getpid()}.cmd"
    tmp.write_text(text, encoding="ascii")
    env = os.environ.copy()
    env.update(PLAY_PRINT_ONLY=str(out / "launch.json"), PLAY_DOCS_ROOT=str(docs), PLAY_BACKUP_ROOT=str(out / "backup"))
    try:
        s = subprocess.run(["cmd", "/c", str(tmp)], env=env, capture_output=True, text=True, timeout=120)
    finally:
        tmp.unlink(missing_ok=True)
    (out / "script.txt").write_text(s.stdout + s.stderr, encoding="utf-8")
    result["script_exit"] = s.returncode
    if s.returncode != 0:
        result["error"] = "script failed: " + (s.stdout + s.stderr)[-600:]
        (out / "result.json").write_text(json.dumps(result, indent=1), encoding="utf-8")
        print(result["error"])
        return 1
    launch = json.loads((out / "launch.json").read_text(encoding="utf-8"))
    result["launch"] = {k: launch[k] for k in ("exe", "args", "cwd", "env", "res", "dpiAware", "desktop", "backend", "mode", "vsync", "fps")}
    # the backup: every file of the settings folder, byte for byte, before the script touched the ini
    bdir = Path(launch["backupDir"])
    backup_tree = tree(bdir / "FINAL FANTASY X&X-2 HD Remaster")
    result["backup"] = {"dir": str(bdir), "files": len(backup_tree), "same_as_original": backup_tree == original_before}
    ini_after = (settings / "GameSetting.ini").read_text(encoding="ascii")
    result["ini_lines"] = [l for l in ini_after.splitlines() if l.split("=")[0] in ("Resolution", "ScreenMode", "VSync", "Quality", "MSAA")]
    mod_ini = settings / "mods" / "yuta.fps-unlock" / "settings.toml"
    result["mod_settings"] = mod_ini.read_text(encoding="ascii").splitlines()[:8] if mod_ini.exists() else None
    # a test only: silence (the audio device is started, nothing is heard)
    (settings / "GameSetting.ini").write_text(ini_after.replace("Mute=Off", "Mute=On"), encoding="ascii")
    for kv in args.ini:
        k, _, v = kv.partition("=")
        t = (settings / "GameSetting.ini").read_text(encoding="ascii")
        t, n = re.subn(rf"(?m)^{re.escape(k)}=.*$", f"{k}={v}", t)
        assert n == 1, k
        (settings / "GameSetting.ini").write_text(t, encoding="ascii")
    ini_for_run = tree(settings)["GameSetting.ini"]

    # 2. the game on the hidden desktop
    port = rc.free_port()
    genv = {k: v for k, v in os.environ.items()
            if not k.upper().startswith(("FFX_", "YUTA_", "STEAMAPPID", "STEAMGAMEID", "WGPU_"))}
    genv.update(launch["env"])
    for kv in args.env:
        k, _, v = kv.partition("=")
        genv[k] = v
    genv.update(FFX_HARNESS=str(port), FFX_HARNESS_BACKGROUND="1", FFX_HOST_INPUT="0", FFX_RUST_AUDIO_OUT="0")
    command = [launch["exe"]] + launch["args"]
    if args.skip_opening:
        command.append("--skip-opening")
    result["command"] = command
    name = f"ffx-play-{os.getpid()}"
    hdesk = user32.CreateDesktopW(name, None, None, 0, rw.GENERIC_ALL, None)
    if not hdesk:
        raise ctypes.WinError(ctypes.get_last_error())
    started = time.monotonic()
    deadline = started + args.budget
    game = rw.Game(command, launch["cwd"], genv, out / "run.log", name)
    hlog = open(out / "harness.log", "w", encoding="utf-8")
    hwnd = None
    try:
        hn = rc.Harness(port, hlog, started + 90)
        hn.ok("ping")
        while True:
            st = rc.fields(hn.ok("stats"))
            if st.get("flips", 0) >= 1 and st.get("presents", 0) >= 1:
                break
            if time.monotonic() > deadline or game.poll() is not None:
                raise RuntimeError("no first flip")
            time.sleep(0.5)
        result["first_flip_s"] = round(time.monotonic() - started, 1)
        wins = rw.on_desktop(hdesk, lambda: rw.game_windows(hdesk, game.pid))
        result["windows"] = [[c, v] for _, c, v in wins]
        hwnd = next((hw for hw, c, v in wins if v), None)
        if hwnd is None:
            raise RuntimeError(f"no visible game window on the desktop: {wins}")
        result["window_at_start"] = rw.on_desktop(hdesk, lambda: rw.window_state(hwnd))
        hn.ok(f"waitfor {rc.MAP}:2 5c01 ffff 6000")
        result["title_reached_s"] = round(time.monotonic() - started, 1)
        for _ in range(60):
            m = hn.ok(f"read {rc.MAP} 2")
            if m == "1700" and hn.ok(f"read {rc.TITLE_BUSY} 4") == "00000000":
                break
            hn.ok("press start 3 20")
        else:
            raise RuntimeError("the title menu did not come up")
        result["title_menu_s"] = round(time.monotonic() - started, 1)
        result["input_reached_menu"] = True  # `press start` moved the title on to its menu
        hn.ok("wait 30")
        time.sleep(1.0)
        hn.ok("pacing start")
        time.sleep(5.0)
        result["pacing_title"] = rc.fields(hn.ok("pacing stop"))
        if not args.title_only:
            slot = args.slot
            mapw = (args.map & 0xffff).to_bytes(2, "little").hex()
            hn.ok(f"loadsave {slot}" + (" lockstep" if args.detload else ""))
            try:
                result["waitfor"] = hn.ok(f"waitfor {rc.MAP}:2 {mapw} ffff 900")
            except Exception as e:  # noqa: BLE001
                result["waitfor_error"] = f"{type(e).__name__}: {e}"
            result["map_after_load"] = hn.ok(f"read {rc.MAP} 2")
            result["story_after_load"] = hn.ok(f"read {rc.STORY} 2")
            t_settle = time.monotonic()
            if not args.detload:
                hn.ok("wait 30")
                time.sleep(3.0)
            for _try in range(0 if args.detload else 12):
                hn.ok("pacing start")
                time.sleep(3.0)
                pr = rc.fields(hn.ok("pacing stop"))
                if float(pr.get("updates_per_s", 0)) > 20:
                    break
            result["settle_s"] = round(time.monotonic() - t_settle, 1)
            result["settle_tries"] = 0 if args.detload else _try + 1
            result["windows_out"] = {}
            for ph in args.phases.split(","):
                name, _, secs = ph.partition(":")
                w = float(secs or args.window) if name in ('pace', 'ft', 'sample') else 0.0
                if name == "pace":
                    hn.ok("timing")
                    hn.ok("pacing start")
                    time.sleep(w)
                    result["windows_out"]["pace" + str(len(result["windows_out"]))] = {"pacing": rc.fields(hn.ok("pacing stop")), "timing": rc.fields(hn.ok("timing"))}
                elif name == "ft":
                    hn.ok("frametime start")
                    time.sleep(w)
                    result["windows_out"]["ft" + str(len(result["windows_out"]))] = hn.ok("frametime stop")
                elif name == "sample":
                    hn.ok("sample reset")
                    time.sleep(w)
                    hn.ok("sample stop win")
                elif name == "soak":
                    result["soak"] = soak_phase(hn, port, float(secs), os.environ.get("SOAK_SLOTS", "29,3,35,20").split(","), game.pid, out)
                elif name == "cmd":
                    result["windows_out"]["cmd:" + secs] = hn(secs.replace("_", " "))
                elif name == "shot":
                    nshot = len([k for k in result if k.startswith("shot_")])
                    fn = out / f"shot{nshot}.bmp"
                    hn(f"shot {fn}")
                    result["shot"] = rw.bmp_stats(fn).get("not_black")
                    result[f"shot_{nshot}"] = {"sha256": rc.sha256(fn), "not_black": result["shot"]}
            result["map_end"] = hn.ok(f"read {rc.MAP} 2")
            result["story_end"] = hn.ok(f"read {rc.STORY} 2")
            result["window_at_end"] = rw.on_desktop(hdesk, lambda: rw.window_state(hwnd))
        allnotes = hn("notes")
        (out / "notes.txt").write_text(allnotes, encoding="utf-8")
        result["notes_matching"] = [l[:240] for l in allnotes.split("\n")
                                    if re.search(r"gfx|audio|wasapi|fmod|mod:|mods|input|platform|steam|error|fail", l, re.I)][:40]
        result["stats"] = rc.fields(hn.ok("stats"))
        if args.quit == "wm_close":
            # the player closing the window (the X button or Alt+F4 ends in WM_CLOSE)
            rw.on_desktop(hdesk, lambda: user32.PostMessageW(hwnd, 0x0010, 0, 0))
            code = game.wait(30)
            result["quit"] = "wm_close"
            if code is None:
                result["wm_close_ignored"] = True
                hn("quit")
                code = game.wait(30)
        else:
            hn("quit")
            code = game.wait(30)
            result["quit"] = "harness"
        result["exit"] = code
        result["clean_quit"] = code == 0
        result["ok"] = True
    except Exception as e:  # noqa: BLE001
        result["error"] = f"{type(e).__name__}: {e}"
    finally:
        game.end()
        hlog.close()
        user32.CloseDesktop(hdesk)
    after = tree(settings / "FINAL FANTASY X")
    result["saves_unchanged"] = after == saves_before
    result["saves_files"] = len(after)
    result["ini_unchanged_by_game"] = tree(settings).get("GameSetting.ini") == ini_for_run
    log = (out / "run.log").read_text(encoding="utf-8", errors="replace") if (out / "run.log").exists() else ""
    result["run_log_tail"] = log[-1200:]
    (out / "result.json").write_text(json.dumps(result, indent=1), encoding="utf-8")
    p, pt = next((v["pacing"] for k, v in result.get("windows_out", {}).items() if k.startswith("pace")), {}), result.get("pacing_title", {})
    print(f"{args.cmd} set={args.set} ok={result['ok']} err={result.get('error')} exit={result.get('exit')} quit={result.get('quit')}")
    print(f"  res={result['launch']['res']} dpi={result['launch']['dpiAware']} window={result.get('window_at_start')} end={result.get('window_at_end')}")
    print(f"  first_flip={result.get('first_flip_s')}s title={result.get('title_reached_s')}s menu={result.get('title_menu_s')}s")
    print(f"  title flips/s={pt.get('flip_returns_per_s')} p50={pt.get('flip_p50_ms')} p99={pt.get('flip_p99_ms')}")
    print(f"  world flips/s={p.get('flip_returns_per_s')} updates/s={p.get('updates_per_s')} p50={p.get('flip_p50_ms')} p99={p.get('flip_p99_ms')} "
          f"map={result.get('map_after_load')} shot={result.get('shot_size')} lit={result.get('shot_not_black')} input={result.get('input_world')}")
    print(f"  backup same={result['backup']['same_as_original']} files={result['backup']['files']} saves_unchanged={result['saves_unchanged']}")
    for l in result.get("notes_matching", [])[:25]:
        print("  note:", l)
    return 0 if result["ok"] and result["saves_unchanged"] else 1


if __name__ == "__main__":
    sys.exit(main())
