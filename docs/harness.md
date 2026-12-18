# Driving the game from tests

`ffx-hook` has a test harness: with `FFX_HARNESS=<port>` it listens on
`127.0.0.1:<port>` and takes one command per line (see
`crates/ffx-hook/src/harness.rs` for the list). WSL reaches it through the
mirrored network.

```bash
tools/run-game.sh --harness 27100 --background   # no focus stealing
tools/harness.py stats 'press cross 8' 'wait 60' "shot $(wslpath -w /tmp/a.bmp)"
tools/harness.py quit
```

## How it gets in

| Piece | Hook | Why |
|---|---|---|
| Frames | `FFXApplication_animate` (`0x0042f520`), wrapped; `Phyre_PRendering_PRenderer_flip` (`0x005b6af0`) and `Renderer_PresentFlip` (`0x00593760`), wrapped; `IDXGISwapChain::Present` (vtable of the swap chain from `D3D11CreateDeviceAndSwapChain`, patched in the import table) | The frame boundary is the entry of the game's update, on the main thread: the trace samples there, and `call`, waits, `loadsave`, `snapshot` and `fpucw` run there, between two updates; lockstep holds the main thread there. Screenshots are taken in `Present` on Phyre's render thread, of the image of a known update ("Frames and threads" below) |
| Buttons | `Input_KeyHeld` (`0x00629d50`), wrapped with a trampoline | `Virtuos_InputManager_updateInput` (`0x00632a30`) builds the PS2 pad word at `0x00ccb170` (previous frame at `+4`) by asking it about every binding. For each held button the first keyboard binding paired with it reads as held, so the game sees the same as a key press: exactly that button's bit |
| Keys | `IDirectInput8::CreateDevice` → device `GetDeviceState` / `SetCooperativeLevel` | The PC menus (Esc) read keys directly. The keyboard is made a background device, and an unacquired one reads as all keys up |
| Focus | `ShowWindow` | Background mode shows the window without activating it |
| Isolation | `GetDeviceState`, `XInputGetState`, `GetCursorPos`, `SetCursorPos`, `ClipCursor` | In background mode the real keyboard, mouse and pads are ignored: background devices would otherwise see what the user types elsewhere. The mouse pointer the game reads is far outside its window, or where a test puts it (`cursor <x> <y>`), and the game never moves or clips the user's pointer ("The mouse in background games") |
| Dialogs | `MessageBoxA`, `MessageBoxW` | In background mode a game dialog is logged (`ffx-hook.log`, and an event `messagebox <text>`) and answered OK instead of appearing on the user's desktop |
| Events | `Phyre_PSerialization_PStreamFileWin32_openFile` | Every file the game opens, and which came from a mod |
| Randomness | `Rng_ClockSeed` (`0x00798950`), wrapped | `MsRandMize` (`0x00798890`) seeds the global generator (`0x00c42200`) and the 68 at `0x01135ee0` from the system time (`GetSystemTime` bytes XORed, plus 1). With `--seed N` it gets `N`; `ffx-harness` uses seed 1 unless a test says otherwise |
| Job seeds | the `push <job>` of `JobSchedule_Ch_Cloth_PerCharacter` (`0x00a44b51`) and `JobSchedule_Ch_CalcMiddle_Batch` (`0x00a44ba4`) | The cloth's wind (`Sg_ClothStep` `0x00822de0`), the mouths (`Ch_Mouth`) and the texture animations, eyes included (`chr_texanim_main` `0x0077c8d0`, from `Ch_CalcMiddle_Batch` `0x00833530`), draw from the CRT `rand()`, whose seed is per thread (MSVCR110's `_getptd()` `+0x14`), in jobs that run on whichever JobWorker is free, so they differed between runs (the cloth in every draw capture). The harness queues its own jobs, which seed `rand` for the job from its kind, its first character's place in the character array and ctrl work 0's event frame count at the last frame boundary, run the game's job and give the worker its seed back (original code and Rust alike; `harness.rs` `seeded_job`) |
| Cloth order | `Renderer_PresentFlip` (counted when its original returns) and the seeded cloth job | In lockstep a cloth job waits (at most 2 s, logged) until every flip queued before it has been presented, so the render thread has staged the previous update's cloth vertices (`ClothInstancingDynamicMesh_stageStreams_006e2000`) before this update's submit (`ClothInstancingDynamicMesh_submit_006e28f0`) checks the slot's flag; without it a late stage left a slot one update behind (Tidus's hood, `docs/host.md` "The cloth race"). `FFX_HARNESS_CLOTH_ORDER=0` turns it off; `stats` counts `cloth_waits` |
| Speed | `Phyre_PTimerWin32_GetTime` (`0x0042fd80`), wrapped; the main loop's `call [Sleep]` (`0x0062f3bb`) | The main loop (`Game_Main`, `0x0062ee50`) runs a frame (`0x0062e340`) once `DAT_00c30e88` × 1/59.94 s have passed on `Phyre_PTimerWin32_GetTime`, and sleeps away the rest. With `--fast` that one `Sleep` returns at once and adds its time to the clock: frames run back to back (461 a second instead of 30–60) while the game still sees one frame interval per frame. `ffx-harness` uses it by default. On the virtual clock (`--virtual-clock`) the clock starts at 2^20 s (`VIRTUAL_START`, not the wall clock's FILETIME reading of about 1.34e10 s, whose f64 rounding differed in every run) and the `Sleep` moves it to the next frame's time exactly (`g_AppStartTime` + `g_FrameLimiterLast` + one interval, plus 1e-9 s) instead of the whole ms the limiter chops it to, so every frame is one interval long and time differences repeat (`docs/drawdiff.md`, "Noise in cdsp0000") |
| Sandbox | `SHGetFolderPathW` | With `--home DIR`, the Documents folder is `DIR`: the game reads and writes `GameSetting.ini` and its saves (autosaves too) there. `ffx-harness` makes `DIR` a fresh copy of the user's `Square Enix/FINAL FANTASY X&X-2 HD Remaster` before each launch, so tests can load the user's saves and never change them, with the sandbox's own `GameSetting.ini` in place of the user's ("Sandbox settings" below) |
| Loader turn | `AsyncLoadManager_threadMain_00691360` (`0x00691360`), wrapped; `Phyre_PMutex_lockInner_00431850` (`0x00431850`): its port asks the turn first, or a wrapper does around the original when the port is off | In lockstep the asset loader takes the render lock only in a turn at each frame boundary, until its requests are done, instead of in the real-time gaps between the render thread's holds, so a load takes the same number of frames whatever the update's real time ("Load pacing", `loader_turn.rs`) |

## Frames and threads

The game updates on the main thread and draws on Phyre's render thread
(`Phyre_PRendering_PRenderThread_threadEntry`, `0x00616010`). Each pass of
`Game_Main`'s loop (`0x0062ee50`) runs `App_Frame` (input) and
`Phyre_PFramework_PApplication_frame` (`0x00627940`), which calls the
update, `FFXApplication_animate` (`0x0042f520`: `updateFFX` `0x00822840`,
`Sg_MainLoop` `0x00820ae0` with `Sg_FrameSync` `0x00821e80` inside, unless
the PC menu is up), then the frame's render commands and
`Phyre_PRendering_PRenderer_flip` (`0x005b6af0`), which queues a flip
command (`0x16`). The render thread runs the queued commands (a ring of 16
slots) and, for the flip, `Renderer_PresentFlip` (`0x00593760`), which
calls `IDXGISwapChain::Present`. So the render thread draws and presents
update `n` while the main thread already runs update `n + 1`.

Until 2026-10-24 the harness did everything in `Present`, on the render
thread: the trace caught the main thread's next update half-done
(one-frame in-between values, event-agency below), `call` ran game code
beside the main thread, and lockstep held only the render thread. Since
then (harness-main-thread):

- **Frame `n`** (`frame`, `wait`'s replies, the trace's first column) is
  the boundary after `n` updates: the entry of `FFXApplication_animate`,
  wrapped. There every update before has finished, the next has not
  begun, and the previous frame's flip is queued. The trace samples there,
  and the main thread's jobs (`call`, `wait`, `press`'s release,
  `waitfor`, `holdfor`, `loadsave`, `snapshot`, `fpucw`, `pin`) run
  there. `callnext` runs its call at the start of the next update
  instead, once the boundary is left ("Movies in lockstep").
- **Lockstep** holds the main thread at the boundary until the script
  allows more updates: one update per frame of `wait`, `press` or
  `waitfor`, as before, and now nothing of the next update runs while the
  script reads, writes or calls. The render thread is held too (below);
  the JobWorker threads have no work then (the update hands them theirs).
  The asset loader and the other threads keep running.
- **The virtual vsync** (`--virtual-clock`) runs at the boundary, just
  before the update, instead of in `Present`; before the first update (the
  start-up screens) it still runs from `Present`.
- **Screenshots** show the update the boundary follows. The flip wrapper
  notes, for each queued flip, the frame it was queued at (the update it
  draws); `Renderer_PresentFlip` tells `Present` which that is. `shot`
  asks for the image of frame `n` (the current one) or a later one, and in
  lockstep the present of update `n` waits until the main thread has left
  boundary `n`, so a shot taken while the main thread is held at `n` is
  that image. The reply says which: `ok 1280 720 update 435`. A shot thus
  shows the same update the trace and `waitfor` saw at that frame: a shot
  after `waitfor` on ctrl work 0's count `101` shows the update in which
  the count became 101. Before, the shot was the image of the update
  before (count 100, "PhyreEngine draws frame N while the main thread
  computes N + 1"), so every recorded screenshot moved by one update and
  the originals were recorded again. In real time (no lockstep) a shot is
  the first image of the current update or a later one.
- `Game::launch` is ready at the first present (`stats`' `presents`), not
  at the first update: the memochek logo, where `load direct` presses
  Start, starts with the first update and in fast mode lasts about 120
  frames.

Every flip and present is counted (`stats`: `presents`, `flips`,
`flips_run`); in every run so far the three agreed, the start-up screens
included, and the log says so if a present ever comes without a flip's
label. A present waits at most 5 s for the main thread to reach its
boundary (a main thread that waits for the render thread there would
deadlock otherwise; none is known), and logs it.

XInput is not used: the game creates XInput devices only for controllers
found while enumerating DirectInput devices at start-up
(`0x006240e0`), so without one it never calls `XInputGetState`.

**Import counts.** The standalone harness's `importprof [on|off]` command
(or `FFX_HOST_IMPORT_PROF=1` at start) counts calls and, for `memcpy`,
`memmove` and `memset`, bytes per import. A bare `importprof` replies with
the top 24 as `DLL!name=calls/bytes` and resets them. See `docs/host.md`,
"Import counts".

## Input facts

`Input_BuildPadMap` (`0x006315c0`) pairs each of the 81 bindings
(`GameSetting.ini` `ffxKeyBinding`, defaults at `0x00c8a538`) with a pad
bit; `Input_KeyHeld` (`0x00629d50`) treats a binding ≥ 28 as Phyre key
`binding − 28` (keys 0–25 A–Z, 26–35 digits, 36 Esc, 49 Enter, 63–66
arrows; scan codes at `0x00c30e90`); smaller ones are pad buttons.

The pad word is the PS2 pad data with its two bytes swapped:

| Bit | Button | Default key |
|---|---|---|
| `0x1` / `0x2` / `0x4` / `0x8` | L2 / R2 / L1 / R1 | PgUp / PgDn / S / D |
| `0x10` | Triangle (menu) | V |
| `0x20` | Circle (confirm: the Japanese layout) | C, Enter |
| `0x40` | Cross (cancel) | X, Backspace |
| `0x80` | Square | Z |
| `0x100` / `0x800` | Select / Start | N / B |
| `0x1000` … `0x8000` | Up, Right, Down, Left | arrows |

Read back from the pad word with the keys held; Esc gives `0x1` too but
opens the PC menu.

## Two kinds of input

The game proper (field, battle, the PS2 menus) reads the PS2 pad word:
drive it with `press`/`pad` and button names. The Flash (Iggy) screens,
the title menu and the PC menu (Esc), read raw keys instead: drive them
with `key` (arrows `c8`/`d0`/`cb`/`cd`, Enter `1c`, Esc `01`).

## Observed

- Frames keep coming and input keeps working with the window in the
  background; screenshots are 1280×720 BGRA.
- Esc opens the PC menu; the arrows move its cursor and X closes it.
- The opening (campfire, credits) is the title event's attract scene; it
  runs about 4,800 frames, then the title menu (Load selected) appears. The
  title event opens `titl00` when the opening starts. Start (B) skips it, even
  as a 2-frame tap, once the opening is a few seconds in (title about 280
  frames later; `examples/skip_probe.rs`). Inputs are taps of a few frames:
  menus repeat a held direction.
- Title: Up arrow, Enter starts a new game; the Sphere Grid choice takes
  `press down` and `press circle` (confirm), then the Soundtrack choice
  (Arranged or Original).
- Load: the title's cursor starts on Load; the save list and its Yes/No
  are Flash screens (Enter, arrows). Slot 1 of the user's saves starts on
  the salvage ship deck (`cdsp0000`), in the field: the D-pad turns Tidus.
- Loading without the menus: `loadsave <slot|windows path>` runs what the
  Load menu runs once a save is picked (`docs/formats/save.md`);
  `screens::load_save_direct` (replay line `load direct <slot|path>
  [script]`) taps Start until the title proper runs and sends it there.
  The save's event opens about 3 s sooner (1.6-2.2 s after the first frame against
  4.3-5.2 s), with no key presses to lose, and the state matches the menu
  path's (the replays give the recorded originals' events and
  screenshots). The replays use it; `load N` (list entry N) stays.
- `ffx-host` refuses a load while a battle stands (`g_BtlStatus`
  `0x0112a8e0` not 0): `loadsave` and `devsave` answer `err a battle stands
  ...`. The Load menu is only reachable from the title; sent mid-battle,
  the load jumps the map under the running battle and the update never
  ends. Traced (2026-12-03, a build with temporary prints, save 29 then an
  `encounter`, one hang in three runs): the main thread spins in
  `Chr_WrapAngle` (`0x0082ba70`, under `Ch_GetRot`, `MsGetChrDir`,
  `MsGetDirDivide`, whose callers are the natives `0x700d` and `0x702c`)
  on a character rotation of -3.26e36 (`0xfc1ce8d0`): a step of
  6.283184 cannot change a value that large, so the loop has no exit. The
  original's `Chr_WrapAngle` has the same loop (`ffx-oracle`
  `chara.rs`, `the_original_wrap_angle_never_ends_for_a_huge_angle`: it
  runs out of instructions on that value and on infinities), so the port
  is not what loops. Open: that a real FFX.exe run reaches the same
  rotation after the same mid-battle load was not run (the hook build was
  not tried); the load is refused as a harness precondition. End the
  battle first (`autobattle`, `waitstate battle-ended`). `ffx-hook`'s own
  `loadsave` and `devsave` (the commands `ffx-harness` sends to the
  original) have no such guard. No replay in `tools/replays` loads after a
  battle starts.
- Developer saves: `devsave <n>` (replay line `load devsave N [script]
  [lockstep]`) loads one of the 110 saves the developers left in the
  archive, by their own loader ("Developer saves" below).
- Battles start from the field without walking into one:
  `screens::start_battle(field, group, formation)` writes the request a
  random encounter makes (`MsBattleEncountExe`, `0x00780d10`) and raises its flag;
  `MsBattleProcess` (`0x00790c10`) loads it on the next frame. While the
  field is still loading, `MsBattleExeClear` (`0x00781530`, called by the
  event set-up and `AtelUpdateBattleStatus`) drops the request; with games
  side by side the field loads slower in frames than the replays wait, so
  `start_battle` raises the flag again every 30 frames while it is down
  and no battle has begun. The field table
  (`*0x0112a9c8`, count `0x0112a9d0`, 14-byte entries: map number, group
  offset, first formation, name) lists all 96 battle fields; entry 3 is
  `cdsp00`. Actors are `*0x011334d4 + index × 0xf90`; a monster's max HP is
  at `+0x594`, its HP at `+0x5d0`.
- `examples/mod_probe.rs` plays into the first scene with any mod file and
  reports whether the game read it and survived; it found that grown PS2
  files were cut at their original size (`docs/hooking.md`).

## Coverage mode

`FFX_COVERAGE=<file>` (passed on by `tools/run-game.sh`, `/p` in `WSLENV`)
makes `ffx-hook` put a one-time `int3` on the first byte of every function
listed in `<file>` (`<address> <first byte>` lines, from
`tools/coverage.py candidates`) whose byte no hook or patch owns. The
vectored handler (`log.rs`) restores the byte, appends the address to
`<file>.hits` and resumes the function. Keep `<file>` on the Windows drive:
the hits file is opened once per first hit. `tools/coverage-run.sh` runs
the replays and `tools/replays/coverage-session.txt` on every save in the
game slot and merges the hits into `symbols/coverage.txt`; the last run's
logs and outputs are in `~/ffx-work/agents/coverage/`.
`COVERAGE_ALL=1` arms every function of the dump instead (55,871, the
statically linked `PhyreEngine` and CRT included; `coverage.py candidates
--all`) and leaves `symbols/coverage.txt` alone; `COVERAGE_CANDIDATES=<file>`
arms the lines of that file instead (same format and the same "alone";
`tools/phyre-classes.py --script-traps DIR` writes the script layer's entry
points that way, m5-phyre-scope); `COVERAGE_REPLAYS` picks
the replays, `COVERAGE_DIR` the folder. `tools/coverage-phyre.py <hits>`
groups such a run's hits by module and `PhyreEngine` subsystem (the M4
pilot's measurement, `~/ffx-work/m4/pilot-report.md`). Every launch arms
all candidates again, so each run's own hits are the lines it appends:
`coverage-run.sh` keeps them as `<tag>.hits` in the folder too.
`tools/coverage-new.py DIR TAG... [--pilot HITS] [--out FILE]` lists the
platform functions (the `phyre` module, and the `glue` and `platform`
classes) those runs reached that no `ported!` line hooks and no M4 list
(`~/ffx-work/m4/port/*.list`) holds, by module, with the first run (in the
order given) that reached each. Each hit is one
write since 2026-10-25 (before, `writeln!` could split a line and other
threads' lines landed inside it).

### The stage 1 gate in the hooked game

M5 stage 1's gate (`docs/rewrite-plan.md`) wants no original `.text`
code running across the main, extra and audio lists, the movie libraries
that stage 2 replaces excepted. In the 32-bit hooked game (2026-11-11,
m5-wp2-coverage):

```bash
FFX_MAGIC_RUST=1 tools/coverage-run.sh --rust            # main + extra lists, then the audio list
COVERAGE_DRY=1 tools/coverage-run.sh --rust              # the plan only, no game
FFX_GAME_DIR=~/steam-games/FFX-X2-HD python3 -I tools/coverage.py report DIR/*.hits
```

- **Hooks.** Every hook is on (the replay player without `original`),
  with the overlays' Rust ports (`FFX_MAGIC_RUST=1` unless set; other
  environment, such as `FFX_RUST_AUDIO`, passes through `run-game.sh` as
  usual). The hook is built once at the start (`FFX_NO_BUILD=1` for the
  launches).
- **Candidates.** `coverage.py candidates --rust`: every function of the
  dump (`tools/progress.py`, 57,003 on 2026-11-11) but the 836 in the
  movie libraries (libvpx, mkvparser, libogg, libVorbis: the ranges of
  `docs/formats/platform.md`, "Code", kept in `tools/unicorn-report.py`),
  56,167 lines. The hook arms only an entry whose first byte is still the
  original's, so the 23,873 hooked entries stay unarmed and about 32,300
  are armed (the dropped and dead functions among them). Each hit is
  therefore a function that ran its original code from its entry.
- **Runs.** `run-all.sh --list` and `--extra --list` give the replays (28),
  then the audio list (`--audio --list`, 5) runs again with
  `FFX_AUDIO_WAV` (tag `<replay>-audio`; `COVERAGE_AUDIO=0` leaves it
  out). No coverage sessions unless save slots are given. Each run gets
  1,800 s, one game after the other in one slot (`in-game-slot.sh`);
  traces are recorded but not compared (`run-all.sh` does that).
- **Output.** `symbols/coverage.txt` is left alone. Each run's hits stay in
  `$COVERAGE_DIR/<tag>.hits` (default `%TEMP%\ffx-coverage`), and
  `coverage.py report` names them by module (`progress.py`'s rules; the
  movie libraries apart) with the runs that reached each, in
  `rust-report.txt`; the last line counts the distinct hits: the gate
  passes at 0.
- **What it can't see.** A hooked entry is never armed, so an original that
  runs behind its hook (a wrapper calling its trampoline) does not show,
  nor does code entered other than at a dump function's start. Overlay code
  is outside `FFX.exe` and not part of this gate (its Rust/Unicorn counts
  are in the hook log's overlay lines). ffx-rust's profile below sees
  every basic block instead.

### Unicorn coverage in ffx-rust

`ffx-rust --profile FILE` (`docs/host.md`) lists every function that ran
in Unicorn: `FFX.exe`'s `.text` by `ffx.sym`, the C runtime DLLs by their
nearest export, the spell overlays by their nearest entry, by basic blocks
(module, start, name, calls, blocks, clock samples). It is the stage 1 and
stage 2 gates' measurement in `ffx-rust.exe`, where every emulated block
is seen, not only function entries. Through the harness (2026-11-11,
m5-wp2-coverage):

```bash
FFX_HARNESS_EXE=rust FFX_HOST_PROFILE=1 tools/replays/run-all.sh            # main list
FFX_HARNESS_EXE=rust FFX_HOST_PROFILE=1 tools/replays/run-all.sh --extra    # extra list (devsaves included)
FFX_HARNESS_EXE=rust FFX_HOST_PROFILE=1 tools/replays/run-all.sh --audio    # audio list
python3 -I tools/unicorn-report.py RUN/rust/*.profile.tsv [--gate] [--top 0] [--tsv FILE]
```

- `tools/run-game.sh --rust` with `FFX_HOST_PROFILE=1` adds
  `--profile ffx-rust.profile.tsv` (in the game or instance folder) and
  `--sym` the checkout's `symbols/ffx.sym`; `FFX_HOST_PROFILE=<file>` (a
  WSL path) writes that file instead. Without `--rust` it is ignored with
  a note. `FFX_RUN_GAME_DRY=1` prints the program, its arguments and
  `WSLENV` and starts nothing. `Game::launch` passes the environment on,
  so a test or replay that sets `FFX_HOST_PROFILE` gets the file too.
