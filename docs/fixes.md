# Game fixes

ffx-rust corrects defects of the original game. Each fix is a flag a port
reads (`ffx_bridge::fixes`), set once at start by the host
(`ffx_host::fixes`) from the `ffx-rust.fixes` settings. **In a player's run
every fix is on by default** (owner, 2026-11-30). Anywhere the original's
behavior is the point (unit and oracle tests of a port, the harness,
benchmarks, replays and their gates) the fixes are off.

## For players

The folder `mods/ffx-rust.fixes/` (beside `ffx-rust`) has no code. The
launcher and the F8 window list it as "Game fixes" with one switch per fix.
Every fix needs a new game to change (`# @restart`: the F8 window says
"from your next game"). The values are in `settings.toml` under the
settings folder (`mods/ffx-rust.fixes/settings.toml`, beside
`GameSetting.ini`); a newer ffx-rust replaces only `settings.default.toml`.

The fixes work in stock mode (`FFX_NO_MODS=1`) and with an exact `FFX_MODS`
list too: the loader reads the settings file whatever mods run, and the
`enabled` switch of the folder in `mods.toml` has no effect on them. The
defaults are built into the program, so a package without the folder still
gets them on.

### `FFX_FIXES`

An environment variable that wins over the file, in every kind of run:

| Value | Fixes on |
| --- | --- |
| unset | a player's run: the defaults (all on), then the file; the harness and replays: none |
| `none` | none |
| `all` | every fix |
| `a,b` | exactly these |
| `-a,-b` | the run's fixes as they would be, minus these (a player's run: defaults and file; the harness: the defaults) |
| `@path` | the list in the file (comma or line separated) |

Entries are read in order: `id` turns a fix on, `-id` off, `none` all off,
`all` all on (`all,-dpi-aware`); `-all` is `none`. A list of only `-id` entries starts from
the run's fixes, any other list from none. Case does not matter. An unknown
id warns and is skipped. `all` includes fixes added later; scripts that
must not change under a new version should list ids.

A value in the file that is not `true` or `false` counts as the default
(on) with a warning; keys the file has beyond the fixes are ignored. The
start logs one note, `fixes on: a, b` (`FFX_HOST_NOTES=1` prints notes).

