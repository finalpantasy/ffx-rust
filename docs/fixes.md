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
| `farplane-video` | The Farplane's background movie does not play | `Native_b00a_MovieStartPicture` `0x0076eb80` (`native_chr::native_b00a`) | Not in this build: the change is on the branch `claude/fx-farplane` until a game run at the Farplane shows the movie plays and ends | native_chr.rs (design scout); docs/formats/platform.md | on the branch | held |
| `battle-over-16-hits` | An action with more than 16 hits on one target writes past the 16-entry damage results block (docs/formats/battle.md, "Known original bug") | `MsCalcDamage` `0x00789740` (`ffx_battle::damage::bridge::ms_calc_damage`) | The hit count is clamped at entry to 16 minus the results already in the block, so the loop and the count write stay within 16; the first 16 results are the original's | docs/formats/battle.md; FFX.exe `0x00789740` | `hits_to_append_caps_at_16_results` | landed |
| `rumble-graded` | Rumble strength wraps instead of grading: the game keeps the low word of the 0..255 strength byte times 65535.0 (the double at `0x00b170d8`), so 1 gives 0xffff and 255 gives 0xff01 | `PadXInput_Update` `0x0062dba0` (`ffx_pother_b::m5p_framework_input_left2::xinput_pad_update`) | The product is divided by 255 first (byte times 257), so 0..255 maps onto 0..65535 in order and 255 is full motor speed | the original machine code and the constant in FFX.exe | `motor_word_original_wraps`, `motor_word_fixed_is_graded` | landed |
| `dpi-aware` | The window has the wrong pixel size on a scaled display: without DPI awareness Windows scales the window, so 3840x2160 on a 150% display gives a smaller window | host (window), no port | The process is per-monitor DPI aware (V2), so the window has the pixel size the settings ask for; `FFX_HOST_DPI_AWARE=0` or `1` still wins when set | crates/ffx-host/src/platform/windows.rs `dpi_awareness` | `dpi_awareness_is_opt_in_without_the_fix`, `dpi_awareness_is_on_with_the_fix_unless_the_variable_says_0` | landed |
| `keep-display-awake` | The system and display can sleep during play: the host's `SetThreadExecutionState` stand-in answered 1 and ignored the flags | host (imports), no port | The game's flags (as `PApplication_Startup` `0x00629a40` passes them, docs/formats/platform.md) go to the real `SetThreadExecutionState` on Windows, and the state is cleared at `ExitProcess`; not forwarded under `FFX_HARNESS` | crates/ffx-host/src/imports.rs `set_thread_execution_state` | `execution_state_is_not_forwarded_without_the_fix`, `execution_state_is_forwarded_with_the_fix_except_in_the_harness` | landed |
| `save-atomic-write` | Every save is written in place: the game opens `ffx_NNN` with `"wb"` (truncating it at once), writes 0x6900 bytes with one `fwrite`, then `fclose`s. The autosave `ffx_000` is written on every map entry, so a crash, kill or power loss in that window leaves an empty or partial file that fails `SaveDataCheckCrc`; the load screen then zeroes it and shows the bad-data popup 0x208. `GameSetting.ini` does the same on every Esc-menu close | `SaveDataManager_debugSave_Internal` `0x006f0510`, `SaveDataMachine_WriteFile` `0x006f0860`, `Settings_Save` `0x00401d80` (host, no port: `ffx_host::files::Files::open`, `close`) | A write open of `ffx_*` or `GameSetting.ini` in the documents folder goes to `<name>.tmp` beside it; `fclose`/`CloseHandle` flushes it and replaces the final file by rename, so the old file stays whole until the new one is complete. The rename is retried for about 2 s (a virus scanner or cloud sync can hold the old file for a moment); if it never goes through, the `.tmp` is copied over the final file in place, as the original's write did; only if that fails too is the `.tmp` removed and the old file kept (noted in the host log; `fclose` still returns 0, as the close has no way to report). Stray `.tmp` files are deleted at the first such open of a folder. Not under `FFX_HARNESS` (the harness compares file bytes; `atomic_wanted`). Not yet run end to end on the shipped exe with the harness off | FFX.exe functions at left; docs/formats/save.md | `atomic_write_keeps_the_old_file_until_close`, `atomic_write_replaces_on_close`, `original_write_truncates_at_open`, `atomic_target_rules`, `a_failed_replace_keeps_the_old_file`, `a_blocked_rename_falls_back_to_a_copy_in_place`, `a_harness_run_writes_in_place` | landed |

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