- Under the harness the test's `quit` ends the process before
  `ffx-rust`'s own report, so `quit` writes the profile first (every
  thread's, running or ended; through a `.part` file and a rename) and
  notes `profile: N functions in Unicorn, <path>` in `ffx-rust.log`. A
  game killed instead (a replay's timeout, a crash) leaves none.
- `run-all.sh` with `FFX_HARNESS_EXE=rust FFX_HOST_PROFILE=1` copies each
  replay's file from its slot's folder to `<run>/rust/<replay>.profile.tsv`
  (a path in `FFX_HOST_PROFILE` becomes `1`: the replays run side by
  side) and at the end prints `tools/unicorn-report.py --brief` over them:
  functions and blocks per replay and module, the sums, the `FFX.exe`
  functions, and the gate line; the full report and the summed rows go to
  `<run>/rust/unicorn-report.txt` and `unicorn-summed.tsv`. The exit code
  stays the comparison's.
- `tools/unicorn-report.py` reads saved TSVs too. Modules: `FFX.exe`, the
  movie libraries (counted apart: stage 2), `MSVCR110`, `MSVCP110`, the
  overlays (each `magic_*.dll`; an overlay function is its file and offset,
  since every load maps it at a fresh address) and other. `FFX.exe` rows
  are named again by the `ffx.sym` function containing their start
  (`--no-sym` keeps them), so a profile written without `ffx.sym` still
  sums by function. `--gate` exits 1 when an `FFX.exe` function outside
  the movie libraries ran; `--self-test` runs its unit tests.
- Beside each profile, `<replay>.entries.tsv` (`ffx-rust.entries.tsv`
  in the slot's folder; module, target, name, calls) lists the calls from
  Rust into Unicorn by target: the originals that ports and imports still
  call, where the emulated code starts, so what to port next. A target no
  `ffx.sym` function starts at is named `<containing>+0x<offset>` (code
  after a symbol, an unnamed function). Since 2026-11-12 (m5-wp5) a
  block's clock samples count only time inside the emulator: before, the
  Rust time between two emulator runs went to the first block after it
  (gate run 1 charged its ports' time to `crt_memcpy_thunk`).
- Profiling costs time: a block hook on every thread. The replays' 3,600 s
  (`FFX_REPLAY_TIMEOUT`) leave room for it; nobody has timed a whole list
  with it yet.

### Bad accesses in ffx-rust

M5 stage 4's check (docs/rewrite-plan.md): no code path builds a host
pointer from an arena address without the arena base. The static half is
`tools/check-hostptr.py` (docs/host.md, "The arena"); the run-time half is
`ffx-host`'s counter of accesses outside the arena's regions: a port's
read or write through `ArenaMem` at an address no region covers (a host
pointer cut to 32 bits lands there, or a game pointer that is still 0)
reads zeros, drops the write and counts (`crate::log::bad_access`).

- `ffx-rust.exe` prints the count as one line, `bad_accesses: N` (with the
  first 16 when there are any: `read 4 at 0x00000010`, ...), at the
  harness's `quit` (stderr, so `ffx-rust.log`) and in its own report.
  With `FFX_HOST_NOTES=1` each of the first 16 is a note as it happens
  (`bad access: read of 4 bytes at ...`).
- `tools/replays/run-all.sh` with `FFX_HARNESS_EXE=rust` (the main list,
  `--extra` and `--audio`) reads that line from each replay's
  `<run>/rust/<replay>.ffx-rust.log` and fails the run when one has
  `N > 0` (`== <replay>: FAIL, bad_accesses: ...`). A log without the line
  (the run never got to `quit` or its report) is noted, not failed: that
  replay has failed already.
- The harness's own reads (`read`, `readp`, the trace) check the mapping
  first and never count: the developer saves' trace reads through a
  pointer still 0 on the field (`replay-compare.py --null-first`) don't
  fail a run.
- Last counts before this check (2026-10-29, `~/ffx-work/m5/host-merge`): 4,
  12 and 27 in three boots of that day, at `0x8`/`0xc`, `0x040dfffa..e`
  and low addresses; the user's free play of 2026-11-11 (43 s, the report
  path) had none. The first lists run with the check will say where they
  stand now.

## Hook-hit mode

Coverage mode skips every byte a hook owns, so it cannot say which ported
functions run. `FFX_HOOK_HITS=<file>` (a WSL path, best on `/mnt/c`;
`tools/run-game.sh` passes it on with `/p`, and the harness and replays
inherit it) does: after the hook table is installed, `ffx-hook`
(`crates/ffx-hook/src/hook_hits.rs`) puts a one-time `int3` over the `0xe9`
of every installed hook's `jmp`. The first call through a hook traps into
the vectored handler (`log.rs`), which puts the `0xe9` back, appends
`0x<address> <name>` to `<file>` and resumes at the `jmp`, so the shim runs
as usual. Hooks turned off with `FFX_HOOK_DISABLE` keep their original code
and are not armed.

- Cost: unset, nothing is armed and the shims, thunks and patch sites are
  those of a normal run (no flag or branch on any path). Set, each hook
  costs one exception and one append the first time it runs, nothing
  after. A replay gives the same events either way. (Until 2026-10-24
  menu-save's save and load copies showed an in-between state for a frame
  with the slower first calls, and `--hits` left those ranges out: the
  render-thread trace's doing, see menu-save below.)
- Crash-safe: each hit is one `WriteFile` in append mode with no user-space
  buffer, so a game that dies leaves every hit it had, and lines from
  several threads never interleave.
- It counts hooks the game enters. A port that a module crate calls as Rust
  (not through the original's address) is not counted on that path.
- Don't take snapshots in this mode: the image holds the `int3`s that have
  not fired yet.

`tools/replays/run-all.sh --hits` runs and compares the replays with the
mode on (one hits file per replay in the run folder's `hits/`), then plays
`tools/replays/coverage-session.txt` on the Rust side for each save in
`FFX_HITS_SAVES` (default `0 1 2 3 5`), merges the hits into
`symbols/hook-hits.txt` (the union of every run, addresses only) and writes
the report (`FFX_HITS_REPORT`, default
`~/ffx-work/agents/coverage/hook-hits-report.txt`). `tools/hook-hits.py`
does the merging and reporting on its own:

```bash
python3 -I tools/hook-hits.py merge FILE.hits...
python3 -I tools/hook-hits.py report [FILE.hits...] [--only] [--out REPORT]
```

The report gives, per hook file (`crates/ffx-hook/src/ported/*.rs`) and per
module (`tools/progress.py`), the ported hooks that ran against those
hooked, in functions and bytes (body sizes from the Ghidra dump), the
biggest areas (name prefixes) that never ran, and every port that never
ran, biggest first.

The event-script natives are mostly invisible to this mode (rp-events2,
2026-10-24). The interpreter runs in Rust (`Script_Run`), and its native
dispatch (`run::script_call_native` / `_poll_` / `_finish_`) looks each
table entry up in `native::find` (and the per-module `find`s it chains to)
and calls the Rust version directly, so the native's own hook, and its
`int3`, is never entered. A native counts only when other code calls it
through its address: `Native_MsgOpen` and `Native_MsgSetPos` by
`AtelOpenChoiceWindow`, for instance. In a Rust run of
`event-agency.txt`, which calls `Native_MsgSetText` for every message, the
first byte of `Native_MsgSetText` (`0x00857870`) still held the unfired
`int3` after the book's text was on screen. The `Native_` line of the
report ("never ran") therefore lists natives the replays do run; coverage
mode on the original code (an `int3` on every hooked port's first byte
with `--hook-disable replacements`) counts them. Run that way, the ten
replays and the five coverage sessions reached 4,950 hooked ports, 432 of
them natives, where the hook-hit union of the same runs has 3,512; the
candidates file is every `ported!` address with its first byte
(`~/ffx-work/rp-events2/natcand.py`, `covrun.sh`, `covattr.py`).

## Snapshots and replays

Two tools for checking Rust replacements against the original code on real
game state (`docs/rewrite-plan.md`):

- `snapshot <windows path>` writes the game's memory (private regions and
  `FFX.exe`'s image, in 1 MiB LZ4 blocks; `ffx_bridge::snapshot`) on the
  game thread between frames. `ffx-oracle` loads it (`Oracle::from_snapshot`)
  and runs original functions on it; a field snapshot is 461 regions, 395 MB,
  61 MB on disk.

  ```bash
  cargo run --release -p ffx-harness --example snapshot -- 'C:\Users\…\Temp\field.snap' 1 120
  FFX_SNAPSHOT=~/ffx-work/snapshots/field.snap cargo test --release -p ffx-oracle --test snapshot
  ```
- Replays (`ffx_harness::replay`): a script of harness commands played
  twice, once with `--hook-disable replacements` (the original code) and
  once with the Rust replacements, each tracing hashes of chosen memory
  ranges every frame (`trace`). With `--virtual-clock` the game's clock
  never follows real time, and after `lockstep on` frames advance only as
  far as `wait` and `press` say, so the same inputs land on the same frames:
  two runs of `tools/replays/field-walk.txt` on the original code agree on
  every frame.

  ```bash
  cargo run --release -p ffx-harness --example replay -- tools/replays/field-walk.txt 'C:\…\orig.trace' original
  cargo run --release -p ffx-harness --example replay -- tools/replays/field-walk.txt 'C:\…\rust.trace'
  cargo run --release -p ffx-harness --example replay_diff -- /mnt/c/…/orig.trace /mnt/c/…/rust.trace
  ```

Loading took a varying number of frames (the asset loader runs on its own
thread; see "Determinism" in `docs/rewrite-plan.md`). Since 2026-10-26 the
loader's turn makes a load take the same frames in lockstep ("Load
pacing" below), but outside lockstep it still varies, and scripts still
wait for game state where it matters (`waitfor <range> <hex> [mask] [frames]`:
advances frame by frame until the bytes match; a battle is under way when
`0x0112a8e0` is 1), and `tools/replay-compare.py` compares two runs by
their events: each trace range as its sequence of distinct values, and the
call logs (`FFX_HARNESS_CALL_LOG`, written by Rust replacements) per
stream. `tools/replays/battle-attack.txt` gives the same events on the
original and with the Rust random numbers and kernel lookups:

```bash
cargo run --release -p ffx-harness --example replay -- tools/replays/battle-attack.txt 'C:\…\orig.trace' original
cargo run --release -p ffx-harness --example replay -- tools/replays/battle-attack.txt 'C:\…\rust.trace'
tools/replay-compare.py /mnt/c/…/orig.trace /mnt/c/…/rust.trace
```

The field replay's screenshots are compared coarsely (`shot-compare.py
--coarse field-walk`, `compare_coarse`). Until 2026-10-24 the deck's sway,
light and searchlight beams were not pinned down by the replay: the asset
loader took a varying number of frames ("Determinism" in
`docs/rewrite-plan.md`), so the map's animations were at another phase
when the shot was taken. The shots are now pinned to the event's clock
(below); the coarse comparison stays. The
sway is not a sub-pixel shift: over 47 runs (2026-10-17 to 2026-10-20) the
scene sat 0 pixels across and -9 to +6 down from the recording, in a few
discrete steps, with the near railing moving further (parallax, roll).
Runs that swayed 4-5 pixels scored 25-26 on the old median-shifted block
check (limit 25; effects rounds 32 and 36) although the geometry was the
same. The comparison therefore:

1. finds the one shift (up to 4 across, 16 down) that best lines up the
   scene below the top 240 rows, on gradients (light does not move them);
   a shift at the edge of that range fails as a wrong camera. The scene's
   four quarters are then lined up on their own (8 pixels around that):
   the right half sitting lower than the left (roll) or wider apart
   (zoom) by more than 4.5 pixels fails. The sway reached 3 (roll) and 2.5
   (zoom); a camera rotated by 1 degree gives 6.5 to 12.5, zoomed by 2 %
   6.5 to 11, both with the minimap left in place (0.5 degree, 4 to 5,
   mostly passes);
2. compares 20x20 blocks' mean colour per channel, after the median
   difference (the light step), each block allowed to match within 3
   across and 6 down of that shift;
3. gives each block the limit 13 + 1.4 x its mean gradient in the original
   (levels per pixel): edges turn a leftover shift into a difference,
   flat deck does not, so a missing model on the deck shows against a low
   limit. A block's limit is at least twice what the two original runs
   differ by there;
4. leaves out the searchlight beams: the top 240 rows, the sky behind the
   crane (field-walk-1 x 880-1280, y 240-400), the beam's end
   (field-walk-2 x 600-700, y 240-320 and x 1000-1120, y 240-280) and the
   save sphere's glow (field-walk-1);
5. compares the minimap (x 100-320, y 60-220) unshifted, limit 6: it does
   not sway, so a picture shifted as a whole (2 pixels: 6.9, 4: 14) or a
   missing UI layer (90) fails there.

On the field-walk shots of 47 past runs (94 shots, `~/ffx-work/fwcheck`)
every run since the 2026-10-17 recording passes, the worst at 0.73 of its
block limit (17.2 of 23.5: the round 36 and round 32 runs, 26.0 and 25.7
on the old check), roll and zoom at most 1.0, the minimap at most 1.0;
the 16 runs from before that recording, which all failed the old check
(31-58), pass too (0.92 of the limit, roll 3, minimap 5.4). A real run with
Tidus not drawn fails (48.7, limit 29.2). Synthetic breakage made from
real shots with pillow fails: a character removed (Tidus 43, limit 29;
Rikku 29, limit 26), garbled geometry and dark spikes on the deck (16-24
against 14-17), the camera zoomed or rotated or shifted with the minimap
kept, the minimap removed, the whole picture shifted by 2 pixels or more.
Not caught: a 0.5 degree camera rotation, and a camera shift within the
sway range (20 down on a run already swayed 5 up). Battle and menu screenshots stay
exact.

Since 2026-10-24 the field-walk shots are taken at a fixed point of the
event's own clock instead of a fixed frame count after the load: ctrl
work 0's frame count (`0x01325d94`, `g_AtelCtrlWorks` + 0x1f4, counted by
`Atel_ExecCtrlWorks`, zeroed by `AtelRequireCtrlWork`). The searchlight
sweep and the deck's sway start with the event, and the event starts
once the asset loader is done, so 120 frames after the load the count was
105-111 on an idle machine but 40-75 under load, and those runs scored
17-20 (scene shifted 0, -4 to -9) against a limit of 23.5. At the same
count every run gives the same picture (three runs, 13 counts: identical
scores). The script waits for the count to enter 64..127 (`waitfor` with
the mask `c0ffffff`) and then 37 frames, so the shot is at count 101,
which matches the recording (0.1; 98: 0.6, 110: 2.2); a count that skips
a value cannot be missed, and an event that never runs fails the replay
after 1500 frames (`replay::play` names the line and what the range
held). The walk takes a fixed 358 frames in lockstep, so the second shot
is at count 459. field-walk-1 before: 0.5-20.6 (median 2.2, 8 of 42 runs
above 15, the worst at 0.88 of its limit); after: 0.0-0.1 in all 18 runs
(9 of them beside other games and busy loops), field-walk-2 0.1. With the void
`ClassDynamicGeometry_SetShaderGl` shim of 2026-10-23 (no searchlight
beams, no light orb) field-walk-2 scores 103 against 34.4.
`examples/counter_probe.rs` lists the image's counters that count once a
frame, with how late they started after a load, for pinning other shots.

`tools/replays/boot.txt` (2026-10-24) checks what the other replays skip:
the boot before `load direct`. With no input the game shows the FINAL
FANTASY X PROJECT logo (map `0x15c`, `memochek`), then the opening (map
`0x15d`): credits on black, then the in-engine campfire scene (Zanarkand
ruins, the party, Tidus and Yuna close-ups) with credits, no FMV, about
4,800 frames; Start goes to the title menu (map `0x17`, previous `0x15d`).
The opening keeps time with its music stream, which plays in real time:
in fast mode the same event frame (`0x01325d94`) showed another camera
cut, credit and pose in every run, original code included (three original
runs at count 1200: three different pictures). The script therefore says
`realtime` (`replay::realtime`: no fast mode, no virtual clock, no
lockstep) and pins its four shots to ctrl work 0's count (108 on the logo,
908 and 1208 in the campfire scene, 108 on the title). At the game's own
rate two original runs agree within 9,000-32,000 pixels (a frame of
jitter) and the Rust run matched both (0 pixels). It has no trace ranges;
Until 2026-10-26 each shot was `wait N` after the count entered a range,
then `shot`: without lockstep the game runs on while the replies go back
and forth, so the image came 3 or 4 updates after the wait's end, and
boot-2 failed by 67,860 pixels about once in 20 runs (the one measured: 3
updates, against 4 in the other 20). Now each shot is `shotwhen <range>
<value> <mask> <frames> <path>`: a `waitfor` whose job, at the first frame
boundary where the bytes match, queues a shot of exactly that update;
while one is pending the present of update `n` waits for the main thread
to leave boundary `n`, as in lockstep, so the image cannot be presented
before the shot is queued. The windows are 4 counts wide (mask
`fcffffff`), so a count a slow frame skips still matches (the next
count's picture). A `shotwhen` that matches at the first boundary it
checks fails, because that image may already be gone; start it while the
count is still well below its window.
`run-all.sh --record boot` records it alone (`--record NAME...` leaves the
other replays' recordings alone). About 75 s at the game's rate (until
2026-10-27; it is a lockstep replay now, below).

boot-2 still failed once by 346 pixels (replay-flakes-2): at the game's
own rate a frame of jitter between the music and the updates was left, and
two original recordings differed by 12,301 (boot-2) and 36,884 (boot-3)
pixels. Since 2026-10-27 (replay-flakes4) boot runs in lockstep: fast
mode on the virtual clock, `lockstep on` and `pin` once memochek's map is
up, the same `shotwhen`s. Sound in lockstep (below) keeps the opening's
music on the update count, so the count fixes the picture again. Tried in
replay-flakes3, the game never reached its first update: the hook log
repeated "present of update 0: the main thread did not reach its
boundary", which the harness writes only when lockstep is on and the main
loop has not entered `FFXApplication_animate` yet. `lockstep on` held at
once when the main loop had not started (the map words are set during the
start-up loop), so every start-up present waited 5 s for boundary 0. Now
the main thread takes the requested hold at its first boundary there too.
(In the runs below the map words matched at update 5, after the main loop
had started, so they show that the boot repeats, not this path.) Two
original and two Rust runs side by side gave the four shots the same to
the pixel; the replay takes 18-28 s instead of 75. Its references were
recorded again (the realtime ones are in
`~/ffx-work/replay-shots-nrt.pre-flakes4`). Not all of it repeats yet: the
two recordings agree on boot-1 and boot-2 but differ by 417 pixels on
boot-3 (x 110..927) and 641 on boot-4 (the title, x 842..886), and one of
five Rust runs under load differed from both recordings by 9 single pixels
on boot-2 (x 295..691, y 319..551). Open: something of the opening still
follows real time (not looked into).

`tools/replays/battle-magic.txt` (2026-10-24) plays the one spell
overlay that calls `op_shape_draw` (`0x007ed0c0`): `magic_0481.dll`, its
only caller (`g_MagicImports` slot 242). No command, item or monster
ability plays magic 481: it is an event effect that waits for the event
script's effect flags (`AtelGetEffectFlag` 0..11 and 15, `g_AtelEffectFlags`
`0x01326b70`). The replay starts battle-attack's battle, points the first
item record's effect IDs (`+0x10`, `+0x12` underwater; `MsGetMagicEffNum`)
at 481 with `writep` (`*addr + offset`, like `readp`), has Rikku use it
and sets the flags itself, one more every 60 frames, from the frame the
magic file is loaded (`g_MagicFile_Handle` `0x00c64cac`). Coverage mode
(`FFX_COVERAGE`, `0x007ed0c0`) gives no hit up to flag 5 + 90 frames and a
hit once flag 6 is set: shot 1 is the stage before (flag 5), shots 2 and 3
the burst flag 6 starts (10 and 30 frames in). Since load pacing and
`pin` ("Pinned state", 2026-10-26) the shots are the same to the pixel in
every run, original and Rust, and `shot-compare.py` compares them exactly;
before, the idle swim pose, the bubbles and the burst's pattern moved with
the updates run before lockstep. Traces: the magic ID, the flags and the
actors' HP (the item heals Rikku at the end). About 17 s.

`tools/replays/battle-overdrive.txt` (2026-10-24) plays an overdrive with
its minigame and a summon: Tidus's Spiral Cut with the timing bar hit,
Yuna summons Valefor (entry sequence, party swap), Valefor's overdrive
Energy Blast, Valefor dismissed (the party comes back), and Wakka's menu.
It starts from save slot 5 (story 1470, Valefor, Ifrit and Ixion joined)
in a land battle, `battle 33 0 3` (`genk16_03`, the Djose highroad: Ochu
and Garm), and forces the rest with `write`/`writep` before the first
turn: the battle party (`g_SaveInParty` `0x011307e8`, `MsGetSaveInParty`:
Yuna, Tidus, Wakka), the overdrive gauges (actor `+0x5bc`,
`MsGetChrLimitGauge`; `+0x5bd` the max) of Tidus (100) and Valefor (actor 8,
20), and the Ochu's HP and max (99999), so that Energy Blast leaves the
battle running for the dismissal. The script waits on game state, not
frame counts, wherever the loader's timing shows: whose menu is open
(`g_BtlWindowOpen` `0x023cc08c`, the window character's bit), and each
effect's magic ID and file (`0x00c64ca0`, `g_MagicFile_Handle`
`0x00c64cac`). The timing bar (`TOBtlCtrlTidusLimitWindow`) is hit the
same way every run: in its state 4 the marker (`0x0133d742`) moves by 11
from 118 over 275, the hit zone is 243..267 (at 1280x720), and the script
presses circle once the marker reads 250, so the check sees 250 (or 261 a
frame later). With a longer script (dismiss, two attacks, summon again)
the Ochu KO'd Yuna before her second summon (in a shorter trial it only
hurt her): the monsters' choices follow the frames between the events, so
after changing a wait, check the outcome in the shots again.
Traces, from Tidus's first menu on (it opens on the frame the phase byte
turns 1 in two of five original runs, a frame later in the others): the
magic ID and the file handle's low half (the high half is the module
base), the bar's result (`0x0133d6f3`; its states 3 and 5 last a frame and
one original run skipped 3), the window
bits, `g_BtlSummoner`, the two gauges, the HP of Tidus, Yuna, Wakka,
Valefor, the Ochu and the Garm, and the battle phase. Its nine shots (the
bar, Spiral Cut, Valefor's entry twice, Valefor's menu, Energy Blast twice,
the dismissal, the party back) are checked by eye only: the overdrive's
lightning, the fireflies and the idle poses differ in a few hundred to a
few thousand pixels between any two runs, original or Rust (shots 1 and 5
are only 30% noise, so the exact comparison counted the rest and failed;
the coarse field comparison failed on two original runs too).
`run-all.sh` records them into `orig/eye` and `orig2/eye` (its `eye`
list), out of `shot-compare.py`'s sight, and prints where the Rust run's
are. About 25 s.

Summon timing (2026-10-24, valefor-timing). Measured from its magic ID,
Valefor's entry took 321-350 frames in original runs and exactly 319 in
every Rust run of `run-all.sh`. That is loading, not a port bug. The magic
file's read (`g_BtlEffectReadClear` `0x00c421e8`, counted up each frame by
`Sg_EffectReadPoll` from 0 and set to -1 when it ends) waits for the
file's textures (`SegmentList_AllReady`; the DLL itself is loaded at
once, `g_PrxState` 3 on the ID's frame). It took 38-67 frames in the
original and 10-38 in Rust (with the dense trace below, 140 and 223 in the
original, 23 and 25 in Rust). The effect then starts when Valefor's
effect state (`MsEffectStart`, actor 8 `+0xdfb`) moves from 3 to 4,
which also waits for the summoner's motion (state 3's conditions): never
before ID + 37. Original runs always load later than that, so they start at
load + 1. Rust runs mostly load sooner and start at ID + 37, so 37 + 282 =
319. Per-frame probes (`~/ffx-work/valefor-timing`: actor 1 and 8 records,
`0x0112a8e0`-`0x0112cae0`, the magic and read words, every frame in
lockstep), aligned at the load's end, gave the same change frames for
every word from load + 9 to the entry's end in two original and two Rust
runs, and the same values for Valefor's per-frame words (`+0xf34`-`+0xf4c`).
Before load + 9 only the idle pose differs. Two Rust probe runs that loaded
slowly (42 and 50 frames) took 325 and 333 frames, in the original's range.
Turning off any one module's hooks (`FFX_HOOK_DISABLE`, each
`ported/<module>.rs`, two runs each) left Rust's loads at 10-36 frames
and the entry at 319, so the faster load has no single port as its cause.

So the replay waits for state 4 (`waitfor *0x011334d4+0x8a7b:1 04`)
instead of the file handle. The shots after it (3, 4, 6, 7) show the same
moment of the effect in every run (the two recordings differ in about 350
pixels on shots 3 and 4). The entry's camera still varies: it looks at
Valefor's head from the left in some runs and at Yuna from behind Valefor's
wing in others (shot 4: the ground, or the forest path), with the original
code too (another original run at the same frame matched the Rust run's
angle to 558 pixels, and both differed from the recordings by 457,000).
The script also checks the effect's length
within a frame: the magic ID must still be set 280 frames after state 4
and -1 one or two frames later (281 and one frame until 2026-10-26, see
below); Energy Blast's must be set 257 frames after its state
4 and -1 one or two frames later. Four runs each side gave 282 and 259
(from the ID to state 4: original 41-55 and 66-80, Rust 37 and 49-59) when
`waitfor` still sampled on the render thread. Sampled between two updates
(2026-10-24, "Frames and threads"), the entry still takes 282 in every
run, but Energy Blast took 258 in two original runs (recorded side by side
with the other replays) and over 258 in three run alone (259 in the one
measured to the end): the frame its state 4
shows up at seems to follow the loader's real time (the effect waits for
its textures), and the old sampling hid that.

On 2026-10-26 (replay-flakes) the entry check failed in 5 of 6 Rust runs
beside two other games (0 of 6 alone): the entry took 281 frames from
state 4, not 282. Which one follows how many frames the magic file's
textures took to load (`g_BtlEffectReadClear` from the magic ID to -1):
original runs 24-28 frames (282 in all), Rust runs 13-17 (281, or 282 at
17), and with the frames slowed by a per-frame probe (400 ms a frame) the
load ended 8-10 frames in and every run took 281. The textures load on
`AsyncLoadManager`'s thread in real time. Holding the main thread at the
boundary until that loader is idle (`+0x20`/`+0x2c` clear, as
`AsyncLoadManager_waitTasks_00691d40` waits) stalls it: the loader needs
the main thread's next update to finish, and the replay timed out. Letting
the FMOD thread catch up at each boundary (its 33 ms sound loop waits in
real milliseconds) and waiting for the render thread's queued flips made
Rust runs give 281 in 5 of 5 but original runs still 282 (the load
length differs), so neither was kept. The script then checked 281 or 282
(set 280 frames after state 4, -1 within two frames), as Energy Blast's
258 or 259; six Rust runs three at a time passed (282, 282, 281, 282,
281, 281; Energy Blast 259 in all). A port that ends either effect a frame early or late stops the
replay at that `waitfor` (`timeout at N`), and its cut trace fails the
comparison. The trace ranges cannot show this: they compare each range's
sequence of distinct values, not their frames, and no traced word counts
the effect's frames. Valefor's per-frame words do, but the idle pose
before and after the entry makes them differ between original runs.
Since the loader's turn below (2026-10-26) the entry takes exactly 281
frames and Energy Blast 259 in every run, original and Rust, and the
script checks both to the frame again.

### Load pacing

How many frames a load took in lockstep depended on real time, and the
Rust replacements changed it (2026-10-26, load-pacing).
`examples/load_pacing.rs` (`ffx_harness::pacing`) measures it: it plays
battle-overdrive up to Yuna's summon, then steps one update at a time and
holds the main thread at each boundary for 250 ms (`load_pacing
[original] [ms]`), and counts the updates from the magic ID (`0x00c64ca0`
= `0x253`) to the end of the effect read (`g_BtlEffectReadClear`
`0x00c421e8` back at -1). Each frame it logs the read, whether the loader's
request lists are non-empty (`g_AsyncLoadManager` `+0x20`, `+0x2c`) and
the scene's VFX texture slots and how many are ready (`g_PhyreScene`
`+0x58`, `+0x60`); `stacks` adds every thread's stack (the harness's
`stacks` command: `eip` and the return addresses into `FFX.exe`). The game
test `magic_file_load_paced_like_the_original` runs it on both sides.

What the measurement found:

- `AsyncLoadManager_threadMain_00691360` runs `PhyreScene_loadMagicFileVFXTexture`,
  which queues one cluster per texture; `Phyre_PBinary_loadClusterTextures`
  creates each under the render lock (`0x00c94ee4`, a recursive
  `PCriticalSectionSimple`: `Phyre_PMutex_lockInner_00431850` spins
  on the owner word `+0x10` with 20 ms event waits). Valefor's file has
  26 textures, one top-level hold of the lock each.
- The render thread takes that lock three times a frame and holds the last
  through `Present`, and in lockstep the harness holds `Present` until the
  main thread leaves its boundary (sleeping 1 ms at a time). At every
  sampled boundary the loader waited for the lock and the render thread
  owned it; the main thread took it in none of the load's frames.
- So the loader only got the lock between the render thread's holds, after
  the present hold ended. In the original the main thread's update took
  about 0.8 ms and the flip was queued about 1.3 ms after the boundary,
  before the render thread woke (about 1.5 ms): the render thread went
  straight on and the loader got one texture in about every other frame.
  The Rust update took about 2.5 ms (flip at 3-3.7 ms), the render thread
  waited for it without the lock, and the loader loaded two or three
  textures a frame. Load frames with 250 ms frames: original 21-43, Rust
  9-18; with every M4 hook off, or the M3 ports alone (`FFX_HOOK_ONLY`),
  Rust-like; single modules gave in-between counts, because the cause is
  the update's real time, spread over many ports (in a sampled profile the
  Rust update spends its time under `Ch_CalcMain`, `Ch_DrawMain`, the
  battle window and message functions and waiting for the job workers),
  not one port's logic.

The loader's turn (`crates/ffx-hook/src/loader_turn.rs`) takes the race
out, in lockstep only. When the main thread is about to leave a boundary
(the script is done with that update and its screenshots) and the loader
has work, the harness lets the render thread out of its present hold, its
next take of the render lock waits, and the loader runs with the lock free
until its request lists are empty; then the main thread and the render
thread go on. While the main thread runs an update the loader waits before
each top-level take of the render lock, unless the main thread stays in one
update for 100 ms (it waits for the loader there, as during map loads), in
which case the loader goes on until that update ends. The loader's thread
is noted by a trampoline on `AsyncLoadManager_threadMain_00691360`. The
rule itself (`loader_turn::before_take`) runs at the top of the lock,
`Phyre_PMutex_lockInner_00431850`, which has one hook: p1-load's port
(`ported/p1_load.rs`) calls it before taking the lock, and when that port
is left out (`--hook-disable replacements` for the original code,
`FFX_HOOK_DISABLE`, `FFX_HOOK_ONLY`) `loader_turn::install_fallback`
puts a wrapper with a trampoline to the original at the same address
instead, so the original code runs under the same rule. Measured with it: Valefor's
load ends 2 frames after the magic ID in original, Rust and Rust with no
slowing alike, and battle-overdrive's entry takes 281 frames and Energy
Blast 259 in every run.

The 100 ms rule is the one place left where the loader runs beside an
update, so what it gets done before the update looks at it follows real
time. Each time it frees the loader the hook log says `harness: loader
freed in update N` (since 2026-10-27). On an idle machine that happens
once a run, in the map load's update, with the main thread in
`CdReadSync` (`0x0076c490`, its wait `0x0076e660` drawing the loading
screen between 1 ms sleeps) waiting for the CD read thread. Keeping the
loader out of that wait does not work: tried on 2026-10-27 (the main
thread's stack sampled at the stall), one battle-magic run of three hung
there until the 30 s guard freed the loader, so that read needs the
loader. battle-magic's battle once came 89 updates after `lockstep on`
instead of 87 (replay-flakes-2, three games at once), which a battle-load
update crossing 100 ms would explain (FMOD, which ran on real time until
"Sound in lockstep" below, is the other candidate). Since then the battle
took 77 updates from its request in every run measured (replay-flakes3:
the recordings and the proof runs). If it comes back, the log line tells
whether a stall fell inside the battle's load.

### Pinned state

`lockstep on` makes the frames after it repeat, but not what the frames
before it leave behind: boot, title and `load` run free in fast mode and
take 220 to 430 updates, depending on real time (2026-10-26,
magic-determinism). Three things carried that count into battle-magic:

- `Sg_FrameSync`'s (`0x00821e80`) carries (`f32` `0x012fb7f8`,
  `0x012fb7fc`). The virtual clock's frame is two NTSC fields
  (2 x 0.0166833 s), 0.1% over the 1/30 s logic tick, so the 30 Hz carry
  grows a little each update and about one update in a thousand runs two
  logic ticks (`g_VoiceHold` 2: twice the effect draws in one update).
  Where that double tick fell moved with the update count before
  lockstep, so the shots fell into a few clusters (battle-magic-1 the
  same in runs whose lockstep started at update 296 to 323, another
  picture from 377). The step itself also depended on it: the game time
  is an `f32` (`FFXApplication` `+0x20`, clock - `g_AppStartTime` -
  paused time `+0x28`) and the step (`+0x24`) the difference of two, so
  its last bits came out differently with the clock further on.
- `g_Vu0_R` (`0x00c0a000`) and its seeded flag (`0x00c8f728`): the
  effects' generator (`op_random`, the ppp rand programs), drawn by the
  field's effects before the battle.
- the main thread's CRT `rand()` seed (`op_loop_ffx_after` draws from it
  each update; the job threads' are seeded per job, "How it gets in").

The `pin` command (main thread, between two updates; on the virtual
clock) sets them: the clock to 4096 s past its start, `g_AppStartTime`
so that the game time is 64 s, the paused time 0, `g_FrameLimiterLast`,
`+0x20`, the shaders' `GlobalTime` (`+0x3b0` and its copy `+0x120`: 0,
since replay-flakes6), the running update's step and the play-time stamp
(`0x01325b84`) to match (the next frame is one interval on, every step
one frame), the emulated vsyncs from the new time, both carries 0,
`g_Vu0_R` `0x3fb5a5c3` (seeded), the main thread's CRT seed 1, and the
title's water frame and draw count (`g_TitleWaterFrame` `0x00ccba09`,
`g_TitleWaterDraws` `0x00ccba0a`: 0, since replay-flakes7; "The title
band" below). It answers what it pinned. The game's own generators need nothing: loading
a save seeds them. A replay that needs it says `pin` right after
`lockstep on`. battle-magic, battle-attack, menu-save and menu-shop do,
and event-besaid since audio-check (2026-10-26; its FMOD capture differed
between unpinned original runs, "Audio capture" below), as do the extra
list and the draw-gate replays. Since replay-flakes (2026-10-26) every
lockstep replay of the main list does ("Lockstep from the load"); the
realtime ones don't.

Measured on battle-magic: without `pin`, original runs as well as Rust
runs landed in four or five pictures for shot 1 and in three for shots 2
and 3 (Rust always in other ones than the 2026-10-26 references, whose
two recordings had happened to start lockstep 6 updates apart); with
`pin`, three original and three Rust runs gave the same three pictures to
the pixel, whatever the update lockstep started at (269 to 370).

The same pre-lockstep state moved the small differences in battle-attack,
menu-save and menu-shop (pixel-regress, 2026-10-26). They had been blamed
on the p1 and p6 ports and on h3's `PhyreScene_setupSamplers`:
- the cursor glow's left edge, a 1-2 px column: battle-attack-1 x 73..74,
  y 549..561, menu-save-6 x 545..546, y 251..261, and menu-shop-2/-6/-7.
  It passed as a streak.
- battle-attack-1's idle pose (fish, Tidus, Rikku): 100 to 960 px on
  model edges, which failed the compare.
Unpinned, six original-code runs on main bff2df29 gave all of them: the
glow in 5 of 6 runs, a 165 px pose difference in 1. 25 Rust runs gave
them at about the same rates, with or without other games in the slots.
No port caused them. With `pin` in those three replays, three original and
three Rust runs gave every shot of the three replays the same to the
pixel, except battle-attack-2 (x 141..472, y 185..287) and menu-save-4
(the title, which loads in real time). Those two differ between original
runs either way. The three replays, with menu-browse and menu-grid,
were recorded again with `pin` on 2026-10-26.

`pin` cannot fix one more source of drift. `lockstep on` can take hold a
few updates late after `load direct`, with the map already running. Every
run so far had the same gap from `lockstep on` to the first `waitfor`
(battle-attack 88 updates, menu-save and menu-shop 66), except one
recording, made with three games starting at once: 87, 54 and 59. Its
shots differed everywhere. Check those gaps in the replay output (`.out`)
before trusting a recording. (Since 2026-10-26 the main thread itself
turns a requested lockstep on, at the top of the first boundary it enters
after the command; before, the hold could also fall on the boundary it was
already in, which changed battle-attack's audio in two of 42 runs: "Audio
capture" below. `lockstep on` now answers the frame it holds at, where it
answered the frame before.)

### Lockstep from the load

The late hold above was the menu swirl flake (2026-10-26, replay-flakes).
menu-grid-7 and -8 differed by 1,098 and 1,564 pixels in one Rust run of
18 kept, only in the animated lightning texture behind the name banner
(Valefor's status and abilities, x 187..438, y 151..192); menu-shop-1..7
once the same way. That run's `lockstep on` held 56 updates before the
first `waitfor` (count 64), where every other run held 65: the reply to
`load direct` had come back 9 updates later, at 461 updates a second in
fast mode, while three other games ran. The `pin` after it then fell 9
updates later in the map's start-up, so the menu opened at another game
time and the banner's animation, which follows it, was at another phase.
The text, the traces and everything else matched.

So the main list's replays now say `load direct SAVE SCRIPT lockstep`
(`screens::load_save_direct_lockstep`): the harness's `loadsave <save>
lockstep` makes the load and holds the main thread in lockstep at that
same boundary (the job sets `ALLOWED` to the boundary it runs at), and
the replay steps one frame at a time until the save's event script opens.
The whole map load then runs in lockstep, and the script's `lockstep on`
(still there, a no-op now) and `pin` come at the same update of the load
in every run. The frames before it (boot, title, the taps of Start) still
run free, and `pin` takes care of what they leave. Since 2026-10-27
(replay-flakes3) draw-field, the scene gates' replays (`draw-gate-*`) and
the extra list (`settings-*`, `iggy-menus`, `battle-ifrit`) use it too,
and draw-field pins; their references were taken again (draw-field
`ref2-{a,b,c}`, the gates `dg-<replay>-q1/q2`, the extra recordings). The
older `draw-<map>` capture scripts keep the old form.

Measured: menu-grid, three original runs side by side, gave identical
traces frame for frame (aligned at their first line) and identical shots,
lockstep 65 updates before the first `waitfor` in each.

The other two lockstep flakes under load were `Sg_FrameSync`'s double tick
("Pinned state"), in replays without `pin`. event-agency's ctrl work 0
range (`0x01325ba0`) went from the reward state straight to the control in
one Rust run (40 events, against 41), skipping the one-update state the
originals show after "Obtained Venus Sigil!": the double tick, at about
update 1,000 since start-up, fell on that update in a run whose lockstep
had started at 308 (others 263 to 422). The player position's skipped value
(`--sampled 2`) is the same thing. battle-overdrive (8 of 14 ranges once)
runs past updates 1,000 and 2,000 with its monsters' choices following the
frames between events. event-agency, battle-overdrive and field-walk say
`pin` now too.

`tools/replays/event-besaid.txt` and `event-cliff.txt` (2026-10-24) play
scripted events from save slot 3 (`ffx_003`). The harness's five save
entries are `ffx_000` (the autosave: Besaid beach, map `0x46`, scenario
118), `ffx_001` (the salvage ship deck, `cdsp0000`, map `0x47`, scenario
100: the other replays), `ffx_002` (the sea off Besaid, map `0x46`,
scenario 111: the arrival cut scene plays on load), `ffx_003` (Besaid
beach at the save sphere, scenario 118, after Wakka's beach scene) and
`ffx_005` (the Thunder Plains agency, `kami0100`, map `0x107`, scenario
1470); `load direct N` loads `ffx_00N` (`load N` counts the title's list,
where entry 1 is the autosave). The map words are `g_SaveData` `+0`/`+2`
(`0x0112ca90`), the scenario `+0xbec` (`0x0112d67c`).

event-besaid (lockstep, fast mode, about 18 s) walks off the beach (the
exit line of `bsil0000`'s worker 32, `Native_MapChange(20)`) to map `0x14`
(`bsil0200`), walks up into Wakka's trigger (scenario 118 to 119: Wakka
waves, his voiced line "Hey! It's this way!" as a subtitle, then he runs
off), then right to map `0x29` (`bsil0300`), where the script has put
Wakka on the far bank, and up to the river's edge. Shots: the beach, the
subtitle, map `0x29`, Tidus at the river with Wakka across it. Each map's
inputs and shots are pinned to ctrl work 0's count, which each map's event
starts from 0. Traced: the map words, scenario, player position
(`g_SaveData_PlayerPos` `0x00ccb9a8`), field view matrix (`g_YiViewMatrix`
`0x018ded38`), message windows 0 and 1 (`g_AtelMsgWindows` + `0x14`, +
`0x40`: state and flags), the random generators, the party records.

Voiced lines wait for the voice stream, which plays in real time, so what
a script does after one lands on a different frame in every run, original
code included (Wakka's run: 7,700 pixels between two original runs at the
same count). event-besaid takes no shot then, and waits for the subtitle's
window to close (`waitfor` state 0) before the next input, after which the
script's frames are fixed again. (Since 2026-10-27 the voice keeps the
update count in lockstep, "Sound in lockstep" below: the subtitle closes at
count 0x6f in every run.) Two more things vary between original
runs: a chocobo icon at the bottom right of maps `0x14` and `0x29` that
animates by the wall clock (masked, `shot-compare.py` `MASKS`), and the
player position range (`run-all.sh` passes `--ignore 2`). That was thought
to be a trace frame skipped; sampled between two updates (2026-10-24) the
three original runs still gave three different sequences (404-406 values,
parting at the 193rd to 262nd), with other values, not only fewer, so the
position itself differs.

event-cliff (`realtime`, about 72 s, the longest replay) makes the same
walk one step further, into the trigger of `bsil0300`'s worker 18 (a line
at the river, active at scenario 119; entry 6 disables the control and
starts worker 9's scene): the camera pans over the water, cuts to Wakka and
Tidus on the bank ("Tidus: Huh?"), Wakka shoves Tidus off it, jumps after
him, and Tidus comes up in the water. The scene keeps time with its voice
stream like the opening (`boot.txt`): in fast mode two original runs gave
another moment of it at the same event count in every shot (up to 600,000
pixels apart), at the game's own rate a few thousand (cloth, hair, water).
Without lockstep the walk's presses land a frame or two apart, so the shots
are pinned to the scene: the frame message window 0 opens for the first
subtitle (`waitfor 0x01326d84:4 02000000`), then fixed waits (the event
count read back with each shot lands in the replay's output; two original
runs read the same counts within one). The trigger is a fixed line
(-417.0, -34.9, -476.4) to (-483.1, -35.0, -359.5), each end extended by
20; Tidus stops against the river edge 0.24 units short of it, 23 inside
its end, and the ninth step is held 45 frames for slack. Traced from map
`0x29` on (worker 6 is Wakka only there): as event-besaid without the
player position and the view matrix, which follow the presses' frames, plus
Wakka's position and rotation (`*0x01325bbc + 0x4968`, `+0x4998`). The
shots are on `run-all.sh`'s `eye` list (checked by eye, like
battle-overdrive's): three original runs differed by 2,000-77,000 pixels
per shot (water, cloth, hair), more than the Rust run does (2026-10-24,
sampled between two updates: 0-2,100). Wakka's position and rotation
change every frame, and at the game's own rate a frame that falls behind
runs more ticks (`Sg_FrameSync`'s hold), so the trace, taken once a frame,
can miss values in between: a Rust run missed 4 of 197. `run-all.sh`
compares those two ranges by order (`replay-compare.py --sampled 6,7`).

On 2026-10-24 the Rust run of event-cliff did not reach the scene, and with
that fixed Wakka stood about 200 pixels out of place: `Atel_TurnUpdate`
and `Atel_MoveUpdate` made their 8-word `Math_YawPitchTo` call through
`Host::call`, which in the game passes at most 6 words and refuses longer
calls (the oracle hosts accepted any width, so the parity tests passed).
Bisected with `FFX_HOOK_DISABLE` lists (at most about 30 KB of names
per run: the variable goes through the Windows environment; for longer
lists use `FFX_HOOK_ONLY=@<file>`, `docs/hooking.md`). A replay that
stops early like this leaves its later shots missing and its trace's last
line cut: `shot-compare.py` reports a missing shot as a failure and goes on
with the other replays' shots, and `replay-compare.py` drops a cut line.

`tools/replays/event-agency.txt` (2026-10-24, lockstep, fast mode, about
20 s) plays the Thunder Plains travel agency from save slot 5 (`ffx_005`,
`kami0100`, map `0x107`): a book with a Read/Don't read choice and five
pages, out of the front door (worker 23's line, `Native_MapChange(256,
2)`) to the plains (map `0x100`), the chest by the door (the
lightning-dodge prize: "Amazing! You've dodged 200 lightning bolts in a
row!", then "Obtained Venus Sigil!", `Native_015b_GiveEventReward`, a key
item), back in (entrance 1), the counter (two messages and the four-way
choice Rest / Buy weapons / Buy items / Leave) and Rest (fade out, the inn
music, every member's HP and MP restored, fade in). Each map's inputs and
shots are pinned to ctrl work 0's count, as in event-besaid. Rest waits
for its music file and its sound (real time), and after it the plains'
rain and lightning and some agency animations were no longer at the same
phase (after a rest, shots of the plains differed by 47,000-67,000 pixels
between original runs), so Rest comes last and no shot follows it; the
script waits for the control to come back (ctrl work 0 `+0` bit 1,
`0x01325ba0`, which `AtelUcOn` sets). Traced: the map and previous map
(`0x0112ca90`, 16 bytes as in event-besaid), scenario, player position,
view matrix, message windows 0 and 1 (`+0x14`, 12 bytes each), the random
generators, the party records, the key items (`g_SaveImportant`
`0x01130f1c`) and ctrl work 0's first word (`0x01325ba0`: bit 1 of `+0`
the control, bit 2 of `+3` while an event reward is given). Until
2026-10-24 the map words were cut to 4 bytes, the windows to 8, ctrl work
0 to its byte `+3`, and the position was left out of the comparison: each
had shown a one-frame value in an original run, which the render-thread
trace had caught (below). Six original runs since agree on all of them
but the position, which skipped a value in one (a frame where it moved two
steps): `run-all.sh` compares the position by order (`--sampled 2`).
Seven shots: the agency, the book's choice, its first page, the plains by
the door, the chest's first message, "Obtained Venus Sigil!", the
counter's choice. The plains' shots (4-6) and the counter's (7) show the
chocobo icon at the bottom right (x 1227-1262, y 661-705), which animates
by the wall clock as on event-besaid's maps (about 800-1,000 pixels
between original runs), so `tools/shot-compare.py` masks it there as it
does for event-besaid. The plains' rain differs between original runs too
(about 1,000 pixels more, in some pairs of five runs, 2026-10-24), so
`run-all.sh` compares shots 4-6 coarsely, as field-walk's
(`--coarse`). Rin's eyes at the counter (x 663-673, y 345-347) take one of
two states in shot 1, menu-save-5 and menu-grid-9 (in one original run of
three before the middle-calc jobs were seeded, and in some Rust runs
after): 4-5 pixels, under `shot-compare.py`'s streak limit.

Until 2026-10-24 (harness-main-thread) the trace sampled in `Present`, on
Phyre's render thread (`Phyre_PRendering_PRenderThread_threadEntry`
`0x00616010`; the call log's callers `00593782,006159bb,0061608e`), while
the main thread ran the next frame's update (`Script_Run`, the natives)
beside it: lockstep held only the render thread, and the main thread went
on until it waited for the render thread. In the call log `Native_MsgOpen`
started before one `present` line and returned after it. A sample saw the
main thread's update up to wherever it had got to (agency-race). Two pairs
of writes were caught this way in message windows 0 and 1's
`+0x1c..+0x1f` (`+0x1d` the mode flags, `+0x1e`/`+0x1f` the choice
cursor), each made by one call on the main thread with no frame in between:
- the book's choice (window 1): `Msg_ShowSetup` (`0x008607a0`) calls
  `Native_MsgOpen`, which stores `Msg_ClampChoices`' flags (`02`) into
  `+0x1d` first and then sets up the text box (`TOInitMessageSlot_008ada30`,
  `TOSetWindowRGBA`, ... `TOOpenWindowAndMessage`), then
  `Native_MsgSelect`, which ORs in `0x20`. Split traces showed `02`, then
  `22` a frame later;
- Read confirmed (window 0, the book's message reopened): in one script run
  `Msg_CloseWindow` (`0x008640f0`) writes `+0x1e` = `ffff`, `Native_MsgOpen`
  writes `+0x1d` (`00`) and sets up the box, and the wait's start
  (`Native_MsgWaitEx` `0x0085abd0`, `wait_start`) ORs in `0x10`. Split
  traces showed `ffff` with `+0x1d` `00`, then `10` a frame later.
The longer the main thread spent between the two writes (the text box
setup in between), the likelier a sample landed there. Per-byte traces
(`~/ffx-work/agency-race/bytes.txt`, one-byte ranges decoded by
`decode.py`; `probe.sh`): the original 0 of 7 (and 0 of 25 before, 0 of 6
with coverage mode's first-call traps), plain Rust 1 of 6 (3 of 26
before), hook-hit mode 3 of 3 (its first-call traps fall in the text box
setup). The original split both pairs in 3 of 3 runs, exactly as Rust did,
with a debug build that wraps the original `Native_MsgOpen` with a
trampoline and sleeps 30 ms after it returns (`debug-probe.patch` there,
`FFX_DEBUG_MSGOPEN=30`; 0 of 2 with the same wrapper and no sleep). No game
state differed: the main thread reads its own writes in order, and the
game's code never looks at these bytes between the two writes. So no port
was wrong, and the old bisection could not find one: what it moved was the
main thread's time inside that window (any 757 hooks' worth of trap and
call cost), not one function or a pair of them. The trace now samples on
the main thread between two updates ("Frames and threads"), so the windows
are traced for 12 bytes again; three original runs, the Rust runs and a
hook-hit run agree on them.

`tools/replays/event-arrival.txt` (2026-10-24, `realtime`, about 90 s, the
longest replay) plays the cut scene save slot 2 (`ffx_002`, the sea off
Besaid, `bsil0000` entrance `0x41`, scenario 111) runs on load, into the
control: Tidus swims up and surfaces ("Tidus: Rikku!"), "Tidus:
Blitzball!!", the Aurochs on the beach ("Hey! You okay?"), the kick, the
ball over the beach, then Tidus treading water with the control back.
Voiced, so `realtime` as event-cliff, with the shots pinned to the first
subtitle (window 0 state 2) and fixed waits after it (two original runs
read the event count within 10 of each other at each shot), and the last
one to the control (ctrl work 0 `+0` bit 1). The first subtitle comes
about 640 counts (21 s) after the load, the control about 1,280 frames
after it. Traced from event count 256 on (in the event's first 40 frames
one original run of two showed a one-frame value in the map words and in
Tidus's position): the map words, scenario, message windows, the global
generator, the party records, Tidus's x, z and rotation (the player's
worker 0, `*0x01325bbc + 0x558`, `+0x560`, `+0x588`; not y, which bobs every
frame once the control is back) and the player chr's motion id
(`*0x01300788 + 0x72c`: `Sg_SetPlayer`'s pointer, 0 and so `-` until the
control, then `Ch_MotionGetId`'s field). On the `eye` list: two original
runs differ by 127,000-846,000 pixels per shot (water, the moving camera).

The control check answers a report (2026-10-24) that Tidus sometimes stays
in the upside-down pose of the swim when this scene ends. On the
`load direct 2` path no FMV plays (the movie number `0x00c40e28` stays -1;
the `Native_b000_MovieStart` of `bsil0000`'s worker 24 entry 5, which
worker 0 entry 17 requests, was not reached; after the load the screen is
black, then fades into the in-engine swim). In 22 runs to the control
(6 fast lockstep and 3 realtime each on the original code and the Rust
replacements, and 4 with the coverage session's presses during the
scene) Tidus came back upright every time: motion `0x000110b8`, worker 0 at
(-184.8, 3.5, -46.7), yaw -1.82, ctrl byte `0x8b`, and a press of Up moved
him (to about (-177, -75)). Not reproduced on these paths; the replay
guards it from now on (a wrong motion at the control changes the last
range's value).

`tools/replays/menu-browse.txt` opens the main menu and takes screenshots
at fixed frames. Some of the screen animates by the wall clock (the
character panels' shimmer), so two runs of the original already differ in
about 27,000 pixels; `tools/shot-compare.py ORIG ORIG2 RUST` (three
directories of the screenshots: the original twice, then the Rust run)
counts only the pixels the original draws the same both times, a few
pixels around each animated one left out.

`tools/replays/run-all.sh --record` records the original runs (twice),
`tools/replays/run-all.sh` replays everything with the Rust
replacements and compares. A recorded original run can itself be off (one
field-walk recording had other party records from the first frame on,
which no later run reproduced): when a comparison fails, record the
original again before suspecting a replacement. On 2026-10-16 the three
replays of the time gave the original's events and screenshots with every
replacement in (1593 functions; M3's 13 replays: `docs/rewrite-plan.md`);
the menu screenshots keep a few dozen pixels on the
animated cursor that the two original runs happen to agree on, so
`tools/shot-compare.py` leaves out 12 pixels around every animated one
(the cursor icon is about 25 pixels wide); with that, 0 pixels differ.

`tools/replays/menu-shop.txt`, `menu-grid.txt` and `menu-save.txt`
(2026-10-24) play the menus menu-browse leaves out, all from save slot 5
(`ffx_005`, the Thunder Plains agency `kami0100`, with all 11 main menu
entries), in lockstep and fast mode, the first input at ctrl work 0's
count 101 as in field-walk. Their shots passed `shot-compare.py` (0 pixels)
on the first Rust run; none of them shows the main menu, whose play-time
clock blinks (menu-browse masks it), or the PC save and load lists, whose
dates are the files' times.

- menu-shop (about 20 s): Tidus walks to the counter and talks to Rin
  twice. Buy weapons (the weapon shop, `MenuWShop_*`, menu slot `0xc`:
  bit `0x1000` of `g_TkMenuMainActiveMask` `0x018408ec`): a Baroque Sword
  bought ("Are you sure?" and "Sell ...?" start on No, so Up first;
  "Equip?" answered No), a Stunning Steel sold; Buy items (slot `0xd`, bit
  `0x2000`): a Mega Potion bought and sold. Gil 16563, 15738, 16500,
  16450, 16462. Each shop's inputs start a fixed number of frames after its
  slot turns active (`waitfor` on the mask), each dialogue's after message
  window 0 opens. Traced: gil (`g_SaveGil`), the item inventory
  (`g_SaveItemIds`, `g_SaveItemCounts`), the equipment inventory
  (`0x01130f2c`), the party records, the mask, message window 0. In one of
  about ten runs (an original one, beside other agents' games) Rin's
  dialogue never opened and the replay stopped at its first `waitfor`;
  the walk's positions were the same in every run read back.
- menu-grid (about 20 s): Sphere Grid, Tidus: Use, Power Sphere, the
  Strength node under the cursor (Power Spheres 99 to 98); Use again, Right
  to the Defense node (97); Move one node (S.Lv 30 to 29); Cross, "Return
  to Main Menu?" Yes. After a node's activation its message must run out
  (60 frames) before the next press, or the press goes elsewhere. Then
  Aeons (Valefor's status and abilities) and Formation (Tidus and Rikku
  swap). Traced: the party records, the inventory (the spheres),
  `g_SaveAbilityMap` (`0x0112ec7c`, `0x1320` bytes: the grid's save
  block), the party order (`g_SaveInParty`), the mask.
- menu-save (about 30 s): Equip (Tidus: Sonic Steel to Brotherhood, so the
  save differs from `ffx_005`), the save sphere beside Tidus, Save: the PC
  save list (Flash, keys: Enter, Backspace), New Save Data, Yes. It is
  written as `ffx_004` in the slot's sandboxed Documents folder
  (`Options::home`, `~/ffx-work/harness/<slot>/home`, copied afresh at each
  launch; the user's saves are never written). The PC menu's Quit ends the
  process and soft reset does nothing in this build, so the replay goes
  back to the title as a game over does: `call 0x0086da10`
  (`AtelJumpGameOver`: map `0x17`, which goes on to `memochek` and the
  opening, map `0x15d`; Start skips to the title proper). Then Load, list
  entry 1 (the newest manual save, the one just written; entry 0 is the
  autosave), Yes: the save's map opens again with Brotherhood equipped.
  Every key waits for the save/load machine's state (`0x00ce72e8`: save 1
  list, 2 its input, 3 Yes/No, 5 writing; load `0xb`, `0xc`, `0xd`;
  `docs/formats/save.md`) and 30 to 60 frames more, the title for the map
  words and then its event count (101, the menu shown, as boot's shot 4;
  since 2026-10-26: a fixed 120 frames after the map word left the title
  black in one Rust run beside two other games, and its Load key was lost,
  `waitfor 0x00ce72e8:4 0c000000` timing out at frame 2418). Traced: `g_SaveData` and the save file buffer without the play
  time (`g_SaveData +0xbc`, file `+0x10`, `+0xfc`) and the CRCs (file
  `+0x1a`, `+0x64f4`): the play time counts from `graphicGetTime` and
  ticks at another point of the script in every run, original code
  included; the machine's state, cursor and file counts, the slot list's
  present flags and its entry 1's slot, message window 0. Until
  2026-10-24 `run-all.sh` left three ranges out (`--ignore 2,11,12`), each
  of which had taken an in-between or other value for a frame in an
  original run: the save data word at `+0x28` (at the load frame `+0x29`
  held another value for one frame: 1 of 9 original runs, most Rust runs),
  the present flags, and entry 1 before the save; in hook-hit mode
  (`--hits`) three more (`0,4,7`: the loaded block's map words, the rest
  of the block and the packed save's header, a frame apart with the slower
  first calls). A bisect of the Rust runs' `+0x28` difference with
  `FFX_HOOK_DISABLE` found no single port, and the halves that fixed it
  held a harness hook (`Phyre_PTimerWin32_GetTime`, the virtual clock;
  `Input_KeyHeld`). They were the render-thread trace catching the main
  thread's copies half-done ("Frames and threads"): sampled between two
  updates, three original runs, three Rust runs and a hook-hit run agree on
  every range, and nothing is left out. The waits on the map words still
  check the maps. Range 12 (entry 1's slot, `0x00ce7324`) then differed
  in some runs (replay-flakes3): the list sorts the saves by their
  modification time to the second, and the sandbox's copies all got the
  copy's time, so which save sorted first depended on whether the copies
  fell within one second. Since 2026-10-27 the sandbox keeps the source
  files' times (`docs/formats/save.md`); menu-save was recorded again.

`tools/replays/pause-menu.txt` (2026-12-10, main list) opens and closes
the in-game pause (`pausemenu.swf`, "PAUSE" over the frozen field) four
times from save slot 1 (`ffx_001`, the deck, as menu-browse), in
lockstep: Start (`press start 4 20`; `Atel_CheckPause` `0x00873620` sets
the request when only Start is newly pressed and the field has been free
for 12 frames, `Pause_Enter` shows the screen) opens it, Start again
closes it once the fade has reached 0x40, 16 frames after `Pause_Enter`.
Each step waits for `g_PauseOn` (`0x01340828`: `waitfor` 1, then 0) and a
fixed number of frames. Shots 1-4 are taken 30, 10 (mid fade-in), 60 and
30 frames after `g_PauseOn` turns 1, shot 5 60 frames after the last
close (the field running again). Traced: the pad word and `g_PauseOn`.
Two original runs, 2026-12-10: the waits give the same frame spacing
(the load puts the start 29 updates apart, as in other replays), the shots
differ by 0, 0, 1 (one channel step), 0 and 0 pixels. The Rust host (main
at c2927cdce, `--features swf`) matches shot 5 exactly and shots 1-4 in
2,824, 2,868, 2,857 and 2,836 pixels (an older stage exe gave the same):
the "PAUSE" text (x 579..720, y 320..400, up to 51 per channel, same
position and shape) and the column x 1279 (309 rows, 1 to 3 levels).
Cause, both: the pause movie's rasterizer, not the host's present path.
The dim over the scene scales the green channel of the column sums by
0.664 at x 1276..1278 in both runs, and by 0.670 at x 1279 in the original
against 0.664 in Rust: the original covers the last column about 98%,
Ruffle fully. The glyph edges differ the same way (coverage 42 against 28,
179 against 200 on one row): Ruffle's anti-aliasing against Iggy's, which
the native UI replaces. Nothing in `exec.rs` or the present path moves.

### Coverage replays

The extra list (2026-10-26, m4-coverage2; `tools/replays/run-all.sh
--extra`, recordings in `~/ffx-work/replay-shots-extra`) reaches platform
code the main list does not (`~/ffx-work/m4/port/plan.md`, "M4 is done
when", item 2). All are pinned (`pin` after `lockstep on`) except the
real-time movie.

- `settings-hdao`, `-msaa`, `-fxaa`, `-smaa`, `-texhigh` (about 15 s
  each): field-walk's deck (save 1, `cdsp0000`) with one settings file
  each ("Sandbox settings"), shots at event count 101 and after a short
  walk of a fixed 230 frames. `settings-shadow` the same with `Shadow=3`,
  then Besaid beach (save 3, shadow solution 4) and the agency (save 5,
  solution 0) through `loadsave`, so the three shadow solutions the saves
  reach all draw their shadow maps.
- `movie-fmv` (lockstep since replay-flakes7, about 20 s; `realtime`
  and about 40 s before, as described here: "Movies in lockstep"
  below): movie 2 (`IWK_us.webm`, Wakka's
  kick). No save reaches an FMV by itself; the script requests
  `bsil0000`'s worker 24 entry 5, which waits for effect flag 5 and calls
  `Native_b000_MovieStart(2, 0x500)`, with a `call` of
  `AtelRegistSignalWithoutSameLevel` (`0x0086eba0`: from `0xffff`, worker
  24, kind 0, level 1, entry 5) on Besaid beach (save 3), then does what
  `Native_b009_MovieCameraWait`'s start does (`g_WaitFramesByTime`
  `0x0112a008` = 1, `graphicPlayVideo(0)` `0x006427c0`) and, after the
  shots, what `Native_b004`/`b001` do (`graphicDestroyFmv` `0x0063df30`,
  `g_WaitFramesByTime` 0, the movie number `0x00c40e28` -1). Until
  replay-flakes7 the player was thought to need real time: in fast mode,
  lockstep or not, the movie never started (`g_FMVPlayerManager`
  `+0x6d8`, the frame, stayed 0 and the screen black; the cause: it was
  started before its prebuffer was full), and calling `graphicInitFMVPlayer` with `call` while lockstep
  held the main thread hung the game. At the game's rate the frame
  advances about one per update; the shots are pinned to it (`shotwhen`
  on `*0x00cded3c+0x6d8`, windows 4 frames wide: 64, 192, 320): the
  three were the same to the pixel in three original and two Rust runs
  (updates 392, 520, 648 in each); the field after it differs between
  original runs (real time). event-arrival already runs the same movie
  code (coverage mode: libvpx, mkvparser, libVorbis, `PVideoPlaybackWin32`
  reached in event-arrival and the session on save 2, not on the other
  saves), although nothing of it shows there; movie-fmv reached no
  function those had not.
- `iggy-menus` (about 40 s): the PC menu (Esc) and every page it opens
  without changing anything (System setting: Audio, Video scrolled to its
  last row, Key bindings, Keyboard; Special features; Change parameters),
  then the title as after a game over (as menu-save) and the load list,
  left with Backspace (save/load state `0xc`, then `0xa`). The PC menu
  reads DirectInput keys; Backspace goes back one page and puts the cursor
  on its first entry; Esc closes the menu from any page; Enter on the
  Video page's first row opens the resolution list, so the script never
  presses it there. The Flash pages animate their transitions: each shot
  comes 240 frames after the key that opened the page. Those fades follow
  the wall clock: the pages with sliders (3-5) and the title (11, 12)
  differ between any two original runs, and a third original run differed
  from both recordings on page 6 (the background's fade, 21,746 pixels),
  so iggy-menus is on the extra list's `eye` list (traces compared). No
  shot of the load list (its dates are the files' times).
  Re-recorded on 2026-10-27 with the load in lockstep (replay-flakes3; the
  old recordings in `~/ffx-work/replay-shots-extra.pre-flakes3`): the two
  recordings agree to 0 pixels on pages 1-3, 6 and 9, within a 24-pixel
  column at x 1163..1195 on 4, 5, 7 and 8, and differ everywhere on the
  title (11, 12). Page 6 (Key bindings) is bimodal with the Rust
  replacements: in five original runs (the two recordings and three more)
  it matched the reference within 18 pixels, in five Rust runs three times
  within a pixel and twice 98,378 pixels off (x 62..1174, y 144..682: the
  page slid about 11 pixels less; Rust runs on main before the re-recording
  showed the same). Exactly one count, so a discrete step (a Flash tick
  more or less during the slide), not wall-clock drift. The traces
  matched. Cause (replay-flakes4): Iggy timed its Flash frames by the wall
  clock ("Flash on the virtual clock" below), and the Rust update's longer
  real time let one fewer slide frame run before the shot in some runs.
  With Iggy on the virtual clock three original and three Rust runs gave
  pages 1-9 the same within 36 pixels (most within 1: a pixel at 169,512
  and a 17-pixel group in one original run), page 7 within 179, page 10
  within 137; page 6 within 17 in all six. The title (11, 12) still
  differs everywhere between any two runs. Recorded again with it (the
  old recordings in `~/ffx-work/replay-shots-extra.pre-flakes4`).
- `battle-ifrit` (about 20 s): the Thunder Plains (`battle 34 0 0`,
  `kami00_00`, battle map `0x412`) from save 5, set up as battle-overdrive
  (party, the monsters' HP 99999); Tidus attacks, Yuna summons Ifrit
  (magic ID `0x254`, actor 9). Ifrit's effect state (`+0xdfb`) goes from 1
  to 5 within a frame (never 4 at a boundary, unlike Valefor's), so the
  shots count from 5. Its shots were the same in every run but for a few
  cursor-glow pixels.

Six later story points from the developer saves (2026-11-01,
devsave-replays; "Developer saves" below, `load devsave N SCRIPT
lockstep`), chosen from the coverage sweep for the functions only they
reach. Each loads in lockstep and pins, and five of them share one shape:
the first shot at ctrl work 0's count 101 (as field-walk), a fixed walk
(up 40, left 20, down 40, right 30 frames), the main menu (Triangle) and
its close (Cross twice), then the area's battle field (`battle F 0 0`,
group and formation 0, as the sweep chose it) with a few attacks: each
Attack (Circle, Circle on the first target) waits for that party member's
command window (`g_BtlWindowOpen` `0x023cc08c`, the character's bit:
Tidus 1, Yuna 2, Auron 4, Kimahri 8, Wakka 0x10, Lulu 0x20, Rikku 0x40),
so the presses follow the battle's own turns, not frame counts. Their
trace ranges are the same: the map words (`0x0112ca90`, 16 bytes),
scenario, player position (`0x00ccb9a8`), the main menu's active mask
(`0x018408ec`), the global generator and the 68 at `0x01135ee0`, the party
records, the battle phase, the window bits, and the HP of actors 0-6 (the
party) and 20-23 (the monsters; `*0x011334d4 + n * 0xf90 + 0x5d0`), one
trace from the first shot on. Shots: 1 the field at count 101, 2 after the
walk, 3 the main menu (its play-time clock masked in `shot-compare.py`, as
menu-browse's), 4 the first command window, 5 and 6 later ones, each 30
updates after its window opened. About 15-25 s each on the original code.

- `devsave-12-liki` (save 12): the S.S. Liki's corridor (`slik0400`, map
  148, scenario 228; party Yuna, Lulu, Tidus, Kimahri, Wakka), then the
  deck (field 9, `slik02_00`: the Sinspawn Echuilles boss); Tidus, Yuna
  and Lulu attack. The sweep's 103 functions no other save reached.
- `devsave-22-luca` (save 22): Luca's arrival (`lchb0201`, map 267,
  scenario 402; party Yuna, Tidus, Lulu). The save starts the voiced cut
  scene of the boat coming in, and the control does not come back for
  minutes: the sweep was still in the scene after 45 presses, and a run
  pressing Circle every 64 updates was still in it at the 66th press
  (Tidus's "Stop right there, Goers!"), where the game stopped answering
  the harness. So this replay has no walk and no menu: it lets the scene
  run without presses for 1,650 updates after event count 64 (the voiced
  lines go on by themselves; "Sound in lockstep"), then starts the docks'
  battle field (12, `lchb02_00`) from inside the scene as the sweep did;
  Tidus and Yuna attack. Its trace has ctrl work 0's first word instead
  of the position and the menu mask, and no message windows: the
  subtitles keep time with the voice, and in a run with the Rust
  replacements (`FFX.exe`, slower updates) they came 59 updates later
  against the event count than in three original runs, so the battle
  request, a fixed number of updates in, cut the scene before its third
  subtitle instead of after it (window 0: 40 events against 44). No
  shot of the scene: two
  original runs read the same event count and showed the same subtitle at
  each of four fixed updates, but the camera stood elsewhere on its pan
  (39,000 to 635,000 pixels apart), so the scene's camera seems to follow
  real time rather than the update count (not looked into). Its two shots
  (Tidus's and Lulu's command windows) are on the extra list's `eye` list:
  in one of three original runs Tidus's idle pose in shot 2 differed from
  the two recordings (1,090 pixels around his sword, x 564..759, y
  331..526; the recordings agree within 12, shot 1 to the pixel). 52
  functions of its own.
- `devsave-51-thunder` (save 51): the Thunder Plains, south (`kami0000`,
  map 140, scenario 1300; party Lulu, Kimahri, Auron) by the save sphere,
  rain and lightning; field 34 (`kami00_00`, battle-ifrit's formation with
  another party): Kimahri, Auron and Lulu attack. 30 of its own.
- `devsave-73-bevelle` (save 73): Bevelle, Via Purifico (`bvyt0900`, map
  198, scenario 2220; Yuna alone); field 54 (`bvyt09_00`, three monsters):
  Yuna attacks twice. A longer run ends in a game over at the monsters'
  third round, so the replay stops before it. 49 of its own.
- `devsave-92-gagazet` (save 92): Mt. Gagazet, the Prominence
  (`mtgz0200`, map 285, scenario 2560; party Wakka, Yuna, Tidus); field 65
  (`mtgz02_00`, the Seymour Flux boss): Yuna, Tidus, Yuna attack.
- `devsave-109-sin` (save 109): inside Sin, the Sea of Sorrow
  (`sins0200`, map 203, scenario 3205; party Tidus, Wakka, Rikku); field
  77 (`sins02_00`, three flying monsters): Rikku, Tidus, Wakka attack.

Measured on PC2 (2026-11-01): three original runs of each, one at a
time, gave the same trace events in all six; the shots of the five field
replays were the same to the pixel in all three (the main menu's clock
included), devsave-22-luca's as above. The recordings are the first two
runs. `FFX.exe` with the Rust replacements (two runs of devsave-22-luca,
one of the others) gave the recordings' trace events and, in the five
field replays, their shots to the pixel. ffx-rust.exe (64-bit, main 1b399d26) fails all six at their first
line: `load devsave` sends the harness's `devsave` command, which
`ffx-host`'s server answers `err devsave: not served by ffx-rust yet`
(`crates/ffx-host/src/harness.rs`); the host has neither the command nor
the archive reader that stands in for `debugLoadForViewer` (the hook's
`devsave.rs`). That is a host gap, not a replay fault: the replays stay
on the extra list and pass once the host serves both.

ffx-rust.exe serves both since 2026-11-01 (host-devsave,
`crates/ffx-host/src/devsave.rs`). One run of each on PC2 (that branch
before the Iggy compositing merge, `FFX_HARNESS_EXE=rust`, one game at a
time), against PC2's recordings: every save loads and every replay runs to
its end (12-21 min each), with the recordings' trace events in all six
once the monsters' HP ranges leave out their first event (below), and the
five field replays' shots to the pixel but one: devsave-109-sin-2 lacks the
autosave chocobo at the bottom right (851 pixels, x 1227..1261, y
661..706; the two original runs agree there), which that build did not
composite (Iggy's players came with the host-iggy merge). devsave-22-luca's
shot 1 is the same to the pixel and shot 2 differs by 1,090 pixels around
Tidus's sword (x 564..759, y 331..526): his idle pose, the same
difference as in the third original run (by eye).

The monsters' HP ranges (`*0x011334d4+0x13d10` and the three after) are
read through a pointer that is still 0 on the field, so their first event
reads the 32-bit process's low memory at 0x13d10..0x16bc4: `FFX.exe`'s
process maps it (Windows' own blocks at 0x10000), and the original reads
one fixed value there; `ffx-rust.exe`'s arena maps nothing there and the
trace says `-`. Every event after that is the same. `run-all.sh` passes
those four ranges as `replay-compare.py --null-first`, which leaves the
first event out when one side read `-` there and compares the rest.

Measured on 2026-10-26: two recordings and a third original run gave the
same traces; the settings shots were the same to a few pixels (the
chocobo icon on Besaid beach and in the agency, which animates by the
wall clock, is masked in `settings-shadow-3`/`-4`). Two Rust runs with
every replacement passed every trace and shot. They stay on the extra list
because their recordings would show up as missing shots in every other
branch's main-list comparison until they are merged.

Coverage (`COVERAGE_ALL=1`, original code, the main list, the extra list
and the five sessions; per-run hits in `~/ffx-work/m4/coverage2/hits`):
10,596 functions. Beyond the main list and the sessions the extra list
reached 39: 20 game-logic functions in battle-ifrit (all ported), and 19
render glue and `PhyreEngine` functions of the settings replays (shadow
maps 11, FXAA 3, SMAA 3, MSAA 1) and iggy-menus (1). HDAO, `TQ_HIGH` and
the movie reached nothing new: their code also runs with the settings off
(HDAO's pass returns early) or in event-arrival (the movie). The open
ones are in `~/ffx-work/m4/port/coverage2.list` (`tools/coverage-new.py`).

`fpucw` answers the game thread's x87 control word: `0x027f` (53-bit
precision, round to nearest, all exceptions masked).

### Audio capture

`FFX_AUDIO_WAV=<file>` (a WSL path, best on `/mnt/c`; `tools/run-game.sh`
passes it with `/p`) writes FMOD's mix to a WAV file, original code and Rust
alike (`crates/ffx-hook/src/audio_wav.rs`). FMOD Ex is 4.44.32. The hook
wraps `FFX.exe`'s import of `EventSystem::init`, which
`FfxFmod_initEventSystem` (`0x00706820`, original or h4's port) calls, and
before the real `init` it sets on the `System`:
`FMOD_OUTPUTTYPE_WAVWRITER_NRT` (5: no audio device, so nothing reaches
the speakers), the software format with `PCMFLOAT` (the WAV holds the
mixer's 32-bit floats), DSP blocks of `rate / 30` (1600 at 48 kHz: one block
per FMOD tick), `FMOD_INIT_STREAM_FROM_UPDATE` (no stream thread), and the
file name as `extradriverdata`. Measured: 48 kHz stereo float, 1600 x 4
buffers, one block per `EventSystem::update`; at `FFX_TEST_VOLUME` 5 the
battle-attack capture peaks at 0.039 (not silent).

Lockstep for FMOD: with the virtual clock, once the main thread has reached
its first frame boundary, `FmodManager_tick` (`0x006fa700`, a trampoline)
runs only in the turn the main thread gives it at each boundary, just
before the update, and the main thread waits for it. Between turns the
FMOD thread only serves a `registCommandSync` the main thread waits on (it
runs that one handler, as the queue run does first). `audiomark <name>`
writes `mark <name> frame <n> sample <dsp clock> updates <n>` to
`<file>.marks`; event-besaid, battle-attack, menu-browse and battle-ifrit
have `audiomark start` and `audiomark end`. `tools/wav-compare.py A.wav
B.wav` compares the two between the marks, sample for sample (or
`--tolerance`), and prints the first differing sample, its time and FMOD
tick. `quit` (TerminateProcess) loses FMOD's last file buffer (about 450
frames); the tool leaves out what was never written and says so.
The gate (M4 "done when" item 4):

```bash
tools/replays/run-all.sh --audio                  # Rust against the references
tools/replays/run-all.sh --audio battle-attack    # one replay
tools/replays/run-all.sh --audio --record [replay...]   # (re-)record the references
FFX_HARNESS_EXE=rust FFX_REPLAY_SERIAL=1 tools/replays/run-all.sh --audio   # ffx-rust.exe ("Two processes")
```

The audio list is event-besaid (music, Wakka's voice, footsteps),
battle-attack (sound effects, the victory fanfare), menu-browse (menu
sounds), battle-ifrit (a summon), movie-fmv (a movie's user stream,
since 2026-10-28) and battle-shout (since 2026-11-12: a shout on the Shout
channel and a 32 kHz battle voice, each started with `call` in
battle-attack's first command window; `tools/replays/battle-shout.txt`). `FFX_RUST_AUDIO=1` runs the Rust sound engine in place
of FMOD (`docs/formats/audio-platform.md`). The references are two original-code
captures per replay in `~/ffx-work/replay-audio` (`FFX_REPLAY_AUDIO`;
never in git, about 15 MB a capture). `--record` plays the original code
twice and stores the pair only when the two agree sample for sample;
otherwise it keeps the old references and fails. Re-record a replay after
changing its script, its save, or anything the harness does before its
`audiomark start`; the Rust run is compared with both references, and any
difference in a sample fails. A failure prints the first differing sample
(its time after the start mark and its FMOD tick: one tick is one update
of the window) and how many frames differ. To find the port behind one,
capture with `FFX_HOOK_ONLY=@<list>` (the `ported!` names of some
`crates/ffx-hook/src/ported/*.rs`, as `~/ffx-work/m4/main-capture.sh`
builds them) and split the list until one function is left; two lists
that differ apart mean two culprits (or one calling the other's Rust).

Determinism (2026-10-26, audio-check). With the turns above, two
original runs agree sample for sample on all four replays, given three
things:

- The fallback tick: the first recording (2 s stall fallback) gave
  captures exactly one block apart on all three replays (event-besaid: lag
  1600 frames, residue 6e-10). A map load holds one update for seconds in
  `CdReadSync` (`0x0076c490`, `MovieCdReadTaskLoop` waiting for the read
  thread, not for FMOD), and the free tick there ran the command queue
  mid-update, one soundLoop earlier than the next turn. It is now 30 s (a
  deadlock guard only, logged with every thread's stack, `free` in the
  marks and in wav-compare's output); no run since has needed it.
- `pin` (above, "Pinned state"): event-besaid had none, and two runs
  differed by about 1e-10 under the beach's sounds for 316 blocks (the
  `f32` game time's last bits) and by up to 0.0086 in the river walk's
  footsteps (a double logic tick: the event frame count e9 against e8 at
  frame 1029, another final player position). It pins now.
- Where `lockstep on` takes hold: set from the command thread, the hold
  fell on the boundary the main thread was in when the command came (if it
  had not reached its hold check yet) or on the next one. In two of 42
  battle-attack captures it was the first, and the mix differed from the
  first sample of the window (the same frames, the same waitfor gaps).
  The main thread now turns a requested lockstep on at the top of
  `animate`, so the hold is the first boundary entered after the command;
  18 of 18 runs matched after that.

Where the original's mixer starts (2026-12-02, audio lane). The original's
FMOD `EventSystem::update` ran in two modes at the start of a `load
direct` capture. In one, the first update came at the boundary of the
load (`audiomark start` says `updates 1`, sample 1,600). In the other,
FMOD updated every frame from the boot on, and the mark says `updates`
equal to its frame (158 to 163 in six menu-browse runs). In that mode
the title's sounds and the load's fade-in are as many blocks into their
mix at the mark as the boot took frames, so two runs differ from the
first sample (menu-browse, 96,064 of 658,743 frames, largest difference
0.0055). Which FFX.exe code path decides is not identified.

`FFX_AUDIO_HOLD=1` (`tools/replays/run-all.sh --audio` sets it) holds the
mixer in both the hook (`audio_wav::event_system_update` returns without
calling FMOD) and the Rust host (`Audio::release`): no mixing and no
count until the harness loads a save (`loadsave` or `devsave`, after the
load took) or marks `audiomark start`. Without the variable, or without
a harness, the mixer runs from the start. Held, both clocks start at
the same place: menu-browse's marks say sample 1,600 on the original and
on the port (the old reference started at 1,600 and the port at 244,800).
Holding only until `audiomark start` does not work: the load needs
FMOD's updates (event-besaid waits 3,001 frames for `memochek.ebp` and
the replay dies, menu-browse's connection resets), so the release stays
at the load.

menu-browse. The held original repeats against itself (two runs,
identical, 658,871 frames). The held port differed from it in 1,457
frames (largest 1.2e-10) in the last block of the title music's fade:
the mixer's start ramp ends at the voice's gain, and a voice whose
volume is below the silence threshold (2e-5) is silenced, but a ramp that
ended on such a volume left the gain at the last ramp step instead of
zero. `Voice` in `crates/ffx-sound/src/mixer.rs` now ends such a ramp
at zero (test `a_ramp_to_a_volume_below_silent_ends_silent`).
The rule is the mixer's own threshold applied to the ramp's end, measured
against the original's FMOD captures, not read from an FFX.exe address
(the mixer is FMOD's, in FMODEx.dll; the capture is the only reference).
The change applies to every voice, so the other audio replays were run
with it: menu-browse, event-besaid and battle-attack match both stored
references with 0 differing frames in the same-build run listed under
"Rust port against the original with the hold" below (menu-browse's 1,457
differing frames are the ones this change removed). The replays need the
references in `~/ffx-work/replay-audio`, which are not on the machine the
rc6.1 merge was checked on, so that run was not repeated there; the
mixer's own tests were (`cargo test -p ffx-sound`).

battle-attack. The first held originals did not repeat against
themselves (96,064 frames, largest 0.0055). That was the start: of two
back-to-back runs the first had its first update after the mark
(`updates 0`, sample 0) and the second before it (`updates 1`, sample
1,600), and compared with a window aligned at the marks they are a block
apart. A run with the update before the mark (mark at frame 161, 154 in
the port) matches the port sample for sample over its whole length
(1,583,543 frames, 0 differing). Runs whose `loadsave` came late (mark at
frame 189 or 199) also differ from those in the first 31 blocks after the
mark, largest 0.017, and are identical after that: the game's state at
the mark depends on how many frames the boot took, which the replay does
not pin.

The start timing is therefore not pinned by the hook: whether the first
FMOD update falls before or after `audiomark start` is a race between the
release at the load and the `FmodManager` thread, and it was not removed.
What was measured (2026-12-02, after the two start timings above): four
further held originals of battle-attack (two `--record` pairs) all had
the update before the mark (`updates 1`, sample 1,600, mark at frame 160
to 162), so the stored pair agrees with itself and the port matches it.
Four runs do not bound the race, and a re-record that lands the other way
would store a pair the port cannot match. `run-all.sh --audio --record`
prints the pair's start mark and warns when it differs from the stored
reference's, so a flipped pair is seen at record time; when the two runs
of a pair disagree it stores nothing. The `--audio` gate for battle-attack
compares against that one start timing only.

Rust port against the original with the hold (`run-all.sh --audio`,
2026-12-02, same build), frames compared and differing frames: menu-browse
658,871 and 0 (both references), event-besaid 1,216,000 and 0, movie-fmv
510,400 and 0, battle-shout 671,863 and 0, battle-attack 1,583,543 and 0.
The earlier event-besaid, movie-fmv and battle-shout references were the
every-frame recordings from before the hold (event-besaid's mark said
`updates` equal to its frame, 223), and the held port matched the first two
of them too, with the clocks apart at the mark (event-besaid 356,800 on
the original, 104,000 on the port); why the windows agree although the
phase differs was not traced (probably the window's sounds all start after
the mark). battle-shout's port run had no capture then. Those references
were replaced. The held originals of event-besaid
(mark at sample 102,400, 64 updates), movie-fmv (275,200) and
battle-shout (188,800) were recorded with the hold released at the load
and each pair repeats sample for sample (1,216,000, 510,400 and 671,863
frames); the port matches both stored references of each. The
event-besaid port's mark is at sample 104,000 against the original's
102,400, one block of 1,600 apart in where the window starts, and the
windows are identical.

battle-ifrit needs save slot 5, which this checkout does not have: it was
not run, its reference is the old one, and its `--audio` run is
unverified under the hold (its Thunder Plains music keeps the phase real
time gave it, below).

Cases the hold does not cover: a replay with neither a `loadsave` /
`devsave` that took nor an `audiomark start` never releases the hold, so
its WAV stays empty (a failed load does not release; its retry does).
The release from `audiomark start` runs with the main thread held at the
boundary, as the mark itself does, so in lockstep it is at a boundary; the
hold is tested only for its state (`audio_wav.rs`, `the_hold_needs_the_variable_a_harness_and_a_file`,
`release_ends_the_hold_and_can_repeat`), the rest by the replays above.

The mixer's ramp rule (a ramp ending below the silence threshold ends
at zero) rests on one measured ramp, the title music's last block in
menu-browse (target 2.2e-9). The unit test only checks the rule, with no
vector from the original. The five replays match with the rule on, but
none was shown to contain another ramp that ends between about 1e-9 and
2e-5, where the original's behavior is not measured.


Under Fahrenheit (ffx-remix's test installs, `fhstage0.exe`, 2026-11-07),
after `lockstep on` FMOD stopped ticking: the marks' sample and update
counts stayed put from the first mark on, although every marks file said
`turns true`. The cause was not traced. There, captures run on the
virtual clock without lockstep: FMOD then mixes one block per frame, but
two runs are not guaranteed to agree sample for sample (the determinism
notes above need the turns).

One thing the harness does not pin: music that began before lockstep keeps
the phase real time gave it. battle-ifrit's Thunder Plains music differed
between original runs until it faded out for the battle (60 blocks), so its
`audiomark start` is after the battle's `waitfor`.

Ports (2026-10-26): with every port on, event-besaid, menu-browse and
battle-ifrit matched the references sample for sample; battle-attack went
near-silent from block 768 of 990 (the AP screen). Bisected with
`FFX_HOOK_ONLY` to `MsMusicReadStart` (`0x0079fff0`) and
`MsBattleProcess_Status_007917d0` (whose port calls the Rust
`MsMusicReadStart`): the original tail-jumps to `SndMusicRead` with its own
argument (`g_BtlEndMusic`, the fanfare 0x8a), and the port passed none, so
the fanfare never loaded. Fixed; all four now match.

### Sound in lockstep

Since 2026-10-27 (replay-flakes3) every game on the virtual clock (all
lockstep replays, the draw captures) runs FMOD as the audio capture does,
without the file: output `FMOD_OUTPUTTYPE_NOSOUND_NRT` (4), the same
software format, DSP blocks of one tick, streams decoded in `update`, and
the `FmodManager_tick` turns at each frame boundary. Nothing reaches the
speakers. `FFX_AUDIO_NRT=0` keeps the old real-time mixer; `realtime`
replays (event-cliff, event-arrival; boot and movie-fmv until 2026-10-27) are not on the
virtual clock and keep it too.

Before, the mixer ran on the sound card's clock, so a voice or a music
file took as many updates as the machine managed in its real length. In
event-besaid Wakka's "Hey! It's this way!" ends his auto talk
(`Ch_Mouth` `0x008344f0` moves the mouth from `rand()` while chr `+0x4d4`
is set, `Native_5076_ChrSetAutoTalk`) and closes the subtitle when the
voice ends (`SndStatusUpdate` `0x00887700` ORs the stream's play state
into `g_TkSndVoiceFlags` `0x0132ff10`). Six runs closed it at event count
0x74 to 0x82 (originals 0x7a and 0x82 side by side, Rust 0x74 and 0x75 at
55 s a run under load), and a slower run could end the line, and the
mouth, before event-besaid-2 at count 0x5f. With the turns, two original
and one Rust run closed it at 0x6f, and the three traces of the mouth
words (`*0x023c44e4 + n x 0x880 + 0x4d4`, 16 bytes, eight records) and
the voice flags agreed on every frame. What follows a voice (Wakka's
run, the river) and every wait on a music file now lands on fixed frames
too, so all lockstep references had to be recorded again with it.

### Flash on the virtual clock

Iggy (`iggy_w32.dll`) plays the Flash screens: the PC menu's pages, the
title, the save and load lists and the autosave prompt (`chocobo.swf`, the
running chocobo at the bottom right, 50x50 at 1220,660, which
`PhyreScene_showAutoSavingPrompt` `0x0066f480` opens when an autosave
starts: Besaid beach, the agency). The game ticks each player on the
render thread (`0x00a3d9f0`, a render command `IggyPlayer_QueueDraw`
queues: `while IggyPlayerReadyToTick: IggyPlayerTickRS`). The tick check
adds the time since its last call to the player's accumulator (`+0x28`)
and says ready while that reaches the period (`1 / fps`, `+0x21e0`); the
time is `QueryPerformanceCounter` (or `timeGetTime`) unless
`IggyPlayerDebugSetTime` has set one (`+0x21d0`, 0 for none; the last
check's time is `+0x21d8`). So how many Flash frames a slide or a fade had
run at a given update followed real time, in lockstep too: iggy-menus'
Key bindings page one slide frame short in two of five Rust runs, the
fades of pages 3-5 and the chocobo icon (by about 800-1,000 pixels between
original runs, and in one draw-field capture not at all: its draws
followed the wall clock, 122 to 128 of them over three frames).

Since 2026-10-27 (replay-flakes4) on the virtual clock the harness wraps
`FFX.exe`'s `IggyPlayerReadyToTick` import: before each check it sets the
player's time to the game time of the update the draw belongs to (the
virtual clock when that update's flip was queued, kept per flip as the
flip labels are), so every check of one draw sees the same time, and a
player's first check also takes it as its last one (the real time read
when the player started never enters an elapsed time). The hook log says
`Iggy's tick check on the virtual clock: on`. `realtime` replays keep the
wall clock. Reads of the raw clock outside the tick check (a player's
elapsed real time at `+0x30`, Iggy's own profiling) are left as they are.

### Accepted residue (M4 close, 2026-10-27)

What the replays still show between runs when M4 closes. Each item also
differs between two runs of the original, or is a few pixels of an
animation phase that the pinned state doesn't reach. None changes a trace
event. The sections below give the evidence.

- **Eye blinks:** draw-field's draw 113/115, the scene gates' blink
  entry, battle-ifrit-1 (Wakka, Yuna). The blink's wait comes from the CRT
  `rand()` in `chr_texanim_main_sub_old` (`0x0077ff00`); what moves it
  between original runs is not found ("What still varies (replay-flakes7)").
- **Rin's eyes:** 4-5 px at x 661..676 on event-agency-1, menu-shop-8 and
  menu-grid-9; seen between original recordings too.
- **Cloth:** Tidus's hood on event-besaid-4/-5, Rikku's strap on boot-3,
  kami0100's cloth ring. The cloth jobs ran beside the render thread's
  staging of the previous update's vertices; since 2026-10-31 a cloth job
  in lockstep waits for the flips queued before it (both programs,
  `FFX_HARNESS_CLOTH_ORDER=0` turns it off; `docs/host.md`, "The cloth
  race"). Which references that changes is for the user to decide; until
  they are recorded again this entry stays.
- **The loader's 16x8 texture and draw 45's texture-animation bind** on
  kami0100, now and then with several games at once.
- **event-besaid-1:** 3-4 px at varying spots in about one run in three,
  where the originals differ by 1.

Fixed on the way, so not residue: load pacing, `pin`, the lockstep hold
point, lockstep from the load, FMOD in lockstep, the save copies' file
times, Iggy on game time, `GlobalTime`, the title water counter, boot and
movie-fmv in lockstep, and the user's mouse in background games ("The
mouse in background games").

### What still varies (replay-flakes5, 2026-10-27)

Measurements on original code, two runs side by side each (probe scripts
in `~/ffx-work/flakes5`); nothing here is fixed yet.

- The map load (kami0100, `load direct 5 kami0100 lockstep`) is one
  update: `MovieCdReadTaskLoop` (`0x0076e660`) loops inside it until the
  read thread is done, a real-time number of passes (each runs
  `graphicProcessPs2DataLoadingCallback` and, with the loading screen on,
  `graphicRenderLoadingScreen`). The virtual clock does not move inside
  it: the hook log now says `harness: the clock moved N s in update M`
  for every lockstep update over which the clock moved more than 1.5
  frames, and the only such line is the `pin`'s jump. The load update's
  step (`app +0x24`) differed (`0x3d08abc4` against `0x3d08ab9f`), since
  the game time before `pin` follows the boot's length. Right after `pin`
  and at count 101 the 16 character records (`*0x023c44e4`, `0x8800`
  bytes) were the same in both runs except heap pointers, and so was the
  texture-animation table (`0x02310000`, `0xc00` bytes: the blinks). So
  kami0100's blink is no longer among its differences (the q1..q5
  references differ only in the cloth ring and `GlobalTime`); the cloth
  state lives in buffers outside the records and was not traced.
- `scene.GlobalTime` (`3.4367595` at count 101) is the pinned game time
  less 64 s, with digits finer than the `f32` game time at `app +0x120`
  (`67.43676`) holds, so the shaders' value is computed from the `f64`
  clock elsewhere. (Found and pinned: "GlobalTime and the title band"
  below.)
- The title after a game over (menu-save-4, iggy-menus 11/12): a draw
  capture of the title (`test20`) in two runs differs in one draw, its
  `ps.srv0`, a 1024x256 BC3 texture that changes every frame (the band
  at the top, y 0..280). Not Iggy's global generator (`iggy_w32.dll`
  `0x100c601c`, Marsaglia's xorshift128, never reseeded: reset in `pin`
  for a test, the band still differed), not the movie player (its frame
  `+0x6d8` is 0), not when Start is pressed in the opening (pressed at
  count `0x400` as boot does: still different). The boot's title, the
  first visit, matches in every run; the replays visit the title once
  before, running free (the taps of Start before `load direct`), so the
  band's animation state probably carries from that visit. Next: find
  the texture's owner and its counter, then pin it.
- Movies on the virtual clock (movie-fmv): with `realtime` taken out
  (`load direct 3 bsil0000 lockstep`, `pin`, the rest as the script) the
  movie never advanced in 450 updates, with FMOD mixing in lockstep: the
  manager plays (`+0x6d0` 1, `+0x6d2` 1), the player's decoder flag
  (`+0x38 +0x154`) is set, and no decoded frame reaches
  `Phyre_PVideo_PVideoPlaybackWin32_updateTexture` (`0x00a284a0`, which
  counts `+0x100` up one per frame it takes). The demux and decoder
  threads block on queues fed by the reading thread; what that thread
  waits for in lockstep is not known yet, so movie-fmv stays `realtime`.

### GlobalTime and the title band (replay-flakes6, 2026-10-27)

Probe scripts in `~/ffx-work/flakes6` (`probe.sh`, `title-*.txt`); the
harness's `readp` now follows a chain of offsets (`readp 0x0193bf80 0 8 8
0 0x1200`: `*(*(*(*0x0193bf80) + 8) + 8)`, 0x1200 bytes), and
`iggyplayers` lists the Iggy players the tick check has seen.

- `scene.GlobalTime` is `FFXApplication +0x3b0`, an `f32` of its own,
  not the game time. `FFXApplication_updateGlobalTime_0042fa00` (from
  `FFXApplication_animate`) adds each update's step (`+0x24`) to it while
  the game runs (not loading, not paused), wraps it to 0 at 2400 s, and
  copies it to `+0x120` after `PApplication::frame` has put the game time
  there; `PSceneWideParametersKey_initialize` (`0x004fe940`) takes the
  shaders' value from the renderer's context (`app +0x50`) `+0xd0`, that
  copy. Every map change sets it to 0 (`PhyreScene_fieldMapShutdown`
  `0x0065d230`), so at count 101 it is about 101 frames: 3.4 s. Right
  after `load direct 5 kami0100 lockstep` two original runs held
  `0x3498c000` and `0x347cc000` (2.8e-7 and 2.4e-7 s: the load update's
  step, taken from the free-running clock, less the reset), and the `f32`
  sums of the later one-frame steps kept that difference in their last
  bits (2-16 ulp in the gates, more with real-time waits). `pin` now
  sets it (and its copy) to 0, as a map load does; it used to write the
  game time into the copy, a value the shaders saw for the one frame
  before the next update rewrote it.
- The title band (menu-save-4, iggy-menus 11/12; `test20`, map `0x17`):
  in a draw capture (`FFX_GFX=1`) it is draw 26 of 82, a quad (6 indices)
  with `menudefaultshader.fx.phyre` for both stages (vs `1d1e29b68503e9b0`,
  ps `08b62fe4f7b49bc5`) and a BC3 1024x256 texture in `ps.srv0` whose
  content differs between runs and between frames. Its counter was not
  found; ruled out at the title in two original runs: the
  `TextureAnimationManager`'s 14 `TextureAnimationInfo`s (`+0x7c`,
  `+0x80`: period 0.5, timer, frame and the playing byte all 0, the same
  in both), the 14 map parts (`Yn_MapPartCount`; the parts' animation
  words, frames `+0x96`, counts and rates the same, only heap pointers
  differ), the texture video (`g_PhyreScene +0xdd0` 0: none loaded),
  Iggy (the one player the tick check ever saw does not tick at the
  title) and `GlobalTime` (the same in both). The two runs' captures came
  7 updates apart (boundaries 874 and 881), from the free-running boot
  and title before `load direct`. Lead: the menu system draws with
  `menudefaultshader` (`TkMenuDrawAll`, the cached title texture
  `0x025d16cc` that `MenuTextureManager_LoadSaMenuTexture` keeps). The
  shots stay as they are: the two recordings differ over the band, so
  `shot-compare.py` leaves it out, and the rest of the title matches.

What else varies, with the evidence of this round (two original
recordings of the main and the extra list made on this branch, compared
with each other and with the shared ones of replay-flakes5; then five
`run-all.sh` runs of each list, three games at once):

- boot-3 and boot-4 (`realtime`): the shared recordings differ by 417
  pixels (x 110..927, y 1..610) and 641 (x 842..886, y 428..457); this
  round's two were the same, and the shared ones matched them elsewhere.
  Between original runs only; the opening follows its music in real time
  and `shotwhen` pins the shots to the event count, not to the stream.
  Five Rust runs passed against this round's pair.
- Rin's eyes (x 661..676 at the agency counter: event-agency-1,
  menu-save-2 y 359..362 25 pixels, menu-shop-8 y 212..215 37 pixels,
  menu-grid-9 y 345..347 4 pixels): between this round's two original
  recordings in menu-save-2 and menu-shop-8, and in one of five Rust runs
  in menu-grid-9 (4 pixels, under the streak limit). A blink a frame
  apart; the middle-calc jobs that draw it are seeded from the event count
  ("How it gets in"), so what still moves it is not known.
- kami0100's cloth ring (the gates' `vb5`, 27 draws in every pair): not
  measured again. Lead: like `GlobalTime`, the cloth steps the load
  update with that update's step, which follows the boot's length
  (`0x3d08abc4` against `0x3d08ab9f`, replay-flakes5), and `pin` comes
  after it; its state lives in buffers outside the character records.
- menu-shop's cursor boxes (x 210-266, y 167-191; 25-473 pixels in the
  h4b3 merge verify): not seen in five runs.
- movie-fmv's reading thread in lockstep: not looked at again
  (replay-flakes5's finding stands: movie-fmv stays `realtime`). In one
  of the five extra-list runs (Rust) the movie did not advance in
  `realtime` either: movie 2 was requested and the manager played
  (`+0x6d0`), but the frame `+0x6d8` stayed under 64 for 1,200 updates
  and the first `shotwhen` timed out. Three more Rust runs and three
  original runs side by side were fine (so 1 of 9 Rust runs, 0 of 5
  original runs counting the two recordings); the same stall as
  replay-flakes5's in lockstep, not explained.
- battle-ifrit-1 and -2: 3 and 9 pixels on Wakka's head (x 905..918,
  y 462..469; his idle pose) in two of five Rust runs, while the two
  original recordings agree there. The 3 passed as a streak, the 9
  failed extra run 3. Not measured on more original runs, so not known
  whether the originals vary there too (the idle pose did in
  battle-attack before `pin`).
- event-besaid-4 and -5 differ between any two original recordings (4,000
  to 10,000 pixels, the river walk after the voiced line), as before; the
  comparison leaves those pixels out.

### Movies in lockstep (replay-flakes7, 2026-10-27)

Probe scripts in `~/ffx-work/flakes7` (`movie-ls*.txt`, `player.py`
decodes the player's queues from `readp 0x00cded3c 0x38 0x2d8`). The
player is `PVideoPlaybackWin32` inline at `g_FMVPlayerManager +0x38`
(`PhyFMVPlayerManager_fmvPlayer_initialize` `0x006d8f30` passes
`esi+0x38`); its three `CDataFrameQueue`s are byte rings: `+0` the video
packets (4 MB), `+0x40` the decoded frames (30 of them), `+0x80` the
Vorbis packets (1 MB), each with `+8` read, `+0xc` write, `+0x2c` open,
`+0x30` size, `+0x34` pops, `+0x38` pushes.

- **Why the movie never played in lockstep, and stalled once in
  `realtime`.** The reading thread (`0x00a27880`) waits on its event
  (`+0x2ac`) and runs the demux (`PVideoPlaybackWin32_DemuxLoop`
  `0x00a27650`) only while the demux state `+0xe8` is not 2; the demux
  sets it to 1 when it starts and to 2 when it ends (the file read, or the
  player closed), and only `PVideoPlaybackWin32_initialize` (`0x00a27cf0`)
  sets it back to 0. `PhyFMVPlayerManager_PlayVideo` (`0x006d7430`) with
  0 (start a preloaded movie: what movie-fmv calls, as
  `Native_b009_MovieCameraWait` does) only resumes the preload when its
  first frame has been taken (`+0x6e4`, set by `UpdateTexture` once
  `updateTexture` takes a frame, which it does only after the 30-frame
  prebuffer is full); before that it opens the movie again
  (`0x006d8fc0` -> `0x00a27f20`, which closes the player first). The
  close ends the running demux (`+0xe8` = 2), the new open signals the
  reading thread, and the reading thread does not demux again: no packet,
  no frame, the movie's frame (`+0x6d8`) stays 0 for good. Measured in
  lockstep (original code): 60 updates after the manager was set up the
  prebuffer held 27 frames, the replay's `graphicPlayVideo(0)` reopened
  the movie, the queues were empty from then on (pops and pushes 0), the
  reading thread sat in its wait (`0x004302aa` <- `0x00a278ab`) and the
  decoder in its packet take (`0x00a3dfee` <- `0x00a279d7`). In `realtime`
  the replay's 60 updates are 2 s, enough for 30 frames unless the
  machine is loaded: the one stall in 9 Rust runs (replay-flakes6) was
  this, inferred from the same symptom (manager playing, frame under 64 for
  1,200 updates).
- **`holdfor <range> <value> <mask> <ms>`** (lockstep only): holds the
  game at the boundary it stands at until the bytes match, at most `<ms>`
  of real time, with no update running meanwhile. movie-fmv holds for the
  decoded-frame queue's push count (`*0x00cded3c+0xb0`) to reach 30, so
  the movie starts in the same update in every run, whatever the decoder
  threads' speed. From there the video takes one frame per update (a
  take that blocks while the decoder is behind) and the stream decodes in
  the FMOD turns, so both follow the update count.
- **`callnext <address> [args]`**: `call`, but at the start of the next
  update (after the boundary is left, the loader's turn and the FMOD
  turn), and in lockstep that one update runs. `graphicDestroyFmv`
  (`0x0063df30`) called with `call`, while lockstep held the main thread
  at the boundary, never returned (two runs, 10 minutes each, until the
  replay's read timed out), and with `callnext` it returns at once. Which
  wait it was is not traced; the render thread holds the render lock
  through `Present` until the boundary is left ("Load pacing"), and the
  close unbinds the movie's textures, so a wait for that lock is the
  likely one (the FMOD stream's shutdown spin in `0x00a278f0`, the other
  candidate, never ran a second pass with `callnext`: a `System::update`
  hook on its `Sleep` was tried and never called). The earlier note that
  `graphicInitFMVPlayer` with `call` hung the game is the same thing.

movie-fmv runs in lockstep since then (`load direct 3 bsil0000
lockstep`, `pin`, `holdfor`, `callnext`; about 20 s). Three original
runs gave the same trace and the same shots 1-3, and those equal the
`realtime` recordings to the pixel; the field after the movie (shot 4)
is a lockstep frame now and was re-recorded.

### The title band (replay-flakes7, 2026-10-27)

The band at the top of the title after a game over (menu-save-4,
iggy-menus 11/12; draw 26 of `test20`'s capture, `menudefaultshader`, a
1024x256 BC3 texture that changed every frame) is the title's water
animation: `PhyreScene_drawMainMenuWaveEffect` (`0x0065b5b0`, through
`graphicDrawMainMenuWaterEffect` `0x0063e920` from `Sg_MainLoop` while
`g_YnTest20Seen` `0x025d5ebc` is set) draws
`menu/titl/GCM/Water_%02d.dds.phyre` with frame `g_TitleWaterFrame`
(`u8` `0x00ccba09`), then steps it modulo 70 and counts
`g_TitleWaterDraws` (`0x00ccba0a`) up. Nothing else writes either, so a
later title showed the frame that the free-running first visit (the taps
of Start before `load direct`) had left. `pin` sets both to 0. Not the
`TkMenuDrawAll` lead of replay-flakes6: the band is a UI element of the
scene, not a menu draw. With it, the two original recordings of
menu-save (menu-save-4: 339,454 pixels apart before) and of iggy-menus
(11 and 12) agree to the pixel, so the comparison now covers the band.

### What still varies (replay-flakes7, 2026-10-27)

Original code, measured this round (probe scripts and logs in
`~/ffx-work/flakes7`):

- **Eye blinks.** battle-ifrit-1: four more original runs against the two
  recordings: three equal to `orig`; the fourth differs from it by 151
  pixels on Wakka's face (x 900..923, y 454..476), and `orig2` differs
  from `orig` by 165 on Yuna's face (x 399..425, y 413..437). By eye both
  are the eyes, so the Rust runs' 3 and 9 pixels there (replay-flakes6)
  are this residue, not a port. The same kind as draw-field's draw 113
  and the scene gates' eye-blink entry: `chr_texanim_main_sub_old`
  (`0x0077ff00`) draws a blink's wait from the CRT `rand()` (`% 90 + 60`)
  when its state restarts; the middle-calc jobs that run it are seeded
  ("How it gets in"), and the four runs took the same updates from the
  load to the battle and to each `waitfor`, with the loader freed only in
  the map load's update. What moves the blink is not found.
- **Cloth.** kami0100's cloth ring (gate entry): pinning at the load's
  boundary too did not remove it. boot-3 in the first main-list proof
  run: Rikku's back strap differed (2,029 pixels by value, 32 over the
  comparison's noise; every `waitfor` and shot at the same update as in
  the passing runs). event-besaid-4 in the fourth: 609 pixels outside
  the 3,674 the two originals differ by, all on Tidus's hood and the mesh
  on his leg, the hood with a dark notch the originals never show (by
  eye: as if part of its vertices were a step behind); the originals'
  own difference there is the same leg mesh. battle-magic-3 in the
  fifth: 43 pixels (1,498 by value) on Tidus inside the spell's haze,
  where the originals agree. So cloth is most of what is left in the
  main list: the river walk's event-besaid-4/-5 differences between
  originals included. Leads in `docs/drawdiff.md`, "Scene gates": the
  cloth jobs run from the end of `Ch_DrawMain` to the end of the update,
  beside the main thread and the render thread. A fix would order the
  cloth jobs against whatever reads the vertices (in lockstep), then needs
  every reference recorded again.
- **The eye-blink bind and the loader's 16x8 texture** in the scene
  gates: bsil0000's r1 has the blink's BC1 frame where r2 and an all-hooks
  capture have BC3; kami0100's r2 has the loader's texture
  (`f1de6dea8bd5f574` srv1) another way than r1; one all-hooks kami0100
  capture differed from both on draw 45's texture-animation bind
  (`vs 598aad727f6ce184`, srv1 32x32), and the next one passed against
  r1. All three were seen with three games at once; none is on the
  scene's list where it was seen, and the lists were not loosened.

Proofs of this round (`run-all.sh`, three games at once, other agents'
games beside them): the main list against the shared references (with
this branch's menu-save recording), the extra list against the shared
ones with this branch's movie-fmv and iggy-menus recordings
(`~/ffx-work/flakes7/shots-extra`):

| Run | Main | Extra |
|---|---|---|
| 1 | FAIL boot-3, 32 pixels: Rikku's strap (cloth) | FAIL iggy-menus: after the game over the title's world never loaded |
| 2 | pass | pass |
| 3 | pass | FAIL iggy-menus, the same |
| 4 | FAIL event-besaid-4, 609 pixels: Tidus's hood (cloth) | FAIL battle-ifrit-1, 9 pixels: Wakka's eyes (blink) |
| 5 | FAIL battle-magic-3, 43 pixels on Tidus | pass |

movie-fmv (lockstep) passed in all five, shots and trace. The iggy-menus
failure is new: after `AtelJumpGameOver` the map word went to `0x17` as
in every run, but the title's world (`test20`) never loaded (no `world:
scene test20` in the hook log; map `0x17` for 1,470 updates until the
`waitfor` for the opening, `0x15d`, timed out). Original code never did it
(the two recordings and three more runs); with every hook it did in 3 of
7 runs. With six of the hooks added since replay-flakes6
(`PhyreScene_initScene`, `PhyreScene_doOnFieldMapAssetLoaded`,
`LoadingScreen_prepareMesh`, `PhyFMVPlayerManager_initialize`,
`FFEscMenu_initializeVideoSettingPage`,
`MenuDynamicGeometry_setShaderClusterAndMaterial`) disabled
(`FFX_HOOK_DISABLE`) it passed 6 of 6; with the first three of them
disabled 6 of 6, and with `PhyreScene_doOnFieldMapAssetLoaded`
(`0x0065af60`, h3 r18) alone disabled 6 of 6. So that port is the lead
(a 1-in-3 failure, so six passes leave about a 9% chance per step that
the culprit was on): the title's map load after a game over does not
finish with it in about one run of three.

The same port is the lead for kami0100's scene-gate failures with every
hook on (the h3b agent's 4 of 7, `dg-kami-h3b2-*`). Gated against
`dg-kami-r1`: with every hook, 5 of 9 captures failed (h3b's seven and
this round's two), on draw 31 (the loader's 16x8 texture,
`f1de6dea8bd5f574` srv1) in 3 and on draw 45 (a texture-animation bind,
`598aad727f6ce184` srv1, 32x32) in 2; six original captures (r2, lp1,
lp2, h3b's orig1/orig2, q2) differed in draw 31 once (r2) and never in
draw 45; only-m4 (`h3b2-m4a`) and `addAnimatedMaterials` off (`off2`)
passed; with `PhyreScene_doOnFieldMapAssetLoaded` disabled, 6 of 6
passed (`dg-kami-f7nodo1..6`). So the texture-animation flake is more
frequent with every hook on, and the map-asset callback's port is where
to look: it handles each asset of the field map as it arrives from the
loader, which is where the loader's timing reaches the main thread. The
first 16 of the 22 `TextureAnimationInfo`s (`*0x00cccaa8 +0x80`) held the
same period, timer and frame (0) at count 101 in three original and three
Rust runs, so the bound frame is not chosen by a timer that differs.

### Not the map-asset callback (fix-dofmal, 2026-10-27)

The lead above was wrong: `PhyreScene_doOnFieldMapAssetLoaded`'s port
does what the original does, and both failures happen without it.

- The asm against the port, line by line: the same stores in the same
  order (the count's increment before the reserve, the slot store, the
  model word before `getSymbolById`, `+0xd8` after it), the same callee
  arguments, the same frame matrices, `eax` 0 on every path; the
  cursor walks step as the original's inlined loops do.
- In the game, a diagnostic hook (not in the repo; kept in
  `~/ffx-work/dofmal`) ran either the original through a trampoline
  (`FFX_DOFMAL=orig`) or the port (`=port`) with every other hook on,
  and logged each call: thread, time, the asset array before and after,
  the model word, `+0xd8`, the reader's asset count, and after the model
  call a hash of every placed 3x4 and its owner's `+0xc`. All calls come
  from the AsyncLoadManager thread, one at a time; each takes 1-10 µs and
  the model call under 1 ms, on both sides. The placed matrices hash the same
  on both sides for every map seen (test20, memochek, kami0100,
  cdsp0000 with `scaled` 1, loopdemo).
- iggy-menus, the title after a game over (`call AtelJumpGameOver`,
  map `0x17`, test20 never loaded): with the port, 1 of 13 runs failed;
  with the **original** through the trampoline, 2 of 8; and on main's
  build, where nothing hooks `0x0065af60`, 2 of 9 (`of4`, `of5`: the
  map word still `0x17` 600, 1,500 and 3,000 updates after the call).
  In every failure the last callbacks were cdsp0000's (all 161 assets
  in, so `doOnAllFieldMapAssetsLoaded` ran) and none came for test20:
  its load was never requested. At the stall the loader thread waits
  idle in `AsyncLoadManager_threadMain` (`0x006914fc`) with both
  request lists empty (`g_AsyncLoadManager +0x20`, `+0x2c` = 0), and
  the main thread sits at its update boundary, so the game goes on
  updating without asking for the map: the cause is on the main
  thread's game-over path, not in the loader. replay-flakes7's
  0 of 6 with the port off was luck (about one run in five fails either
  way).
- kami0100's gate against `dg-kami-r1`, every hook on: 5 of 5 passed
  with the port (diagnostic), 1 of 1 with the original through the
  trampoline, 3 of 3 on main's build. The draw 31 / draw 45 failures
  did not come back in nine captures; the earlier 5 of 9 included the
  h3b agent's seven captures from its own branch.

The port stays unhooked until the game-over flake is found (its
`ported!` entry is a comment in `ported/h3_glue_render.rs`); with that
fixed, iggy-menus and the kami0100 gate can show 6 of 6 with it on.

### The mouse in background games (fix-gameover, 2026-10-27)

The iggy-menus failure above (after `AtelJumpGameOver` the title's world
never loads) was not `PhyreScene_doOnFieldMapAssetLoaded`, not a port
and not the game over: it was the user's mouse. fix-dofmal (above) had
already seen it with the port off and with the original through a
trampoline. Probe scripts and logs of this round in
`~/ffx-work/gameover`.

- The mouse device's update (`Phyre_PFramework_PInputDeviceMouse_update`,
  `0x0062d6f0`, the game's only `GetCursorPos` caller) turns the desktop
  pointer into a window position (`+0x10c`/`+0x110`, pixels times 255),
  and the PC menu (Iggy) moves its cursor to the entry under it. The
  harness dropped the DirectInput mouse state (buttons, deltas) in
  background mode but not `GetCursorPos`, so the user's pointer, resting
  where a background game's window lies (under the other windows), chose
  PC-menu entries, and iggy-menus' keys walked other pages. In the
  original-code recording run of 11:42 (`run-all.sh --extra --record`,
  `%TEMP%\ffx-snap\runs\20261027-114250-201431\orig`, which failed the
  same way) the pointer sat on System setting in shot 1, the script's
  Enters opened Special features and Change parameters (and Get all
  items' confirmation), and the last Esc left the PC menu open (shot 10).
- With the PC menu up, `FFXApplication_animate` skips the whole update
  (`graphicIsEscMenuActive`, `0x0063da80`), so the game over's jump waits
  for ever: the map word is `0x17`, `g_TkEventJumpRequest` 1, the event
  count (`0x01325d94`) and `g_SgFrame` stand still, and the loader is
  idle with no request: the whole symptom ("test20 never requested").
- So it struck original code as well as Rust, in bursts (when the
  pointer rested over the games' part of the screen: the failures of
  11:43 and 11:58), and in none of this round's 40 original and 66
  all-hooks runs, made while it rested elsewhere.
- On demand, with `cursor 300 220` (over System setting) before the PC
  menu opens: 4 of 4 runs stalled, 2 original and 2 with every hook,
  with the values above and `graphicIsEscMenuActive` 1.

The harness now replaces `GetCursorPos` in background mode: the game
sees a pointer far outside its window (`-32000, -32000`), or the test's,
set in client pixels with `cursor <x> <y>` (`cursor off`: none again).
`SetCursorPos` (the debug free camera) and `ClipCursor` (full screen) do
nothing then, so a background game never moves or traps the user's
pointer either. The game test `start_up_input_and_kernel_mod` checks
both positions on the mouse device (`mouse_is_the_tests`; it fails with
the patch left out, with the test's pointer ignored, or with a default
inside the window). The Iggy pages draw their pointer where the game puts
it, and the shared iggy-menus recording `orig` (11:43) is that stalled
run itself (its trace ends at update 6981; shots 8-10 are the PC menu,
11 and 12 missing), so iggy-menus was recorded again
(`~/ffx-work/gameover/shots-extra`): the two new originals agree to 0
pixels on shots 1-3, 6 and 9-12 and to at most 64 on 4, 5, 7 and 8 (the
sliders' column), against 30,100 to 921,543 between the shared pair. A
Rust run differs from them by 16-17 pixels on shots 1-9 and 9 on 10, all
by one or a few levels at x 594..624, y 320..398 (the field behind the
menu), and 0 on 11 and 12.

Proofs, with the fix: iggy-menus 15 of 15 with every hook (the whole
script, three at once); `run-all.sh --extra` and the main list pass;
the draw-field gate passes. Those ran with
`PhyreScene_doOnFieldMapAssetLoaded` unhooked; after merging main, which
hooks it again (fh-learn), iggy-menus passed 6 of 6 with it on.

### Command latency (pc2-input, 2026-10-29)

On the second machine (PC2), driven over SSH, every `load direct` failed
with "the title scene did not come back". The hook log showed the title,
memochek, loopdemo and the title again. The input itself was fine:
`pad start` put `0x800` into the pad word (`0x00ccb170`) on the next
update, and `keys 30` (B) did the same. The cause was time.
`screens::load_direct` polls two reads and sends `press start 3 20` until
the title comes back from memochek (map `0x17`, previous map `0x15c`). In
fast mode memochek lasts about 120 updates. On PC2 one turn of that loop
took 100 to 330 updates (0.2-0.7 s), so no press landed during memochek.
The opening (map `0x15d`) ran, and a later Start skipped it to the
title, now with previous map `0x15d`. The loop waits only for `0x15c`, so
it pressed Start until its 120 s ran out.

The delay was TCP's: the client wrote a command and its line end as two
writes (`writeln!`), and the hook wrote replies the same way. With
Nagle's algorithm on, the second small segment waited for the delayed ACK
of the first, about 200 ms once the connection had left quick-ack mode. A
probe measured it: 50 reads took 28 updates at the start of a game, but
later each `read`/`frame`/`press` turn took about 100 updates. The main
machine never showed the delay (why its loopback differs is not known).
Both ends now set
`TCP_NODELAY` and send each line in one write (`Game::connect`/`command`,
the hook's `serve`). On PC2 the loop then took 25 updates a turn (the
press's 23 plus the reads), and the title came back from memochek at the
fourth press. `run-all.sh --record` then recorded the main list and the
extra list there.

The `ffx-harness` crate's `Game::command` and `tools/harness.py` (which
flushes whole lines) are the only clients.

## Developer saves

The game ships 110 saves the developers used to jump into the story
(found by the Debug Revival mod, its `docs/research/field.md` and
`battle.md`): `ffx_data/gamedata/ps3data/savesforviewer/1` to `110` in
`FFX_Data.vbf`, 0x64f8 bytes each, from the opening (save 1: Baaj temple,
scenario 42) to the end (save 110: scenario 3210). The block at `+0x40`
is the save data as `g_SaveData` holds it: the map and entrance it jumps to
at `+0xba` and `+0xb8`, the scenario at `+0xbec`, the place name index at
`+0xe`. Nothing from them goes into git; they stay in the archive.

Their loader is `TkDebugLoadViewerSave` (`0x008b55e0`, cdecl `(n)`), reached
only from the PC tweak panel's "Game Section" entry. Unless `n` is the last
save it loaded (`0x00c5a038`), it has `debugLoadForViewer` (`0x00649040`,
cdecl `(n, buffer, size) -> 0 | -1`) read the file into `g_SaveFileBuffer`
(`0x01597f70`, 0x6900 bytes), copies the buffer's game block (`+0x40`, 0x68c0
bytes) over `g_SaveData`, notes `n` and jumps with `AtelSetEventJump`
(`0x0086fec0`). `debugLoadForViewer` opens
`<stream prefix>/FFX_Data/GameData/PS3Data/savesforviewer/<n>` with the CRT's
`fopen`, which cannot see into the archive, so on PC it always fails and
nothing happens. A file shorter than the buffer leaves the rest of the
buffer as it was (`fread`): the copied block's last 0x3c8 bytes
(`g_SaveData +0x64b8..`, PC-only fields) are whatever the buffer held.

With the harness on, `ffx-hook` replaces `debugLoadForViewer`
(`crates/ffx-hook/src/devsave.rs`, installed whatever `--hook-disable`
says, so the original code runs under the same loader) with a reader that
takes the same name through the game's own file layer
(`fiosUnifyFilename`, `fiosIsFileExist`, `fiosOpen(path, 1)`, `fiosRead`,
`fiosClose`), which finds it in the archive, with the original's results.
The harness command `devsave <n> [lockstep]` then calls the original
`TkDebugLoadViewerSave(n)` on the main thread between two updates:

- it clears the last-save word first (a repeat would be skipped);
- `AtelSetEventJump` acts only when the current ctrl work holds the control
  (`*g_ScriptContext` bit 0x80) or the debug flag is on, so the command
  takes the control as `loadsave` does (ctrl work 0, bit 0x80, the context
  put back after the call). The debug flag stays off;
- on the title (map `0x17`) it first runs the title script's part around
  its Load menu, as `loadsave` does (`loadsave::leave_title`: `0x00aa(1)`,
  `AtelSetEventMode(2)`, the music and screen fades, the map fade's frames
  and type 0), so the title leaves as for a load;
- `lockstep` holds the main thread at that boundary, as `loadsave <save>
  lockstep` does;
- the reply: `ok developer save <n> map <m> entrance <e> scenario <s> place
  <p> context <ctx> (from the title)`.

`ffx-rust.exe` serves the same command (`crates/ffx-host/src/devsave.rs`,
2026-11-01, host-devsave): `debugLoadForViewer` is wrapped in the
function table, so the original `TkDebugLoadViewerSave` (in Unicorn) calls
the same reader through the same file layer; without the harness the wrap
runs the original, except inside `devsave::load` itself (a frontend's
`Request::DevSave`, docs/state-api.md "Requests"), which reads from the
archive too. The title's part is `loadsave`'s `leave_title`, shared
with `loadsave` there too.

No save file is read or written: the sweep's games run with
`copy_user_data: false` (an empty save folder in the sandbox). Saving from
such a game afterwards would write the developer's state into the sandbox's
slot, never the user's.

The replay line `load devsave N [script] [lockstep]`
(`screens::load_dev_save`) boots, taps Start until the title proper runs
and sends `devsave N` there, like `load direct`. From the field the command
works too (the developers' own use): the mod refuses it while an event
effect plays (`maps.md`, "Effects"); the harness does not check.

### The coverage sweep

`tools/devsave-sweep.sh OUT [n...]` plays
`crates/ffx-harness/examples/devsave_sweep.rs` once per save, one game after
the other in one game slot, and on a machine other agents use too it waits
until no `FFX.exe` or `ffx-rust.exe` runs (`tasklist.exe`) before each
launch. Each game: the original code (`FFX_HOOK_DISABLE=replacements`),
every function of the dump armed (coverage mode, `coverage.py candidates
--all`), the spell overlays in Unicorn (`FFX_MAGIC_EMU=1`: each overlay's
unload report names its entry points that ran), seed 1, fast mode, virtual
clock. The session: `load devsave N`, 900 updates, Circle once a second
until the player has the control (ctrl work 0 `+0` bit 1) or 45 presses
passed, the main menu opened (Triangle) and closed (Cross), then one battle
where the Debug Revival mod's checks allow it (no battle, the current ctrl
work holds the control, no map change pending, no event effect, no magic
file loaded or unloading): the battle field of the map number a random
encounter looks up (`TkGetNowEventJumpMapNo`, `g_SaveData +4`; the event's
own map id at `+0` is another numbering), else the area's first field (the
event name's first four letters, as battle-ifrit fights `kami00` from the
agency `kami0100`), group 0 formation 0, Circle through the commands, 600
updates more. Per save `OUT/<n>.txt` (`key<TAB>value`: script, control,
menu, battle, end, the hook log's devsave, fault and overlay lines),
`<n>.hits` (its coverage) and `<n>.out`.
`tools/devsave-coverage.py OUT` sums it up against the coverage before
(the M4 run's `~/ffx-work/m4/coverage2/hits` and `symbols/hook-hits.txt`):
`summary.md`, `new-ported.tsv`, `new-functions.tsv`, `magic-entries.tsv`.
`devsave_sweep N REPORT snapshot <windows path>` writes a memory snapshot
after the 900 updates instead (run it without coverage mode: the image
holds the unfired `int3`s), for harvesting (`docs/hooking.md`,
"Harvested call states").

First sweep (2026-10-31, PC2, 110 saves, 30-60 s each): every save loaded
from the title and ran to the end; none crashed, hung or showed a dialog.
105 sessions opened the main menu; 5 saves (22, 24, 29, 30, 72) were still in
a scene after the 45 presses. 99 started a battle (in 25, 36 and 48 the battle's file
opened but its phase 1 never came within 4000 updates); 11 had none (areas without encounters: `bsvr`, `djyt`, `swin`,
`guad`, `luca`, `ptkl`; one where a battle already ran). Coverage, against
the M4 run (all replays and sessions, 10,601 functions): 11,533 functions
reached, 1,717 not reached before, 1,022 of them only in some saves (the
story; the other 695 run in every session, start-up code the M4 run did not
arm). 1,687 hooked ports ran with no real run before (993 story ones).
Of the 4,933 functions `symbols/m5-dropped.tsv` drops, only
`TkDebugLoadViewerSave` ran, which the `devsave` command calls itself. 51
spell overlays loaded (50 that no replay reaches); 394 overlay entry points
ran, 354 of them bound to an `ffx-magic` port. The results stay outside git
(`~/ffx-work/devsaves/sweep`: per-save reports and hits, `summary.md`, the
TSV lists). Nine snapshots of saves 17, 34, 51, 62, 76, 103 (in battle) and
34, 62, 103 (field) gave harvested states for 17 of the story ports (20 MB
in `~/ffx-work/harvest/dev*`); the eleven effect functions among them have
`harvest_test!` lines in `harvested_vfx.rs`. Most story ports run once at a
map load or a scene, not in the 60 frames a driver runs from a snapshot.

## Parallel games

`Game_Main` (`0x0062ee50`) takes the named mutex
`9B8F7468-6DE0-4C5A-9209-89D363F8FCC9`; when it already exists the game
shows "Same program is already running." and ends. With the harness on, the
hook replaces the `CreateMutexW` import and gives that one mutex a name per
port (`…-harness-<port>`), so harness games run side by side; without the
harness the game is unchanged. `quit` ends the process with
`TerminateProcess`: running the game's own shutdown from the harness thread
once deadlocked, and that process, stuck while exiting, kept its mutex (and
its harness port) until it finally went away.

Each game runs in a slot of a pool (`crates/ffx-harness/src/slot.rs`),
shared by all worktrees in `~/ffx-work/game-slot`: `FFX_GAME_SLOTS` slots
(default 3, see the measurements below). Slot `n` selects

| | |
|---|---|
| game folder | `~/ffx-work/instances/<n>` (`FFX_INSTANCES_DIR`) |
| harness port | `27100 + n` (`FFX_HARNESS_PORT` is the base) |
| Documents folder | `~/ffx-work/harness/<n>/home` (`Options::home`, `Home::Instance`) |
| output folder | `~/ffx-work/harness/<n>` (`FFX_HARNESS_DIR`; `Game::out_dir`, screenshots) |
| lock | `~/ffx-work/game-slot/lock-<n>` |

An instance folder (`tools/instance.sh <n>`, called by `tools/run-game.sh
--instance <n>`) is the game folder made of hard links (`cp -al`: same
filesystem, no space; about 3,200 files, 0.2 s). Windows loads `FFX.exe`,
its DLLs and the archives from such a tree over the WSL share like from the
game folder. The links are rebuilt only when the game folder's listing
(names, sizes, times, inodes) changes; `mods/` is made afresh at every
launch and holds only each `Options::mods` folder (`--mod DIR`), as
`mods/<name>`. Test games run without the user's mods (the game folder's
`mods/`, 16 character mods on this machine; user decision 2026-10-24):
replays, captures and game tests see the game as shipped plus what a test
passes. `tools/instance.sh N --user-mods` (or `FFX_INSTANCE_USER_MODS=1`)
links the game folder's `mods/` in as well. Files a launch installs or something writes in place are
never links: the instance's own `DINPUT8.dll` (the caller's build, replaced
at each launch), `ffx-hook.log` (`Game::log_path`, `Game::new_log` for this
launch's lines), `ffx-launch.exe`, the renderer's files (`ffx-render.toml`
copied at each launch). Tests that change mods pass them in `Options::mods`
instead of writing into the game folder, so games side by side never see
each other's.

`Options::home` (default `Home::Instance`) is made afresh at each launch:
a copy of the user's saves (`copy_user_data`), then `Options::saves`,
`(name, file)` pairs put into its `FINAL FANTASY X` folder (`ffx_001` is
load-screen entry 1), so a test can start from a given save with
`copy_user_data: false`, and the sandbox's settings. A home inside the
user's real Documents folder is refused.

Other launchers (2026-11-15, M6). `Game::launch` runs `tools/run-game.sh`
unless `FFX_HARNESS_LAUNCHER` names another program (`Options::launcher`),
which gets the same options. `tools/deck/deck-run.sh` is one: it starts
the game on the Steam Deck under Proton and forwards the harness port over
SSH, so the harness, the replays and their slots run here unchanged
(`docs/m6.md`, "The Steam Deck"). `FFX_HARNESS_STARTUP` (seconds, default
90) is how long `Game::launch` waits for the harness's first answer; a
new Proton prefix takes longer. `tools/replays/run-all.sh` with
`FFX_REPLAY_COMPARE_ONLY=<run folder>` starts no game and builds nothing:
it compares (or with `--record` stores as references) runs made
elsewhere, laid out as its own (`<folder>/rust`, `orig`, `orig2`).

### Sandbox settings

`tools/sandbox/GameSetting.ini` is every test game's `GameSetting.ini`
(`ffx_harness::SANDBOX_SETTINGS`): the user's own is never read. Until
2026-10-24 the sandbox copied the user's file; the repository's file holds
the values that copy had, which the replays were recorded with: English,
1280x720 in a window, vsync off, `Quality=VQ_LOW`, `Shadow=0`, no MSAA or
post AA, the key bindings, and `TextureQuality=TQ_LOW` (the user,
2026-10-24: tests don't need high-quality textures; it drops the top 2 mip
levels of every texture). Change a value there, in one line, and record
the replays again. `ffx-harness` drops the file's `#` comment lines when
it writes the sandbox's copy (the game's parser, `Settings_Load`
`0x00401cb0`, knows only `key=value` lines), and sets `Resolution`,
`ScreenMode`, `Mute` and `MasterVolume` (`FFX_TEST_VOLUME`, default 5).

`FFX_SAVES_FROM` (a WSL path) makes the sandbox copy the saves from that
folder instead of the user's game folder under Documents. A second machine
(PC2) sets it to a copy of the main machine's folder, so its replays load the
saves they were written for and its user's own saves aren't read. Copy the
folder with its modification times (`rsync -t`): the save lists sort by them.

Other settings for one game (2026-10-26, m4-coverage2): a replay line
`settings NAME` (read before the launch, like `realtime`), or
`FFX_SETTINGS=NAME` for any harness game (`Options::settings`), merges
`tools/sandbox/NAME.ini` over that file: each of its `key=value` lines
replaces the default's line in place, keys the default lacks are appended,
and its `#` lines are dropped too (a value with a `/` or ending in `.ini`
is a path from the repository instead). Keys 11-18 of the settings table
(`Anisotropic` to `HDAO`, `docs/formats/platform.md`) take the `Quality`
preset whatever the file says, so every such file says
`Quality=VQ_CUSTOM`; the default file's values of those keys are the
`VQ_LOW` preset, so only the keys the file names change. The files:
`hdao.ini` (`HDAO=High`), `msaa4.ini` (`MSAA=4`), `fxaa.ini`
(`PostAA=PAA_FXAA`, `UnSharpMask=On`), `smaa.ini` (`PAA_SMAA4`,
`UnSharpMask=On`), `shadow.ini` (`Shadow=3`), `texhigh.ini`
(`TextureQuality=TQ_HIGH`). The `settings-*` replays read the values back
(`readp 0x022fb504 0x30 0x1c`, `g_Settings` `+0x30..+0x4b`) and trace
them. Read back in the recordings: `Shadow` 3, `TextureQuality` 0 (high;
2 elsewhere), `MSAA` 4, `PostAA` 1 (FXAA) and 5 (SMAA4) with
`UnSharpMask` 1, `HDAO` 3, each as its file says. The harness writes the
file with LF line ends (the repository's file has none either; CRLF, the
platform census's open question 1, is untested). Editing
`TextureQuality` alone in `GameSetting.ini` changes nothing while
`Quality=VQ_LOW`: the preset gives index 2 (`TQ_LOW`) whatever the line
says, which is why draw-field captures with `TQ_MEDIUM` and `TQ_HIGH`
written there gave the same textures (2026-10-26); the references were
`TQ_LOW` as recorded.

`Game::launch` takes a ticket, waits until a slot is free (saying so on
stderr), holds that slot's lock while the game runs and frees it when the
`Game` is dropped; a process that dies frees its ticket and lock with it.
The oldest `N` waiters may take any free slot. Every slot holder also holds
`~/ffx-work/game-slot/lock` shared, and whoever wants the whole game (a
checkout from before the pool, `tools/run-game.sh` without `--instance`)
takes it exclusively: they wait for each other. `FFX_GAME_SLOTS=1` gives
back one game at a time.

`tools/run-game.sh --instance N` refuses to start when a game runs from the
same folder, or when someone else holds that slot. Without the harness it
refuses while any game outside the instances runs (or one with no path:
stuck while exiting), since both would want the real mutex.

From the shell:

```bash
cargo build --release -p ffx-harness --bin game-slot
target/release/game-slot status              # slots in use, queue
target/release/game-slot run -- <command>    # waits, runs it in a slot
```

`game-slot run` sets `FFX_GAME_SLOT_HELD=1` and `FFX_GAME_SLOT=<n>`; the
games the command launches then use slot `n`, one after the other (scripts
that want that source `tools/in-game-slot.sh`). `tools/replays/run-all.sh`
and `tools/game-tests.sh` no longer take one slot for everything: each
replay or test takes its own, so they run side by side (`run-all.sh` with
`FFX_REPLAY_SERIAL=1`, `game-tests.sh` inside `game-slot run`: one after
the other).

A test stopped mid-run leaves its game running; the next `Game::launch` in
that slot ends it with the harness's `quit` (only games that answer on the
slot's port: a game the user plays is never touched). A game that does not
answer (its main thread stuck, say in a `waitfor` that never matched before
its replay was killed) still held the instance folder, and every later
launch in that slot failed with "a game from this folder is running" (three
of the h3 agent's original-code launches on 2026-10-27, behind two stuck
probes of replay-flakes3). Since then `tools/run-game.sh`, when the slot is
held and a game from the instance folder is still there after its minute of
waiting, ends that game by its path (only the slot's holder starts games
from the folder) and goes on. A detached game
(`Game::detach`) outlives its slot. Run long game tests as background
commands: they wait for their turn and finish later.

Replays write their screenshots to `$OUT`, the trace's folder (the
scripts say `shot $OUT\field-walk-1.bmp`). `run-all.sh` gives each call
its own folder, `%TEMP%\ffx-snap\runs\<id>\<tag>\` (traces, screenshots,
each replay's output with the hook's faults), and keeps the recorded
originals where the comparisons read them, outside Temp (which Windows may
clean): `~/ffx-work/replay-shots-nrt/traces/<replay>-orig.trace`, `-orig2.trace`
and `~/ffx-work/replay-shots-nrt/orig`, `orig2` (`FFX_REPLAY_SHOTS`). It keeps
only the newest `KEEP_RUNS` (20) run folders, so `%TEMP%\ffx-snap` can be
deleted at any time.

Test games play their sound at 5% master volume (`FFX_TEST_VOLUME`,
0-100), set in each slot's own `GameSetting.ini`, never the user's.

Measured 2026-10-17 (16 threads; the host also ran other agents' builds,
so CPU is the whole machine's load, sampled every 2 s):

| Games side by side | Wall | Host CPU | `FFX.exe` memory | Free memory (min) |
|---|---|---|---|---|
| 1 | 26 s | 81 % | 0.6 GB | 9.4 GB |
| 2 | 24–25 s | 87–88 % | 1.0–1.1 GB | 8.4 GB |
| 3 | 33 s | 89 % | 1.6 GB | 7.1 GB |
| 4 | 27–40 s | 82–91 % | 1.9–2.4 GB | 6.0 GB |

One replay takes about 22 s alone. Three side by side take 33 s, four 33
to 40 s, but with four one of three runs lost a key press on the load
screen (a Flash screen, timed by the wall clock) and loaded the autosave
instead: hence 3 slots by default. `run-all.sh` took 52–100 s for its
replays one after the other and 24–36 s side by side (whole script with
the builds: 73–124 s against 45–61 s).

Side by side or not, the comparisons give the same results: every
difference seen, in 9 serial and parallel runs, was one known to come and
go in the game folder too: the pad word range (`0x00ccb170`) of
`field-walk` or `menu-browse` missing one frame's transition value (a
frame where only the previous pad word still holds the button), and a few
dozen pixels on the menu's animated cursor. They come from neither the
instance folders nor the pool; `run-all.sh` left the pad word out
(`replay-compare.py --ignore`) until 2026-10-24, when the trace moved to
the main thread's frame boundary and the release of a press to the same
boundary, and three original runs agreed on it; `shot-compare.py` allows
24 levels per channel. With those, three more runs (two side by side, one
serial) gave the same events everywhere; one side-by-side run still failed
on screenshots that follow the wall clock: the field's searchlight block
at y 120 (38 levels, as a serial run in the game folder once measured) and
5 pixels of the menu cursor. Games side by side run slower in real time,
so wall-clock animations drift a little further.

The cursor glow and battle-attack-1's idle pose in the lockstep replays
came from the frames before `lockstep on`, not from the wall clock
("Pinned state"). boot ran in real time then (lockstep and pinned since
2026-10-27). boot-3 (the opening) had 39 px, single pixels on model edges, in 1 of 25
Rust runs. The two original runs differ there by 35,000 px. Rerun such a
boot-3 failure rather than bisect it. Measured with
`~/ffx-work/pixel-regress/measure.sh` (`ORIGINAL=1` for the original
code).

## Two processes

From M5 stage 3 on the harness drives two programs: `FFX.exe` with the
hook (everything above) and `ffx-rust.exe` (`crates/ffx-host`,
`docs/host.md`), which runs the game without loading `FFX.exe`. A test
picks the program at launch; the commands, the slots, the sandbox and the
replay scripts are the same, so a replay can run once per program and the
comparisons (`replay-compare.py`, `shot-compare.py`, `drawdiff`) compare
the two runs as they compare two `FFX.exe` runs.

```bash
FFX_HARNESS_EXE=rust target/release/examples/replay <script> <trace>   # Options::rust
tools/run-game.sh --instance N --harness P --background --rust          # what Game::launch runs
FFX_HARNESS_EXE=rust FFX_REPLAY_SERIAL=1 tools/replays/run-all.sh [--extra]
```

`run-all.sh` with `FFX_HARNESS_EXE=rust` builds `ffx-rust.exe` once
(`tools/build-host.sh`, x86_64: the only build since 2026-10-31) instead of the hook, gives
each replay 3,600 s and each reply as long (`FFX_REPLAY_TIMEOUT`,
`FFX_HARNESS_REPLY_TIMEOUT` override them), keeps each run's
`ffx-rust.log` beside its output (`<replay>.ffx-rust.log`) and prints its
overlay call counts; `--record` is refused (only the original code
records).

The game fixes (`docs/fixes.md`) are off in the harness and in replays:
`ffx-rust.exe` under `FFX_HARNESS` or `--replay` is not a player's run, so
neither the shipped defaults nor the player's `settings.toml` apply, and a
fix never shows up as a replay difference. `run-all.sh` and
`scene-gate-capture.sh` also set `FFX_FIXES=none` themselves, so an
`FFX_FIXES` left in the shell does not leak in; `FFX_REPLAY_FIXES=<list>`
runs them with those fixes on purpose (to see what a fix changes). A test
that starts the harness by hand can set `FFX_FIXES` the same way.

- **Launch.** `Options::rust` (default from `FFX_HARNESS_EXE=rust`) adds
  `--rust` to `tools/run-game.sh`, which builds `ffx-rust.exe`
  (`tools/build-host.sh`), copies it into the slot's instance folder (its
  own file, never a hard link into the game folder) and starts it there
  instead of `FFX.exe`, its report in `ffx-rust.log` beside it. The game
  folder is the executable's folder. `--rust` refuses to start without
  `--background`. Everything else is as for `FFX.exe`: the slot's port,
  instance and lock, `end_orphan` (`quit` on the slot's port), the ready
  check (`stats`' `presents` above 0).
- **The server.** `ffx-host`'s `harness.rs` serves the protocol from
  inside `ffx-rust.exe` (a thread on `127.0.0.1:<FFX_HARNESS>`,
  `TCP_NODELAY`, one write a reply, as the hook's `serve`). It is a second
  implementation, not the hook's code: the hook's harness lives in
  `FFX.exe`'s process and patches its imports and functions, where
  `ffx-host` owns the imports and the device. What it serves:
  `ping`, `stats`, `frame`, `wait`, `waitfor`, `shotwhen`, `holdfor`,
  `lockstep`, `call`, `callnext`, `pin`, `loadsave`, `devsave` (with the
  archive reader under `debugLoadForViewer` in the table,
  `crates/ffx-host/src/devsave.rs`; "Developer saves"), `trace`, `events`,
  `read`, `readp`, `readabs`, `write`, `writep`, `keys`, `key`, `pad`,
  `press`, `shot`, `fresh start|stop` (the successful-present write
  counter, below), `gfxcapture`, `notes` (the run's notes so far, a failed
  game thread among them, listed as `events` lists), `stacks`
  (every game thread's emulated call stack on one line, threads apart by
  ` | `: first the clock's state, the render lock's owner, recursion and
  waiters and the loader's two request lists; then per thread its role
  (main, render, loader) or routine, the host entries it is inside,
  innermost first (the import, port or wrapper it waits in), and the
  return addresses on its game stack from there up, named from
  `symbols/ffx.sym` (`FFX_HOST_SYM`, else `symbols/ffx.sym` in the
  working directory, else `ffx.sym` beside the executable; pass
  `FFX_HOST_SYM` through `WSLENV` with `/p`); `running` marks a thread in
  emulated code, read from its last host entry; `crate::stacks`,
  2026-11-01, host-b9), `audiomark`
  (the marks file of the `FFX_AUDIO_WAV` capture, below), `quit` (and `calllog off`, the replay player's
  closing line). Every other command (`snapshot`, `fpucw`,
  the overlay and editor commands, `cursor`, `threads`)
  answers `err ... not served by ffx-rust yet`.
- **In-process replays.** `ffx-rust --replay FILE` runs a script inside
  the host at update boundaries. It
  accepts the command subset listed in `crates/ffx-host/src/replay.rs`,
  including `waitfor`, `press`, `wait`, `pin`, `audiomark`, and
  `key <scan-codes> <frames> [gap]`. Use `press` for PS2 buttons and `key`
  for the title, Flash and PC menus that read the raw keyboard state.
  Enter is `1c`, Esc is `01`, and Up/Down/Left/Right are
  `c8`/`d0`/`cb`/`cd`. Pass comma-separated hexadecimal bytes with an
  optional `0x` prefix for each code.

  ```text
  # Hold Enter for 3 updates and release it for 20.
  key 1c 3 20
  # Hold Down for 3 updates and release it for 3.
  key d0 3
  ```

  Timing follows game updates, so elapsed wall time can vary.

  | Part | Rule |
  |---|---|
  | Hold | Release the keys at the starting boundary plus `frames` |
  | Gap | Wait `gap` more updates before the next command. Defaults to `frames`. |
  | Zero gap | Allow one update with the keys released before the next command |

  The host adds replay keys to both real-device and headless DirectInput
  keyboard states, then clears them when the script finishes or fails.
- **Frames** (2026-10-29, host-pc2) are updates, as in the hook: frame `n`
  is the boundary after `n` updates, the entry of `FFXApplication_animate`,
  which `ffx-host`'s clock wraps (`docs/host.md`, "The clock"). There, on
  the main thread and after an in-process `--replay` script's turn, the
  trace samples, the jobs run (`call`, `wait`, `press`'s release,
  `waitfor`, `shotwhen`, `holdfor`, `loadsave`, `devsave`, `pin`) and lockstep holds
  until the script allows more updates; then the clock's loader, vsync
  and FMOD turns, the `callnext` calls and the update. The clock is always
  virtual and the frames always run back to back (fast mode); lockstep is
  the harness's, on `lockstep on` or `loadsave <save> lockstep`, as with
  the hook. `Phyre_PRendering_PRenderer_flip` is wrapped to label each
  flip with the update it shows, and `Renderer_PresentFlip` holds the
  flip of update `n` on the render thread (lockstep, or a `shotwhen`
  pending) until the main thread has left boundary `n`, taking the shots
  asked for meanwhile from the back buffer. The hold waits at most 60 s
  for the main thread to reach that boundary (the hook's 5 s; the
  emulator is slower). The `open <file>` events come from
  `Phyre_PSerialization_PStreamFileWin32_openFile`, wrapped, and
  `FFX_HARNESS_SEED` replaces `Rng_ClockSeed`, as in the hook. The cloth
  and middle-calc jobs (`Ch_Cloth_PerCharacter`, `Ch_CalcMiddle_Batch`,
  wrapped) run with the thread's `rand()` seeded from the character and
  the event frame, as the hook's seeded jobs (`stats`' `seeded_jobs`).
  In lockstep a cloth job waits until every flip queued before it has
  been presented (`stats`' `cloth_waits`; `docs/host.md` "The cloth
  race"), as in the hook; `FFX_HARNESS_CLOTH_ORDER=0` turns it off.
- **Input.** `keys`/`key` set the `DirectInput` keyboard's state that the
  layer's `GetDeviceState` returns. `pad`/`press` hold PS2 buttons through
  the clock's `Input_KeyHeld` wrapper, which answers for each held
  button's first keyboard binding, as the hook's does. The real keyboard,
  mouse and pads never reach the game (the layer has no real devices).
- **Timeouts.** ffx-rust's updates are emulated: `load direct` waits for
  the title for 120 s and 3000 updates, and `FFX_HARNESS_REPLY_TIMEOUT`
  (seconds, default 600) lets one command's reply (a long `waitfor`) take
  longer.
- **Background mode.** `FFX_HARNESS_BACKGROUND=1` reaches `ffx-rust.exe`
  as it reaches the hook. Its window imports are real on Windows
  (the Windows platform, `src/platform/windows.rs`): the window is made without `WS_VISIBLE`,
  `ShowWindow` shows it without activating it and drops it to the bottom
  of the window stack, `SetWindowPos` never raises or activates it,
  `SetCursorPos` and `ClipCursor` do nothing, and `GetCursorPos` reads a
  point far outside the window. Message boxes are logged and answered OK
  (the import's Rust side never shows one).
- **Sandbox and sound.** `FFX_HARNESS_HOME` is the game's Documents folder
  (`--documents`), made by `Game::launch` as for `FFX.exe`, with the
  sandbox's `GameSetting.ini` (`FFX_TEST_VOLUME` included). ffx-rust mixes
  FMOD's sound on its own mixer; its device output (WASAPI) stays off in
  harness games unless `FFX_RUST_AUDIO_OUT=1` (`docs/host.md`, "FMOD"), so
  nothing reaches the speakers.
- **Audio capture** (2026-11-11, wp4-audio). `FFX_AUDIO_WAV=<file>` (as
  for `FFX.exe`; `tools/run-game.sh` passes it with `/p`, else
  `--audio-wav`) writes the mixer's blocks to the WAV in FMOD's writer
  format (48 kHz stereo float, one 1,600-frame block per
  `EventSystem::update`, unbuffered, so `quit` loses nothing) and makes
  `<file>.marks` beside it with the hook's header and format line.
  `audiomark <name>` writes the hook's `mark <name> frame <n> sample <s>
  updates <u> free 0 late <l> turns <t>` line there (the sample clock is
  the blocks mixed x 1,600, what FMOD's `getDSPClock` gives after as many
  updates) and answers as the hook. FMOD's turns are the clock's (always
  on from the first boundary, `docs/host.md` "The clock"); a turn the
  boundary gives up on after 120 s counts as `late` and writes a `late
  frame <n>` line, which `tools/wav-compare.py` prints. So
  `FFX_HARNESS_EXE=rust tools/replays/run-all.sh --audio` compares
  ffx-rust's captures with the original's references as the hooked run
  does. An in-process `--replay` script's `audiomark` writes the same
  line (`--audio-wav`).
- **Screenshots.** `shot` reads the back buffer (a staging copy of the
  swap chain's buffer 0) of the update the main thread stands after, or a
  later one, into a 32-bit BMP; the reply says `update <n>`, as the hook's.
  With the null device (`--gfx-null`) there is nothing to read and `shot`
  fails.
- **Fresh presents.** `fresh start` arms a write-eligibility counter. Its
  reply gives the current host Present-call count and says the next boundary
  is ignored; the first later successful `S_OK`, non-test `Present` is the
  baseline, so writes before it are discarded. Each later successful
  `S_OK`, non-test `Present` closes a measured interval. `fresh stop` replies
  `ok fresh <eligible>/<total> presents; <commands> write-eligible
  commands; <ns> ns`: eligible counts intervals with at least one recognized
  command targeting the swap-chain back buffer, total counts all complete
  successful intervals, commands counts those eligible commands, and elapsed
  time runs from the baseline through the last complete interval. Stopping
  drops any incomplete interval. The counter recognizes draws, clears,
  updates, copies and resolves. It does not read pixels, prove pixel changes,
  observe scanout, or count shader UAV/compute and other uninstrumented writes.
  The result is a game-side submission rate; it does not establish monitor
  refresh or displayed FPS.

  For a wall-clock cadence probe, set `FFX_HOST_CLOCK=real` and leave
  lockstep off; fast or virtual-clock runs measure how quickly the host can
  process frames, not real-time cadence. To use wgpu without a window, set
  `FFX_HOST_PLATFORM=headless` and `FFX_HOST_GFX=wgpu`. The harness `notes`
  command reports the chosen adapter, backend and driver in its `gfx wgpu:`
  note; `FFX_HOST_WGPU_ADAPTER` can select an adapter by name substring.
- **Draw streams.** `gfxcapture <dir>` writes ffx-rust's recording so far
  (`capture.ffxgfx` from the first `Present`, `calls.txt`); the recording
  is kept only with `FFX_HOST_GFX_RECORD=1` (it grows by every frame's
  draws), else `gfxcapture` answers `err`. For the same
  frames of `FFX.exe`, `FFX_GFX_BOOT_CAPTURE="<dir> [hash] frames N"`
  (with `--gfx`) arms the hook's capture before the device exists, so it
  holds the frames from the first `Present` on; a script waits for it with
  `gfxcapture result`.
- **Scene-gate captures** (2026-11-12, wp4-audio). `gfxcapture <dir>
  [hash] [frames N] [now] [async]` and `gfxcapture result`, as the hook's
  (docs/drawdiff.md, "Scene gates"), when `ffx-rust.exe` runs with
  `FFX_HOST_GFX_CAPTURE=1` (`tools/scene-gate-capture.sh <replay> <run>
  rust` sets it; `crates/ffx-host/src/gfx/gate.rs`). The layer then keeps
  the views', shaders', layouts' and states' messages and every 2D
  texture's uploaded contents (no frames). Armed at boundary `f`, the
  capture takes the presents that show updates `f + 1` .. `f + N` and
  writes `capture.ffxgfx` with the objects those frames use declared as
  the hook's hash mode declares them (texture content hashes of the GPU's
  contents, read back through a staging copy as the hook does, static
  buffers' hashes, index buffers' bytes, the dynamic buffers' bytes at the
  window's start; region copies and resolves left out of the frames, as
  the hook's capture has only `CopyResource`), the `World` message (the last `.ebp` opened, the
  camera) and the frames, plus `frames.txt`. With `hash`: a partial
  `hashes.txt` (`frame`, `t` and `p backbuffer` lines: the layer reads the
  current colour and depth targets back when the game binds others, and the
  back buffer before the present; `tools/scene-gate.sh` compares them with
  `tools/compare-captures.py`, drawdiff the rest). A run without `hash` is
  compared by drawdiff alone. The present of the update the capture waits for is not
  held in lockstep: its frame is taken inside that present, and the
  script's `gfxcapture result` waits at that update's boundary.
- **How far it gets (2026-10-29, host-pc2).** The 64-bit build
  (x86_64, which `tools/run-game.sh --rust` installs) plays field-walk on PC2 with the same trace
  events as PC2's original recordings and screenshots within the limits
  (0.0 and 0.1), 226 s from launch (`docs/host.md`, "The 64-bit build on
  PC2"); since host-battle (2026-10-31) also the battle replays
  (battle-attack, -magic, -overdrive, -ifrit) and event-besaid with the
  original's trace events (`docs/host.md`, "The battle replays on PC2").
  The whole suite (2026-10-31, host-gate): every replay of the main and
  extra lists with the original's trace events, after the movie ports'
  host-pointer fixes (`docs/host.md`, "The stage 3 gate on PC2"). The i686
  build, which ended a few seconds past its third frame in an abort inside
  Unicorn's 32-bit translator, was dropped on 2026-10-31.
- **Ending it.** `quit` ends the process (`TerminateProcess`), after
  writing the Unicorn profile when `--profile` asked for one ("Unicorn
  coverage in ffx-rust", above).

### Saves round trip

M5 stage 5 (2026-11-12, wp11-saves): what `ffx-rust.exe` writes,
`FFX.exe` reads, and the other way round, byte for byte. menu-save shows
one program writing and loading its own save; this crosses them.

```bash
tools/saves-roundtrip.sh [--out DIR] [step...]   # the four games, then the comparison
tools/saves-roundtrip.sh --compare DIR           # the comparison alone
```

Four steps, each a game in a slot, in the background, in its own sandboxed
home `DIR/<step>/home` (default DIR `~/ffx-work/saves-roundtrip/<time>`):

| Step | Program | Replay | Home starts as |
|---|---|---|---|
| `write-orig` | `FFX.exe`, original code (`FFX_ROUNDTRIP_FFX=hooked`: with the replacements) | `saves-write.txt` | every test game's: the user's saves (or `FFX_SAVES_FROM`), `tools/sandbox/GameSetting.ini` |
| `write-rust` | `ffx-rust.exe` | `saves-write.txt` | the same |
| `read-orig` | `FFX.exe`, original code | `saves-read.txt` | `write-rust`'s home, verbatim |
| `read-rust` | `ffx-rust.exe` | `saves-read.txt` | `write-orig`'s home, verbatim |

- `tools/replays/saves-write.txt`: menu-save's first half (from `ffx_005`,
  Tidus's weapon to Brotherhood, the save sphere's Save, "New Save Data",
  Yes), then `VoiceVolume` 70 and `MusicVolume` 60 written into the
  settings object (`writep 0x022fb504 0x18`/`0x1c`, the words the Audio
  page's sliders store) and the PC menu opened and closed with Esc: its
  close calls `Settings_Save`. Neither key is one the harness rewrites.
- `tools/replays/saves-read.txt`: the settings object as `Settings_Load`
  read the writer's `GameSetting.ini`, then menu-save's second half (back
  to the title as a game over, Load, list entry 1: the writer's save, the
  newest manual one; Yes), the loaded block read (`read 0x0112ca90
  0x68c0`), the Equip screen (Brotherhood), the save sphere again ("New
  Save Data": the next free slot), the PC menu's System setting, Audio
  page (shot 5: Voice 70, Music 60), closed with Esc (`Settings_Save`
  writes what was read).
- Both read the settings object (`readp 0x022fb504 0 0x430`: the 24 values
  and the binding tables, not the Documents path at `+0x430`) and run in
  lockstep. Neither is in `run-all.sh`'s lists: a save list's dates are the
  files' times, and the reader needs the other program's run first.
- Harness options for it (`crates/ffx-harness/src/lib.rs`):
  `Options::home_from` makes the home a verbatim copy of another run's
  (times kept, settings not rewritten; refused unless the file keeps
  `Resolution=1280*720` and `ScreenMode=SM_WINDOW`, so a copied file can't
  open a full-screen window), `Options::home_seed` keeps a copy of the
  home as the game starts (`DIR/<step>/seed`), so the comparison sees
  what the game wrote: new files, changed ones, and ones written again
  with the same bytes (a newer modification time).
- `saves_roundtrip compare` (`crates/ffx-harness/examples/saves_roundtrip.rs`
  over `ffx_harness::saves`) writes `DIR/report.txt`: per step the files
  written (each save's header decoded, its CRC checked as
  `SaveDataCheckCrc` checks it); the writers against each other (the same
  files, each identical but the play time and the CRCs, the settings file
  byte for byte); each reader against the writer it read (its
  `GameSetting.ini` written back with the same bytes, its settings object
  the writer's, its new save the writer's but the play time, the CRCs and
  `saved_*`, block `+0xc0`: the reader saves from where its load put it,
  so the previous map and entrance there are its own, the same in both
  readers; every other byte strict; the block it loaded against the
  writer's save as a note); the readers
  against each other. What may differ and why: `docs/formats/save.md`,
  "What a game writes". Differences come out per field (`ply_saves[2]
  +0x1c`, `script variables (storage 0) block +0x300 (storage 0 +0x114)`).
  Exit 0 pass, 1 a check failed, 2 runs missing, 3 a run failed.
- Each step's replies, trace, screenshots (`saves-write-<n>.bmp`,
  `saves-read-<n>.bmp`) and, for `ffx-rust.exe`, its `ffx-rust.log` are in
  `DIR/<step>/`.

## Replays on Windows

The replay scripts (`tools/replays/run-all.sh`, `tools/scene-gate*.sh`,
`tools/run-game.sh`) also run natively from Git Bash, against Windows paths,
with no WSL:

```bash
. tools/windows-env.sh          # FFX_BASH, FFX_PYTHON, the wslpath shim (tools/windows/wslpath, cygpath)
export FFX_GAME_DIR='F:\Steam\steamapps\common\FINAL FANTASY FFX&FFX-2 HD Remaster'
export FFX_INSTANCES_DIR=/f/ffx-replays/instances   # on the game's drive: the instances are hard links
export FFX_HARNESS_DIR=... FFX_GAME_SLOT_DIR=...    # the harness's own folders (default ~/ffx-work/...)
export FFX_SNAP_DIR='A:\ffx-replays\snap'           # Windows form: run folders (default %TEMP%\ffx-snap)
export FFX_REPLAY_SHOTS=... FFX_REPLAY_SHOTS_EXTRA=... FFX_REPLAY_AUDIO=... FFX_CAPTURES=...  # the recordings
export FFX_NO_BUILD=1 FFX_HOOK_DLL=... FFX_HOST_EXE=... FFX_LAUNCH_EXE=... FFX_REPLAY_BIN=...  # prebuilt binaries
FFX_REPLAY_SERIAL=1 tools/replays/run-all.sh [--record] <replay>...
```

Every variable has the old WSL path as its default, so nothing changes
there. `ffx-harness` on Windows runs `run-game.sh` with `FFX_BASH`, takes the
Documents folder and `windows_path` from Windows directly (no `wslpath`), and
its game slots use the same file locks. The 32-bit `dinput8.dll` is built with
`cargo build --release --target i686-pc-windows-msvc -p ffx-dinput8` (add
`--no-default-features` for a hook without the Unicorn overlay runner, which
is enough for `original` recordings) and `ffx-launch.exe` and `ffx-rust.exe`
with the plain x86_64 MSVC target, so the paths above point into
`target/<triple>/release` or `target/release`. A game started from a script
opens its window on whatever desktop the script runs on: start the whole
script on a hidden desktop (`CreateDesktopW`, never switched to) when no
window may show.

## Battle kit

Opt-in commands that wait on the game's own state and drive a battle, so a
sweep gets into a fight, wins it and comes back to the field without a
person. They are in `crates/ffx-host/src/battlekit.rs`, as harness
commands (the TCP harness) and as lines of an in-process `--replay`
script. Nothing runs unless a command asks: a player's run never reads or
presses anything for them. They write no game memory; the only output is
the pad (`clock.buttons`, the PS2 mask `Input_KeyHeld` answers from).

| Command | Does |
|---|---|
| `waitstate <cond> [frames]` | until the condition holds, at most `frames` updates (default 3000) |
| `autobattle [turns=N] [start=F] [frames=F] [cmds=...]` | fights the battle (see below); one summary line |
| `encounter [frames=F] [seg=N]` | walks back and forth on the field until a random battle starts (default 6000 updates, a direction change every 90) |
| `loadsave <slot or path> [frames]`, `devsave <n> [frames]` | replay only: Start taps through the title, then the harness's load |
| `battle <field> <group> <formation>` | replay only: the request `screens::start_battle` writes (memory poke, no walking) |

`loadsave`/`devsave` in a replay differ from the harness's command of the
same name in what comes before the load: the TCP harness is driven by a
client that taps through the title itself (Start every 24 updates, 3 held;
30 updates of the title proper before the load), while a replay has no
client, so the script's step does the taps (`TAP_EVERY`, `TITLE_SETTLE`,
as the Rust client) and retries the load while the game answers "no save
data manager" or "no event runs". The load itself is `harness::load_save`.

Conditions: `battle`, `no-battle`, `battle-ended`, `win`, `escape`,
`gameover` (a battle was seen and phase 0 is back, with that end),
`map=<n>` (decimal or `0x`), `menu`, `no-menu`, `movie`, `no-movie`,
`window` (a character's command window is open) and `field` (the player
has control and nothing is on top: no battle, no menu, no movie, no jump
pending).

State read at each boundary (addresses in `symbols/ffx.sym`): the battle
phase `g_BtlStatus` `0x0112a8e0` (1 the battle proper, 2 and
`0x17..=0x21` the end, 0 none), the end kind `g_BtlEndKind`
`0x0112a8e3` (1 game over, 2 and 4 win, 3 and 5 escape; `g_BtlEndForced`
`0x0112c9f1` from `0x17` until the kind is known at `0x1d`), the map
`g_SaveData +0` `0x0112ca90`, control work 0 bit 1 `0x01325ba0`, the
jump request `0x0133084c`, the menu mask `g_TkMenuMainActiveMask`
`0x018408ec`, the movie player `g_FMVPlayerManager` `0x00cded3c` `+0x6d0`,
and the command window: `g_BtlWindowOpen` `0x023cc08c`, `g_BtlActionDepth`
`0x023cc092` and the window records `0x0133c950` (`0xf0` bytes a level;
kind `+2`, ids pointer `+0x20`, cursor `+0x42`, count `+0x44`).

### autobattle

Reads the command window, not timing. At each of the party's turns it
waits until the window has stood still for 8 updates, then moves the cursor
with the d-pad and presses Circle, one press (4 updates held, 10 of gap)
at a time. By default it chooses Attack (`0x3000`, found by its name) on the first target,
where the cursor starts. `cmds=` gives a command per turn (commas or
semicolons), then Attack once the list is used:

- a name, matched against the game's own names for the commands
  (`g_KernelCommand` `0x0112a92c`, command.bin, read as the menu does:
  exact, then prefix, then contained, case-insensitive; `_` is a space):
  `Bribe`, `Summon`, `Overdrive`;
- a level per `:` or a trailing row number, 1-based: `Summon 2` is
  Summon, then the second entry of its list;
- a raw id (`0x3000` is Attack, `0x3001` Item) or a row (`3`) for anything a name does not reach.

A command the window does not offer (no such name, or a Circle that does
nothing three times: no MP, a disabled entry) is given up for that turn:
it backs out with Cross and attacks. The summary counts these as
`fallbacks` and names the misses. After the end it taps Circle through the
text and the results until the field has control again for 3 updates (a
game over ends at the battle's end: there is no field). It gives up after
`turns=` turns (default 40, `result=giveup`), `frames=` updates in all
(default 30000) or `start=` updates without a battle (default 1800;
both `result=timeout`).

Only the top level is walked up and down. Inside a sub-menu a one-entry
move tries Left or Right first (the lists have two columns) and Down once
that leaves the cursor in place. Names exist for the party's commands
only (`id >> 12 == 3`); items, spells and aeons are chosen by row or id.

### The summary line

One line per `autobattle`, in the log (`FFX_HOST_NOTES` or not) and the
reply:

```
battlekit: summary battle=<field>/<group>/<formation> turns=<n> result=<win|escape|gameover|other|giveup|timeout|none> end_kind=<n> frames=<n> presses=<n> fallbacks=<n> misses=<a|b|-> map=<from>><to> field=<yes|no>
```

`battlekit::parse_summary` reads it back (`key=value`, no spaces in
values). `tools/battlekit/parse_summary.py` does the same for a sweep
runner: `python -I tools/battlekit/parse_summary.py LOG...` prints one
JSON object per log.

### Reaching a random battle

`encounter` holds Left, Right, Up and Down for 45 updates each, in that
order, while the player has control (it lets go in a message or a fade),
and ends on the first update with a battle phase or a request. It writes
no memory: the game's own step counter and `MsBattleEncountExe` start the
battle, as for a player. It ends with `err no battle in N updates` and the
steps taken where the map has none or the counter is not due (a save on a
map without random encounters; raise `frames=`).

The original has a route that needs no walking: `screens::start_battle`
(the Rust client's `battle <field> <group> <formation>`) writes the battle
request and starts it. That is a memory poke, so it does not exercise the
encounter table; use it only to test a specific group.

### In-process replay

`tools/replays/battlekit-field-battle.txt` is the proof: load a save,
wait for the field, walk to a battle, win it, wait for the field. Run
through `tools/battlekit/run.py`, which copies the save, starts a hidden
or headless run with `FFX_RUST_AUDIO_OUT=0` and prints the summary and the
settings file it used. The run's `GameSetting.ini` is always
`tools/sandbox/GameSetting.ini` (comment lines dropped), never the
player's: the key bindings decide which pad bit confirms (Circle confirms,
Cross cancels, as in every battle replay).

The proof replay starts its battle with `battle 10 0 8` (a memory poke, so
it does not exercise the encounter table). `tools/replays/battlekit-encounter.txt`
uses `encounter` instead.

`encounter` fails with `left map A (for B)` when the walk crosses into
another map (a jump request or a new map number) before a battle: a battle
there is the next map's event, not an encounter of this one. On the
save slot 1 tried here (map 389) the walk reaches map 367 after about 1260
updates and starts its scripted fight (battle 86/0/0, the boss at 1000 HP);
Attack works in it (`TOCheckBtlCommandUse`'s inputs for both characters:
HP above 0, `+0xdd4` 1, `+0xdcd` and `+0x6d8` 0, Attack's command bit
clear, extra MP `0x0133f106` 0), but one Attack a turn takes it down by
about 17 HP, so `autobattle` times out. Start `encounter` from a save
whose walk stays on a map with random encounters.

The kit logs each command window with its character's
`TOCheckBtlCommandUse` inputs and the HP of every actor in the battle
(`battlekit: window ...`, and `battlekit: stuck ...` when Circle does
nothing), so a command the game refuses shows which check refused it.

The earlier failure (`TOCheckBtlCommandUse(3, 0x3000)` negative after
`encounter`) is the game's own: slot 29 (map 18, Mi'ihen Highroad) walks into
Kimahri's Lancet lesson (battle 10/0/8), whose script turns his basic
commands off with `MsSetCommandUse` (actor `+0x690` word 0 = `0x3f`:
Attack, Item and the next four), so the original refuses Attack too.
`autobattle`'s default choice skips a command whose `+0x690` bit is set and
any entry Circle did nothing on this turn, and takes the first entry left
(Special, then Lancet). Proof: `tools/battlekit/run.py --save 29 --replay
tools/replays/battlekit-encounter.txt` walks into the battle at update 2146
and wins it in 4 turns, back on the field.

## Developer cheats

Harness commands (and in-process replay lines) that skip what a test
would otherwise play through: walking to a place, grinding a fight,
dying on purpose. The logic is `crates/ffx-cheat` over a small `Game`
trait (memory, a cdecl call, leaving the title); ffx-rust serves it
through `crates/ffx-host/src/cheat.rs` (harness command and replay line)
and the hook through `crates/ffx-hook/src/cheat.rs` (harness command, at
the next frame boundary on the main thread), so a replay's cheat lines
run the same on both. On the hook a warp from the title is refused
(`loadsave` or `devsave` first). Each goes through the game's own state
or code, so what follows is the game's: the map's load, the KO, the
battle's end and its rewards.

| Command | Does |
|---|---|
| `cheat warp <map> [entrance]` | `AtelSetEventJump2(map, entrance, 1)` with the control taken (`ffx_cheat::jump`); refused in battle |
| `cheat battle <field> <group> <formation>` | the battle now (`ffx_cheat::ask_battle`: `g_BtlFieldIndex`, `ResetEncountExe(1)`, `g_BtlExe` 1) |
| `cheat encounters off\|on\|x10` | `g_EncountMode` `0x00c421d8`: 0, 1, 2 (ten times the steps) |
| `cheat god [on\|off]` | the PC booster `g_BtlCheatPowerup` `0x012fb7cc`: party HP, MP and overdrive full at each turn |
| `cheat kill [enemies\|party\|<actor>]` | in battle: HP 0, then `MsDamageCheckDeath(i, j, 0, 0)` (`0x0078c740`) with the first living actor of the other side as `i` |
| `cheat onehit` | in battle: every living monster (`0x14..0x1c`) at 1 HP |
| `cheat hp <enemies\|party\|actor> <n\|full>` | in battle the actors' `+0x5d0`; out of battle (party only) the records' HP in `g_SaveData` (`+0x55cc + 0x94 k + 0x1c`) |
| `cheat pos <x> <y> <z>` | the player's worker there: `AtelSetPos3d(w, x, y, z, 1)` (`0x00870b20`), `w` = `AtelGetBasicWork(ctrl work 0 +0xa)`, ctrl work 0 current for the calls; refused in battle |
| `cheat req <worker> <entry> [level]` | queues a request for that entry of that worker in the current map's event script, as the script's `req` opcode does: `AtelRegistSignal(0xffff, worker, 0, level, entry)` (`0x0086e990`; level 1 when left out, at most 7), ctrl work 0 current for the call; runs a scripted event (a trigger's talk entry, a switch that enables a trigger) without walking to it; refused in battle |
| `cheat var <worker> <var> [index] [value]` | reads, and with `value` stores, element `index` of that worker's script variable, resolved as `AtelGetRealVarAdrs` and `AtelGetValueAdrs` do (`docs/formats/script.md`, "Variables": the descriptor at the block plus header `+0x14`, storage bits 25-27, type 28-31, offset 0-23; the index clamped to the length) |
| `cheat worker <n>` | a readout of that worker of the current map's script, ctrl work 0 current (`AtelGetBasicWork`, `0x0086a830`): its type (the header's first byte), flags `+0x34` and `+0x36`, level `+0x32`, entry `+0x2c` and request queue (`+0x80`: sender, level, state, kind per node) |
| `cheat give items\|gil\|members\|aeons\|abilities\|stats` | the developers' own fills, still in FFX.exe: `MsDebugFullItem` (every item 99), `MsDebugFullGill`, `MsDebugFullMember`, `MsDebugFullSummon`, `MsDebugFullCommand` (the booster's all abilities), `0x00784b00` (every record 99999 HP, 9999 MP) |
| `cheat gil <n>` | `MsSetGIL(n)` (`0x00785c20`) |
| `cheat apx100\|gilx100 [on\|off]` | the battle's debug bytes `0x0112a912` / `0x0112a913`: `MsGetItem` multiplies a monster's AP / gil by 100 |
| `cheat status` | map, entrance, position, gil, battle phase, the two cheat words, battlers' HP |

`kill` runs at a frame boundary, outside any action; a monster killed while
its own action plays may leave that action's motion running. Proof:
`tools/battlekit/run.py --save 29 --replay tools/replays/cheat-proof.txt`
(headless, `--gfx-null`, a copy of the save).

## Minigame coverage

Status of the minigame replays (lane `minigames`, 2026-12-03). Both
replays below were recorded twice against the original in the lane's own
run folders; ffx-rust matched both. They are on the extra list
(`run-all.sh --extra`), but nobody has recorded them into the shared
extra shot set yet: `run-all.sh --extra --record minigame-lightning
sphere-grid-save88` does that once per machine, and until then the
extra run prints "not recorded" for them. `sphere-grid-save88` is on the
list only where `FFX_SAVES_FROM` holds `FINAL FANTASY X/ffx_005` (a copy
of the player's save 88, never committed); `minigame-lightning` needs
only developer save 51.

- `tools/replays/minigame-lightning.txt`: lightning dodging on the Thunder
  Plains from developer save 51 (`kami0000`). After a short walk the party
  stands still; `g_SaveData + 0x3fc` (`0x0112ce8c`, u16) steps when a bolt
  comes down, and Circle on the next frame dodges it (`+0x3fe` counts the
  dodge some frames later). The script waits for bolts 6, 8, 10 and 12
  and presses Circle there: four dodges (`+0x3fe` 1 to 5), no encounter
  (`0x0112a8e0` stays 0). Two findings from probe runs, the same in the
  original and in ffx-rust: Circle 6 to 40 frames before the step, or
  tapped every 6 frames, dodges nothing; Circle at the bolt right after a
  dodged one stopped the bolts (no step for 900 frames; cause not
  traced), and after bolt 13 none came for 900 frames either. The
  replay is deliberately limited to bolts 6 to 12 because of that
  unexplained stop. Result: trace events the same (6 ranges, original,
  second original and ffx-rust), 4 of 4 shots 0 pixels apart. The
  comparison reads the sequence of distinct values in each traced range,
  so it would not show a small drift in when a bolt comes down.
- `tools/replays/sphere-grid-save88.txt`: the Sphere Grid menu (not a
  minigame) on save slot 5 holding a byte-for-byte copy of the player's
  save 88 (`FFX_SAVES_FROM` must hold it as `ffx_005`; "Sandbox
  settings"). The Power Sphere press on Rikku's grid is refused, the item
  counts stay, Move to the Strength node changes the party record (S.Lv 2
  to 1). The original refuses the Power Sphere the same way: trace events
  the same (6 ranges), 10 of 10 shots 0 pixels apart between the two
  originals and ffx-rust. The refusal is the game's (no node beside
  Rikku's active ones can take a Power Sphere), not a port bug. Loading
  slot 88 directly (`load direct 88`) did not boot the original in three
  earlier tries; the cause was not established.
- `tools/replays/minigame-blitzball.txt`: a league match against the
  Guado Glories on save slot 29 (Mi'ihen Highroad; on the extra list only
  where `FFX_SAVES_FROM` holds `ffx_029`). The story path does not reach
  a match: devsave 24 (map 72, story 427, pre-match cutscene) and devsave
  28 (map 72, story 518, locker room) stop in the building, and one
  original survey stayed in the locker room through 48 Circle presses. So
  the replay jumps with `cheat warp 347 0` (map 347 is `bltz0200`, the
  pitch; Remiem's save sphere jumps there too, lmyt0000 worker 27, "Play
  blitzball"). The menu path, found by screenshot probes on the original:
  ten Circles (League, the round-1 match, Assign Positions for six
  players, "Proceed? Yes"); Set Techs opens with the cursor on Tidus, and
  Up wraps it to Done; Set Mark the same way (Up, Circle); one Circle
  answers the Positions "Proceed?"; the Blitzoff follows. The first half
  then runs by itself until the clock stops at 00:47 on a Breakthrough
  menu (Botta holds the ball); the replay answers No Break. Result
  (2026-12-08, two originals and ffx-rust): trace events the same (3
  ranges), 5 of 5 shots 0 pixels apart. The chocobo icon at the bottom
  right of the Blitzoff shot (3) is masked as on event-agency's maps
  (342 pixels against ffx-rust before the mask, the two originals the
  same). ffx-rust's shots keep the back buffer's alpha (the original
  writes 255); `tools/shot-compare.py` compares RGB only, so a viewer
  that shows alpha paints ffx-rust's shots washed out.
- `tools/replays/minigame-remiem-finish.txt`: the Remiem Temple chocobo
  race's finish on developer save 84 (map 290, `lmyt0000`, scenario 2400),
  through `cheat req 102 2`: worker 102 is the finish line (a line
  trigger), and its entry 2 plays "YOU WIN!", the prize ("Obtained Cloudy
  Mirror!" on this save) with its description, gives the control back and
  re-arms the start (worker 41 entry 16 requests worker 70 entry 9).
  Result (2026-12-08, two originals and ffx-rust): trace events the same
  (2 ranges), 4 of 4 shots 0 pixels apart.
- `tools/replays/minigame-remiem-race.txt`: the Remiem race itself, on
  the same save. Worker 70 is the start's talk trigger at (792.4, -31.56,
  48.9) (box 20, 20, 5). Walking into its box queues its touch entry (5)
  at level 3, which holds that level while the player stands there (a
  type 3 trigger talks at entry 2, level 7, and touches at entry 5, level
  3: `docs/formats/script.md`, "Trigger entries"), so requests at level 3
  or below wait behind it; that is why Circle, `cheat req 70 9` and
  `cheat req 70 2 3` did nothing on either side (`cheat worker 70` on ffx-rust: flags
  `0x0dde`, level 3 running entry 5). The replay activates it
  (`cheat req 70 9 4`) and asks for the talk at its own level
  (`cheat req 70 2 7`). Bit 0 of its byte variable 8 (save data
  `0x0112d717`) picks the branch: clear, a close-up of the gate; set, the
  "Ride! / Don't ride. / How do I race?" prompt. The replay sets it
  (`cheat var 70 8 0 1`), answers Ride!, and leaves the pad alone: the
  start scene, the race with its timer, its end by itself and the field
  again. Workers 42-61 are the checkpoints. Result (2026-12-08, two
  originals and ffx-rust): trace events the same (3 ranges), 7 of 7 shots
  0 pixels apart.
- `tools/replays/minigame-belgemine.txt`: Belgemine's aeon battle in the
  Remiem Temple hall, on the same save. `cheat warp 308 0` enters the hall
  (`lmyt0100`); worker 16 is Belgemine, and `cheat req 16 2 7` asks for
  her talk entry: her lines, the party swapped out for Yuna alone
  (`SetBattleEndStatus` 769, `BtlLabelExe` `0x1be0000`) and the battle.
  The replay waits for command input (`0x023cc08c` = 2), then opens
  Summon (Valefor, Ifrit, Ixion). These battles allow Summon only.
  Valefor cannot be summoned here: actor 8 is unable to act
  (`MsChrUnableToAct_0079a080` 1), so `TOCheckBtlCommandUse(1, 8)`
  gives -1 and the confirm is refused (click 3) on either side; the
  aeon ids 9..0x11 give 0xff. The replay moves down to Ifrit and
  confirms; shot 4 is Ifrit out with its commands (Attack, Meteor
  Strike, Blk Magic). Found with replay `call` lines on the open list
  (2026-12-08). The shatter into the battle is not shot: that frame
  differed by 425,459 pixels between two originals (wall clock).
  Result (2026-12-08, two originals and ffx-rust): trace events the
  same (2 ranges), 4 of 4 shots 0 pixels apart.
- `tools/replays/minigame-butterfly.txt`: the butterfly hunt in Macalania
  Woods from developer save 80 (`mcfr1100`, scenario 2300). `cheat warp
  241 1` goes to `mcfr0100`, where the hunt is open: walking into the
  rainbow butterfly (worker 19) starts the timer, with no script request
  or flag forced (`cheat pos` only shortens the walk). The replay catches
  two blue butterflies (workers 20 and 23; the map's byte v27 reaches 2),
  then walks into a red one (at worker 25), which starts a battle, and
  shoots its command menu. The trace starts after the arrival: the
  hunt-byte pointer reads unrelated heap on other maps. The shatter into
  the battle is not shot. Result (2026-12-08, two originals and ffx-rust,
  two runs in a row): trace events the same (4 ranges), 4 of 4 shots 0
  pixels apart.
- Difference found, not fixed: the chocobo icon in the bottom-right
  corner of `mcfr0100` (shown for about 200 frames after arriving) is
  drawn sharper by ffx-rust than by either original: 315 pixels in
  x 1228..1262, y 663..701, the same in four runs, 0 between the
  originals. Cause not traced. The replay takes shot 1 after the icon
  has gone.
- GAP chocobo training: developer saves 82 and 85 start at the Calm Lands
  agency (map 223, entrance 4, scenario 2400); the trainer was not
  reached. Save 81 is map 329 (scenario 2385). Monster Arena
  (devsave 83, map 307) and cactuar (63, 64): not run.

The Windows-native paths in `ffx-harness` (`launcher_command`,
`windows_path`, the Documents folder) are covered by unit tests only
(`cargo test -p ffx-harness --lib`); no original-game run went through them
in this lane's last round, only the Rust side of the replay above.

## Story tour

`story-tour-a1`, `-a2`, `-b`, `-c` and `-d` (in `run-all.sh --extra`) load
all 110 developer saves, one after another in five runs, each from the field
with `devsave N lockstep`, and take a screenshot 60 updates after the map's
field-ready flag (0x01325d94). They trace the map words and ctrl work 0's
first word. Part a1 holds saves 1 to 6, a2 saves 7 to 28, b 29 to 56, c 57 to
83 and d 84 to 110.

The split after save 6: the original (`FFX.exe` with or without the hook)
stops with an access violation when save 7 loads over save 6's Besaid scene.
TkUpdateEventJump → TkInitScene → AtelEventRemove → MsEventEffectFree
(0x00788b90) frees a stale event effect through user_aligned_free (0x006fb6c0);
the fault is at FFX.exe+0x2fb6ef. ffx-rust.exe survives it. Part a2 starts
save 7 from the title.

First comparison (2026-12-08; runs r1, o1 and o2 in
`cheat-orig/runs/tours`):

- The traces are equal in all five parts.
- 88 of the 110 shots are equal pixel for pixel. In a2 and b, nine shots
  differ between the two original runs by 92 % or more (BLIND); ffx-rust.exe
  matches one of them exactly.
- Within noise: b-44 and c-76 differ by one pixel, and b-55 differs by
  1,496 pixels where the two originals differ by 18,416.
- 19 shots differ where the two originals agree: a1-2 and a1-4 (Baaj
  temple, saves 2 and 4), and in part d saves 86, 88, 89, 90, 91, 92, 95,
  96, 97, 98, 102, 103, 104, 105, 107, 108 and 109.

What differs is what moves over time: the fog of Baaj (`bjyt04`, saves 2
and 4) is thinner, the airship's clouds (save 108) are lighter, the sky
scrolls elsewhere (102), and Zanarkand's pyreflies (96) are in other
places. Save 2 loaded from the title (`probe-fog-direct`) shows it too, so
it does not come from chaining the saves. ffx-rust.exe's frames equal those
of the original with every hook installed (`hooks` mode, 0 pixels), and both
differ from the original without hooks: the cause is a ported function.

Two causes, both fixed:

- The Ch_ReadSync port (0x0082a5e0) called the read wait at 0x0076c490
  without the caller's mode, so the wait read a stray stack word and could
  run the whole read loop where the original only asks whether a read is
  pending. Loads ended at other updates (17e80c40e; parity test
  `round7_matches_the_original`). That fixed part a1, hooks and ffx-rust.exe
  alike.
- ffx-rust.exe's loader-turn rule (`loader_wait`, `crates/ffx-host/src/clock.rs`)
  freed the loader as soon as the main thread entered a read loop, where the
  hook frees it only after 100 ms in one update and then for the rest of that
  update. Part d's loads ended a few updates early (557d535ff).

Second comparison (2026-12-08, ffx-rust.exe with both fixes): parts a1, a2,
b and c, 83 of 83 shots equal, traces equal. Part d: 27 of 27 in three runs
on an idle machine, 12 of 27 in one run while other replays loaded the
machine. The 100 ms rule is wall-clock time, as in the hook, so a loaded
machine can still move a load by an update.

Third cause (2026-12-09): the loader's work outside the render lock.
`loader_turn` runs the loader at the boundary while its request lists
(`g_AsyncLoadManager` `+0x20`, `+0x2c`) are not empty, and `loader_wait`
held it back only at its takes of the render lock. Between takes the
thread swapped its lists (under the manager's mutex `+0x10`) and ran the
requests that take no lock (the cluster reads, which ffx-rust.exe does on
the calling thread at once, and the registered tasks) on host time. So the
boundary that found the lists empty, and the update that saw a load done,
moved with the machine's load. Shots 85 and 86 came at updates 435 to 438
and 610 to 615 across runs. ffx-rust.exe's loader now also waits for its
turn when it takes the manager's mutex (`clock::before_wait`, from
`WaitForSingleObject`), with the same stall rule. Part d with 3 ffx-rust.exe
at once, twice: 27 of 27 equal in all 6 runs, traces equal. Save 86's load
(shot 85 to shot 86) took 177 updates in every run (175 to 177 before). The
update of shot 85 still varies (435 to 438) without changing a shot: the
loads before it end at the 100 ms rule's wall time.

An earlier reading of these shots saw opaque white fog, sprites and
minimaps. That was the shots, not the game: ffx-rust.exe wrote the back
buffer's alpha byte into its BMPs, which image viewers show as
transparency. The shot writer now writes alpha 255 (`harness.rs`, `bmp`);
the comparison never read alpha, so its counts above stand.

## Tests

`crates/ffx-harness` launches the game (`Game::launch`, background mode)
and wraps the commands; a launched game is ended when the `Game` is
dropped, so a failing test does not leave it running. The game tests are
ignored by default because they open a window on the Windows desktop.
Starting and loading cost more than the checks, so each test shares one
launch between several checks; the tests run side by side, each in its own
slot, and `tools/game-tests.sh` runs only the
tests the changed files concern (since the merge base with `origin/main`,
plus uncommitted and untracked files):

```bash
tools/game-tests.sh --list     # which tests, and the file that selected each
tools/game-tests.sh            # run them
tools/game-tests.sh --all      # all five
tools/game-tests.sh HEAD~3     # compare with another commit
```

| Test | Checks | Selected by changes to |
|---|---|---|
| `start_up_input_and_kernel_mod` | the keyboard is read without focus; a mod's `item.bin` (Potion power 77) is what `g_KernelItem` points at, not a later mod's switched off by `mod.toml`; New Game to the Sphere Grid choice, where Down moves the cursor and the pad word holds exactly Circle | `ffx-kernel`, `ffx-text` |
| `first_scene_with_script_model_and_motion_mods` | into `znkd0600` with four mods: the event script grown by `pushimm 0x1234; popv v1` (its byte global at `0xa3c` reads `0x34`), its English dialogue with a changed first line (the game's message table, `*(*0x01326b28 + 0x34)`, holds the mod's bytes), Tidus's model 30 % wider with a segment doubled and a new segment (new skeleton matrix, new material on Yuna's texture, his asset list naming it), his motions turned; all read from the mod, the scene runs 10 s | `ffx-script`, `ffx-text`, `ffx-phyre`, `ffx-motion` |
| `save_and_battle_with_monster_and_formation_mods` | slot 1 of the sandboxed saves with three mods: the encounter table's salvage ship group (rate 61, weights 3 and 1) is what the game holds once the map is entered (current weights copied into the high nibbles); a battle started directly (field 3, `cdsp00_00`) has the modded formation's monsters (m068, m070, m070), and m068 the mod's 12345 HP; Tidus's and Rikku's worn weapon and armor (kernel equipment layout) give their actors' formula, power and crit bonus; the user's own settings and saves are byte for byte unchanged | `ffx-monster`, `ffx-battle`, `ffx-kernel` |
| `random_generators_repeat_with_a_seed` | three save loads: seed 1 twice gives identical generators, seed 2 others | — |
| `magic_file_load_paced_like_the_original` | Valefor's magic file loads in as many frames on the original code as with the Rust replacements, frames slowed to 250 ms ("Load pacing") | — |

Changes to the hook, the harness, `ffx-core`, `ffx-vbf`, the launcher or
the workspace select all five; other changes (docs, the CLI, symbols)
none.

Screens are recognised by mean colours of fixed rectangles; a failing
check saves its screenshot to `~/ffx-work/harness/`.

### Save slot 5 stand-in (2026-12-02)

The replays that start from "save slot 5" (story 1470, Thunder Plains travel
agency) cannot find the developers' file. A user save on the same map works
for the position-independent ones: a copy of a save whose game block starts at
map 263 (`0x107`) with the last save sphere at map 263, entrance 2. The copy
is byte-identical for the original and the port (never committed). To install it: make a folder with the
sandbox's layout, `<dir>/FINAL FANTASY X/ffx_000`, `ffx_001`, ... (the
user's saves folder, copied), put the stand-in at `<dir>/FINAL FANTASY X/ffx_005`
(save slot 5, which the replays' `load direct 5` reads) and set
`FFX_SAVES_FROM=<dir>` (a WSL path; Git Bash on Windows takes its own form,
docs/harness.md "Replays on Windows"). The harness copies from there into
each test game's sandbox, so the original and the port read the same bytes
and the user's real saves are never touched.
`tools/save-patch.py SRC DST --set BLOCKOFF=HEXBYTES` makes a PC-format variant
(0x6900 bytes) and recomputes both CRCs (TkCRC, CRC-16 poly 0x1021, init
0xffff, over 0x64b8 bytes from file `+0x40` with the word at `+0x64f4`
zeroed; stored as a u16 at header `+0x1a` and at `+0x64f4`);
`save-patch.py --self-check` and the unit test
`the_crc_matches_save_patch_py` (`ffx-harness`, `saves.rs`) pin the script's
CRC to the harness's on one synthetic buffer.
With such a stand-in the story is 1315, not 1470, and the leader differs. The
Ifrit summon's magic ID reads `0x130` (the port loads `magic_0304.dll`)
where the developers' save reads `0x254` (`magic_0596`); the reason is not
established, and `battle-ifrit-s5.txt` waits for the value the original
gives (shots 2 to 4 show the Ifrit list entry and Ifrit's name plate, and
two original runs and the port agree on it). Results on the stand-in
(two runs of the original, one of the port): `battle-ifrit-s5` shots
2 to 4 and `settings-shadow` shots 1 to 4 are 0 px apart between all runs; shot 1
of `battle-ifrit-s5` differs by 220 px between the two original runs (rain)
and 0 px between the first original and the port; the traces
(`replay-compare.py --also`) have the same events.
`event-agency` and `menu-shop` need the developers' spawn and
leader and stay unrun on a stand-in.

`battle-overdrive-s5.txt` and `draw-fx-overdrive-s5.txt` are the stand-in's
versions of `battle-overdrive.txt` and `draw-fx-overdrive.txt`: Valefor's entry
reads magic ID `0x94` there (the developers' save: `0x253`), the effects'
exact-frame end timings (282 and 258 frames, which belong to the developers'
effect files) are replaced by a wait for the ID to read `-1`, and Energy
Blast's ID is not waited for. Two original runs and one run of the port (rc6)
agree: 14 trace ranges with the same events, shots 1 to 9 0 px apart (shot 1:
6 px at 1 level). These replays are save-specific: they read the stand-in's ids and need the stand-in at
slot 5 (each says so in its first line). `event-agency`, `menu-shop`, `saves-read` and
`saves-write` were not run on the stand-in, so their parity is open. `event-agency` and `menu-shop` stay unrun on the stand-in: from
its spawn (map `0x107`, entrance 2) Tidus reaches the corridor door but the
door's event never gives control back (`0x01325ba0` bit 1 stays clear for 1,500
frames), so the walk to the plains and the counter cannot be scripted from it.