A player's run is the predicate `mods` use: `(player || launcher defaults)
&& !harness && no replay` (`crates/ffx-host/src/bin/ffx-rust.rs`).

## The table

One row per fix: id, symptom, function and address (`symbols/ffx.sym`),
what the port changes, source, tests. Status `pending`: declared in the
registry, the implementer's work not landed.

| Id | Symptom | Function, address | Change | Source | Tests | Status |
| --- | --- | --- | --- | --- | --- | --- |
| `farplane-video` | The Farplane's background movie never plays on PC | `Native_b00a_MovieStartPicture` `0x0076eb80` (`native_chr::native_b00a`, inner `movie_start_with`) | The original takes `je` at `0x0076ebb4` when `graphicInitFMVPlayer` returns 0 (the player is set up), skipping `graphicPlayVideo(0)`, `g_WaitFramesByTime`, `g_MovieDone` and `g_MoviePictureOn`. On: 0 starts the movie and a nonzero result skips it. Off: the original's inverted check | docs/formats/platform.md (the `0x0076ebb4` branch); ffx-demaster and Nexus mod 355 patch the branch to `90 90` | `movie_start_keeps_the_inverted_check` (off), `movie_start_fixed_plays_on_success` (on); headless game run at the Farplane, below | landed |
| `battle-over-16-hits` | An action with more than 16 hits on one target writes past the 16-entry damage results block (docs/formats/battle.md, "Known original bug") | `MsCalcDamage` `0x00789740` (`ffx_battle::damage::bridge::ms_calc_damage`) | The hit count is clamped at entry to 16 minus the results already in the block, so the loop and the count write stay within 16; the first 16 results are the original's | docs/formats/battle.md; FFX.exe `0x00789740` | `hits_to_append_caps_at_16_results` | landed |
| `rumble-graded` | Rumble strength wraps instead of grading: the game keeps the low word of the 0..255 strength byte times 65535.0 (the double at `0x00b170d8`), so 1 gives 0xffff and 255 gives 0xff01 | `PadXInput_Update` `0x0062dba0` (`ffx_pother_b::m5p_framework_input_left2::xinput_pad_update`) | The product is divided by 255 first (byte times 257), so 0..255 maps onto 0..65535 in order and 255 is full motor speed | the original machine code and the constant in FFX.exe | `motor_word_original_wraps`, `motor_word_fixed_is_graded` | landed |
| `dpi-aware` | The window has the wrong pixel size on a scaled display: without DPI awareness Windows scales the window, so 3840x2160 on a 150% display gives a smaller window | host (window), no port | The process is per-monitor DPI aware (V2), so the window has the pixel size the settings ask for; `FFX_HOST_DPI_AWARE=0` or `1` still wins when set | crates/ffx-host/src/platform/windows.rs `dpi_awareness` | `dpi_awareness_is_opt_in_without_the_fix`, `dpi_awareness_is_on_with_the_fix_unless_the_variable_says_0` | landed |
| `keep-display-awake` | The system and display can sleep during play: the host's `SetThreadExecutionState` stand-in answered 1 and ignored the flags | host (imports), no port | The game's flags (as `PApplication_Startup` `0x00629a40` passes them, docs/formats/platform.md) go to the real `SetThreadExecutionState` on Windows, and the state is cleared at `ExitProcess`; not forwarded under `FFX_HARNESS` | crates/ffx-host/src/imports.rs `set_thread_execution_state` | `execution_state_is_not_forwarded_without_the_fix`, `execution_state_is_forwarded_with_the_fix_except_in_the_harness` | landed |

### Evidence: `farplane-video` (2026-12-01)

A headless run of `ffx-rust` (null gfx and wgpu offscreen, `FFX_HOST_PLATFORM=headless`,
harness, no window) on a copy of a mid-game save (Guadosalam) whose
map word was set to `ikai0800` (map 213; entry 213 of the map name table
`eventid.bin` builds, `initEventList` `0x00907f50`; the save's CRC
recomputed, `loadsave <path>`). `FFX_FIXES` set per run; the harness runs
with no fixes unless asked.

| Run | `g_MoviePictureOn` (`0x0112a00c`) | Player (`+0x6d0` playing, `+0x6d8` frame) | Files opened | Picture |
| --- | --- | --- | --- | --- |
| `FFX_FIXES=none` (the original's branch) | 0 | not playing, frame 0 for 3,600 updates | no `fal_jp.webm` | grey void behind the rock path |
| `FFX_FIXES=farplane-video` | 1 (`g_WaitFramesByTime` 1) | playing, frame 0, 14, 30, 47 ... 14,470 over 14,400 updates; never paused or ended | `video/fal_jp.webm` once | the golden Farplane video fills the sides |

The movie is a loop: `graphicInitFMVPlayer(104, 0x80)` loops, and
`graphicGetVideoEndTime` (`0x00641140`) answers 90 frames, so the frame
counter (it counts shown frames, not the position in the file) passes the
end about 160 times in 14,400 updates with the file opened once. The
shots two loops apart (frames 462 and 552, both 12 into the loop) are
identical pixel for pixel over the video's visible edges, and differ from
the shot half a loop away. A looping movie never reports ended
(`platform.md`, "Threads, timing and sound"), so "ends" never happens at
the Farplane; the other movies (`0xb000`) are not changed.

## Adding a fix

1. The id and variant are already in the registry (the implementer of a
   declared fix never edits it). A new fix: add the variant to
   `Fix`, `Fix::ALL` and `Fix::id` in `crates/ffx-bridge/src/fixes.rs`, and
   a `true` key with its one-line description, `# @label` and `# @restart`
   to `mods/ffx-rust.fixes/settings.default.toml` (the registry test in
   `ffx-host` fails when the two differ or a default is not `true`).
2. In the port, read the flag once at entry, outside any loop, and call an
   inner function with it:

   ```rust
   pub fn thing(m: &mut impl Mem, args: Args) -> u32 {
       let fix = ffx_bridge::fixes::on(ffx_bridge::fixes::Fix::BattleOver16Hits);
       thing_with(m, args, fix)
   }
   fn thing_with(m: &mut impl Mem, args: Args, fix: bool) -> u32 { /* both paths */ }
   ```

   The path with `fix == false` is the original byte for byte.
3. Tests call the inner function, never the global: `false` is compared
   against the original machine code (the existing parity test of the
   port), `true` against the documented result, written down in the test.
   No test calls `ffx_bridge::fixes::set` (only the loader does; its own
   unit test lives in `ffx-bridge` and restores 0).
4. A fix in code that is not ported cannot take a flag; it waits for the
   port, or is a host fix reading `ffx_bridge::fixes::on` where it acts.
5. Add the row here and set the status to `landed`.

The design and its sources are in `results/fixes-design.json` of the
candidate workspace (not in this repository).
