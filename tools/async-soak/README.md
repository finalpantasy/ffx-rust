# Async back end soak

Repeated map loads with the game on a hidden desktop, to see whether the frame
rate or the memory drifts (`FFX_HOST_ASYNC_BACKEND` on or off; on is the
default since rc6.5). Nothing shows
on the monitor, no real mouse or keyboard is used, no sound is played, and the
game works on a copy of the settings and saves folder.

Needs the workspace's `slot.py` (every run goes through its queue), the
`bench/winpresent/run_windowed.py` and `bench/run_case.py` helpers it imports,
and a stage folder (the packaged game: `ffx-rust.exe`, `play-vulkan.cmd`,
`play-dx12.cmd`, `mods`, `tools`) with the exe to test copied over `ffx-rust.exe`.

```sh
export ASYNCSOAK_STAGE=<stage folder> FFX_RUST_AUDIO_OUT=0 WS=<workspace folder>
# run.sh TAG BACKEND(vulkan|dx12) ASYNC(0|1|-) soak:SECONDS SAVESLOT [--env NAME=VALUE ...]
# ASYNC 1 sets FFX_HOST_ASYNC_BACKEND=1, 0 sets it to 0, - leaves it unset (the default: on)
sh tools/async-soak/run.sh vk-async vulkan 1 soak:690 29     # about 9 minutes
sh tools/async-soak/run.sh vk-sync  vulkan 0 soak:690 29
python -I tools/async-soak/fpscheck.py vk-async vk-sync      # one line for each run
python -I tools/async-soak/sum.py vk-async                   # every cycle
```

- Paths: `WS` (the workspace: `slot.py`, `bench/`), `ASYNCSOAK_STAGE`
  (default `$WS/asyncsoak-stage`) and `RUNS` are read from the environment by
  `run.sh`, `soak_run.py`, `fpscheck.py` and `sum.py`; unset, `WS` is
  `A:/dev/ffx-rust-claude` (the workspace the soaks ran in).
- Output goes to `$RUNS` (default `$WS/asyncfix-runs`): `TAG/result.json`
  (`soak_partial.json` when the slot cut the run off), `TAG/run.log`,
  `TAG.slotlog`. `QUIET=1` holds every slot for the run.
- A cycle (about 25 s): `loadsave` of the next save (slots 29, 3, 35, 20 in
  turn, `SOAK_SLOTS` changes them), 14 s of random d-pad presses, a 4 s
  `frametime` window (waits, tallies, `stacks`). Cycles start until 210 s
  before the end of `soak:SECONDS`; the slot allows 600 s with the boot, so
  `soak:690` is the longest that finishes.
- A second harness connection polls `stats` every 100 ms (a stall is no flip
  for over 1 s) and every 10 s notes the process's private bytes, the GPU's
  used memory and the five busiest threads' CPU time (`cpu` in the result).
- `SOAK_SAMPLE=1` with `--env FFX_HOST_SAMPLE=<prefix>` also writes the host
  sampler's tables for each cycle.
- The GPU is shared: a run beside another process that keeps it busy (a
  browser, another game) slows its presents and the stage's read-backs by 30 to
  100 ms each, with or without the render worker. Read `nvidia-smi` first.
- `SOAK_INPUT` picks what the 14 s of input do: `random` (the default: a
  random d-pad walk, a Circle press 3 times in 10) or `nocircle` (the same
  walk with no Circle: every save of the script stands beside a save sphere,
  so a Circle press sooner or later opens the save screen, a full-screen 4K
  Flash movie that costs 640 MB and half the frame rate for as long as it is
  open; that is what made the earlier soaks "collapse", `docs/host.md`, "A
  full-screen movie costs a 4K stage"). `SOAK_SEED=N` seeds the walk, so a
  sync and an async run press the same buttons.
- A fixed 4K menu needs no input mode: the phases `cmd:key_01_4_10` (Esc),
  `cmd:wait_60`, `pace:10`, `ft:4` open the PC menu and measure it
  (`docs/host.md`, "A fixed way into a 4K menu").
- `FFX_HOST_SWF_TRACE=1` with `--env FFX_HOST_NOTES=1` puts the stage's
  players and device memory, and the process's private bytes, in `run.log`
  (`iggy-trace` and `gfx-trace` lines): look at them to see which movie was
  open when the frame rate or the memory changed.
- `cargo run --release -p ffx-swf --example stage-bench -- saveload_jp 3840
  2160 120 6 [--reuse]`: one stage's cost per frame at a display size, with
  no game and no soak.
