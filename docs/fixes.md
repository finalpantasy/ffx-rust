# Game fixes

ffx-rust corrects defects of the original game. Each fix is a flag a port
reads (`ffx_bridge::fixes`), set once at start by the host
(`ffx_host::fixes`) from the `ffx-rust.fixes` settings. **In a player's run
every fix is on by default** (owner, 2026-11-30). Anywhere the original's
behavior is the point (unit and oracle tests of a port, the harness,
benchmarks, replays and their gates) the fixes are off.

## For players

The folder `mods/ffx-rust.fixes/` (beside `ffx-rust`) has no code. The
launcher (SETTING, More settings, Game fixes) and the F8 window list it as
"Game fixes" with one switch per fix; the launcher shows each fix's name,
its one-line description and ON or OFF.
Every fix needs a new game to change (`# @restart`: the F8 window says
"from your next game"). The values are in `settings.toml` under the
settings folder (`mods/ffx-rust.fixes/settings.toml`, beside
`GameSetting.ini`); a newer ffx-rust replaces only `settings.default.toml`.

The fixes work in stock mode (`FFX_NO_MODS=1`) and with an exact `FFX_MODS`
list too: the loader reads the settings file whatever mods run. The
defaults are built into the program, so a package without the folder still
gets them on (only the package's `mods/ffx-rust.fixes` gives the launcher
and the F8 window their switches: `tools/release/bundled-mods.txt` lists
it, and `tools/release-files.py check` fails a package without its
`mod.toml` and `settings.default.toml`).

The fixes mod alone does not turn the mod overlay (F8 window, corner text) on:
`ffx-rust` asks `Loaded::runs_other_mods`, which ignores this mod, so a run
whose only mod is the fixes shows the stock game as before. The F8 window
lists the fixes whenever another mod brings the overlay up; the launcher's
mod page always lists them.

The `enabled` switch of the folder (the mod's line in the launcher and
the F8 window, `disabled = ["ffx-rust.fixes"]` in `mods.toml`, or
`enabled = false` in its `mod.toml`) turns all of the defaults and the
settings file off from the next start: the game then runs as the original,
and the start logs `fixes: the ffx-rust.fixes mod is turned off`. It
counts in every kind of run, including `FFX_NO_MODS=1` and an exact
`FFX_MODS` list (the fixes never need the mod to be loaded; only its
switch is read). `FFX_FIXES` still wins over it.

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
| `@path`, file missing, unreadable or empty | a warning in the log (`fixes: FFX_FIXES: cannot read ...; ignored`); the run's fixes stay as they would be without `FFX_FIXES` (a player's run: defaults and file; the harness: none) |

Entries are read in order: `id` turns a fix on, `-id` off, `none` all off,
`all` all on (`all,-dpi-aware`); `-all` is `none`. A list of only `-id` entries starts from
the run's fixes, any other list from none. Case does not matter. An unknown
id warns and is skipped. `all` includes fixes added later; scripts that
must not change under a new version should list ids.

A value in the file that is not `true` or `false` counts as the default
(on) with a warning; keys the file has beyond the fixes are ignored. The
start logs one note, `fixes on: a, b` (`FFX_HOST_NOTES=1` prints notes).

A player's run is the predicate `mods` use: `(player || launcher defaults)
&& !harness && no replay` (`ffx_host::fixes::is_player_run`, called from
`crates/ffx-host/src/bin/ffx-rust.rs`). Replays and the harness
(`tools/replays/run-all.sh`, `tools/scene-gate-capture.sh`) also pass
`FFX_FIXES=none`; `FFX_REPLAY_FIXES=<list>` replaces that on purpose
(`docs/harness.md`, "Two processes").

### The 32-bit hook

The fixes do not apply to `FFX.exe` with the hook (`crates/ffx-hook`,
`dinput8.dll`). The hook never calls `ffx_bridge::fixes::set`, so the bits
stay 0 there: the ported functions it installs
(`MsCalcDamage` among them) take their original path, and the host
fixes (`dpi-aware`, `keep-display-awake`) live in `ffx-host`, which the
hook does not use. The hook exists to compare with the original and to
test ports in the real game, which wants exactly that. A player gets the
fixes from `ffx-rust`.

## The table

One row per fix: id, symptom, function and address (`symbols/ffx.sym`),
what the port changes, source, tests. Status `pending`: declared in the
registry, the implementer's work not landed.

| Id | Symptom | Function, address | Change | Source | Tests | Status |
| --- | --- | --- | --- | --- | --- | --- |
| `farplane-video` | The Farplane's background movie never plays on PC | `Native_b00a_MovieStartPicture` `0x0076eb80` (`native_chr::native_b00a`, inner `movie_start_with`) | The original takes `je` at `0x0076ebb4` when `graphicInitFMVPlayer` returns 0 (the player is set up), skipping `graphicPlayVideo(0)`, `g_WaitFramesByTime`, `g_MovieDone` and `g_MoviePictureOn`. On: 0 starts the movie and a nonzero result skips it. Off: the original's inverted check | docs/formats/platform.md (the `0x0076ebb4` branch); ffx-demaster and Nexus mod 355 patch the branch to `90 90` | `movie_start_keeps_the_inverted_check` (off), `movie_start_fixed_plays_on_success` (on), both also checking `g_MoviePictureOn` and `g_WaitFramesByTime`; `movie_start_picture_matches_the_original` (ffx-oracle, off, against the original for `graphicInitFMVPlayer` answers 0, 1, -1 and 0x100); headless game run at the Farplane, below (start and leaving the map; audio, D3D11 and other languages not checked) | landed |
| `battle-over-16-hits` | An action with more than 16 hits on one target writes past the 16-entry damage results block (docs/formats/battle.md, "Known original bug") | `MsCalcDamage` `0x00789740` (`ffx_battle::damage::bridge::ms_calc_damage`) | The hit count is clamped at entry to 16 minus the results already in the block, so the loop and the count write stay within 16; the first 16 results are the original's | docs/formats/battle.md; FFX.exe `0x00789740` | `hits_to_append_caps_at_16_results` | landed |
| `rumble-graded` | Rumble strength wraps instead of grading: the game keeps the low word of the 0..255 strength byte times 65535.0 (the double at `0x00b170d8`), so 1 gives 0xffff and 255 gives 0xff01 | `PadXInput_Update` `0x0062dba0` (`ffx_pother_b::m5p_framework_input_left2::xinput_pad_update`) | The product is divided by 255 first (byte times 257), so 0..255 maps onto 0..65535 in order and 255 is full motor speed | the original machine code and the constant in FFX.exe | `motor_word_original_wraps`, `motor_word_fixed_is_graded` | landed |
| `dpi-aware` | The window has the wrong pixel size on a scaled display: without DPI awareness Windows scales the window, so 3840x2160 on a 150% display gives a smaller window | host (window), no port | The process is per-monitor DPI aware (V2), so the window has the pixel size the settings ask for; `FFX_HOST_DPI_AWARE=0` or `1` still wins when set | crates/ffx-host/src/platform/windows.rs `dpi_awareness` | `dpi_awareness_is_opt_in_without_the_fix`, `dpi_awareness_is_on_with_the_fix_unless_the_variable_says_0` | landed |
| `keep-display-awake` | The system and display can sleep during play: the host's `SetThreadExecutionState` stand-in answered 1 and ignored the flags | host (imports), no port | The game's flags (as `PApplication_Startup` `0x00629a40` passes them, docs/formats/platform.md) go to the real `SetThreadExecutionState` on Windows, and the state is cleared at `ExitProcess`; not forwarded under `FFX_HARNESS` | crates/ffx-host/src/imports.rs `set_thread_execution_state` | `execution_state_is_not_forwarded_without_the_fix`, `execution_state_is_forwarded_with_the_fix_except_in_the_harness` | landed |
| `save-write-failure` | A menu save whose file cannot be opened crashes the game: `_wfopen` returns NULL (a lock by antivirus, Steam Cloud or OneDrive, a read-only folder, a full disk) and the original stores a byte to address 0; a short `fwrite` or a failed `fclose` is not noticed | `SaveDataMachine_WriteFile` `0x006f0860`, state 4 of `SaveDataMachine_Update` `0x006f0950` (`ffx_system::m5a_savedata::bridge::write_file_with`) | A file that does not open is tried again on the next frames (60 calls, about 2 s, the machine stays in state 4); then, or when `fwrite` writes less than the buffer or `fclose` fails, the save is cancelled as the list's cancel does (click, state 6) and the function returns 0. No error popup: the game has none for a failed save | docs/formats/save.md; the Steam discussion of the crash at save spheres (Steam Cloud off stopped it) | `open_failure_without_the_fix_stores_to_address_0`, `open_failure_with_the_fix_retries_then_cancels`, `a_lock_that_lets_go_saves_once`, `a_short_write_or_a_failed_close_cancels_with_the_fix_only`; the fix-off path is the `WriteFile` case of `save_files_match_the_original` | landed |
| `xinput-slot-order` | The only controller does nothing when it sits in XInput slot 1 to 3 (a Steam Input or DS4Windows virtual pad, a wireless pad that was turned off and on): the game polls the enumeration index, 0 for the first pad (`Input_AddPadDevice` `0x006240e0`, `g_XInputPadCount` `0x00cca30c`, docs/formats/platform.md), gets `ERROR_DEVICE_NOT_CONNECTED` and zeroes the pad; rumble goes to the same wrong slot | host (input), no port: `PadXInput_Update` `0x0062dba0` is unchanged | The game's index n reaches the n-th connected `XInput` slot (slots 0 to 3 probed, a slot found empty not again for 1 s, so a pad that moves slot or reconnects keeps working within a second and no pad costs fewer polls than the original's four per frame), for `XInputGetState` and `XInputSetState` alike; the VR pad's index is not remapped | crates/ffx-host/src/input.rs `slot_for`, `real_slot` | `slot_for_picks_the_nth_connected_slot`, `real_slot_follows_the_connected_pad_with_the_fix`, `real_slot_leaves_empty_slots_alone_for_a_second`, `real_slot_is_the_index_without_the_fix` | landed |
| `save-atomic-write` | Every save is written in place: the game opens `ffx_NNN` with `"wb"` (truncating it at once), writes 0x6900 bytes with one `fwrite`, then `fclose`s. The autosave `ffx_000` is written on every map entry, so a crash, kill or power loss in that window leaves an empty or partial file that fails `SaveDataCheckCrc`; the load screen then zeroes it and shows the bad-data popup 0x208. `GameSetting.ini` does the same on every Esc-menu close | `SaveDataManager_debugSave_Internal` `0x006f0510`, `SaveDataMachine_WriteFile` `0x006f0860`, `Settings_Save` `0x00401d80` (host, no port: `ffx_host::files::Files::open`, `close`) | A write open of `ffx_*` or `GameSetting.ini` in the documents folder goes to `<name>.tmp` beside it; `fclose`/`CloseHandle` flushes it and replaces the final file by rename, so the old file stays whole until the new one is complete. The rename is retried for about 2 s (a virus scanner or cloud sync can hold the old file for a moment); if it never goes through, the `.tmp` is copied over the final file in place, as the original's write did; only if that fails too is the `.tmp` removed and the old file kept. **Limitation:** that last case (a save file held open with no sharing for longer than the retries) loses the new save, and only the host log notes it: `fclose` still returns 0 and the game's menu reports a completed save, unlike `save-write-failure`, which is for a failed open. The retries also block the game thread at `fclose` for up to about 2 s. Stray `.tmp` files are deleted at the first such open of a folder. Not under `FFX_HARNESS` (the harness compares file bytes; `atomic_wanted`). Not yet run end to end on the shipped exe with the harness off | FFX.exe functions at left; docs/formats/save.md | `atomic_write_keeps_the_old_file_until_close`, `atomic_write_replaces_on_close`, `original_write_truncates_at_open`, `atomic_target_rules`, `a_failed_replace_keeps_the_old_file`, `a_blocked_rename_falls_back_to_a_copy_in_place`, `a_harness_run_writes_in_place` | landed |
| `bribe-gil-overflow` | A bribe whose total offer (gil already offered plus gil now) reaches 16,777,216 gil gets a lower chance than a smaller one: the chance is `256 * offer / max HP / 20 - 64`, and the original does the `shl eax, 8` (`0x0078bdfb`) in 32 bits, so 20,000,000 gil computes as 825,032,704 instead of 5,120,000,000 and exactly 16,777,216 as 0 (chance -64, a certain failure). The gil is spent either way, and a bribe that does work stores the wrapped, smaller chance at `+0x708`, which sets how many items the bribed monster leaves | `DmgCalc_Bribe` `0x0078bdd0` (`ffx_battle::damage::bridge::dmg_calc_bribe`) | The chance is computed in 64 bits and kept within `i32` (`bribe_chance`), so a bigger offer never lowers it; below 16,777,216 gil the chance is the original's | the original machine code (`shl eax, 8; div [esi+0x594]`), `battle_damage` oracle parity test (fix off) | `bribe_chance_original_wraps`, `bribe_chance_fixed_keeps_the_size`, `bribe_chance_fixed_never_decreases`, `bribe_over_16_million_gil`, `bribe_below_the_wrap_is_unchanged` | landed |
| `english-text-typos` | Three typos in the English text: "mutliple" in the Adamantoise's Scan text, a double space in the Land Worm's text, "youthe" in a maester's line (event mmmc0000, message 2) | `TKMallocAndReadEventMessage` `0x0088cac0` (`ffx_menu::m5m_k::bridge::event_file`) | The file's bytes are corrected after the read by `ffx_kernel::text_fix` (a table of file, place, length and hash of the shipped string, word to change); off reads the file untouched; other languages' files never match | crates/ffx-kernel/src/text_fix.rs; docs/formats/text.md | `text_fix` unit tests (synthetic tables), `english_text_typos_apply` (`ffx-kernel/tests/game_data.rs`, needs `FFX_GAME_DIR`), `ffx-menu` `m5m_k` tests, `r4b1_event_files_match_the_original` (fix off) | landed |
| `ultrawide` | A window wider than 16:9 shows the picture pillarboxed: `PhyreScene_setResolutionScale` clamps the pp targets to 16:9 and `setNon16By9Viewport` centers them | `scene_set_resolution_scale`, `scene_set_camera_aspect_ratio`, `post_set_non_16_by_9_viewport`, the UI camera set up in `embedded_ortho_tail`, `minimap_viewport_x` | Off by default (a setting, not a bug fix). On: the 3D view gets the window's aspect (Hor+), the UI stays 16:9 and centered, the minimap shifts with it; sphere grid, FMVs, 2D-background rooms and loading screens stay 16:9 centered. See docs/ultrawide.md | docs/ultrawide.md | `ffx-bridge` `wide::off_and_on`; the touched functions' oracle cases with the option off | landed |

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
end about 160 times in 14,400 updates with the file opened once. Five
shots taken 45 frames apart (counter 462, 508, 552, 597, 642) all differ
byte for byte, including the two a loop apart (462 and 552, both 12 into
the loop, but the counter was read two frames after the wait, so the
shots are not exactly aligned); the shots show the movie moving, not that
it repeats. A looping movie never reports ended (`platform.md`, "Threads,
timing and sound"), so "ends" never happens at the Farplane; the other
movies (`0xb000`) are not changed.

#### Leaving the Farplane (2026-12-01)

The same save and build, 600 updates in the Farplane, then the harness
command `devsave 12` (the game's `TkDebugLoadViewerSave`, which calls
`AtelSetEventJump` `0x0086fec0` to map 148, the S.S. Liki's corridor), 900
updates there, wgpu offscreen:

| Run | In the Farplane (+600) | After the jump and 900 updates |
| --- | --- | --- |
| `none` | `g_MoviePictureOn` 0, player not playing, frame 0 | `g_MoviePictureOn` 0, `g_WaitFramesByTime` 0, not playing, frame 0 |
| `farplane-video` | `g_MoviePictureOn` 1, `g_WaitFramesByTime` 1, playing, frame 599 | `g_MoviePictureOn` 0, `g_WaitFramesByTime` 0, not playing (the frame word stays at 603 and no longer advances), nothing paused or ended |

`g_MovieDone` (`0x00c40e2c`) is 1 in both. The shot of map 148 after the
jump is byte-identical between the two runs (sha-256 prefix `4ca0cf4e`), and
no `fal_jp.webm` is opened again. So the map change clears the picture flag
and stops the player without the movie natives, and nothing carries into
the next map in these flags. Limits: the jump is the developer warp, not
the Farplane's own exit script (which was not run), the player object is
stopped, and whether it is freed was not checked (the manager at
`0x32e4f4a0` is the same before and after), and no battle or second movie
followed. Run once.

#### Not checked

- Audio: `FFX_RUST_AUDIO_OUT=0` throughout, so the file's Vorbis track was
  not heard, and the earlier runs showed the same FMOD/VIRTUOS file-open
  errors with the fix on and off (not re-checked); only the decode, the frame counter and the picture were checked.
- The real D3D11 presentation: the pictures come from the wgpu offscreen
  path (and the Null path for the flags), not a window.
- Other languages: only `fal_jp.webm` ran; the per-language
  `FFX_VideoList.txt` was not varied.
| `rng-seed-entropy` | A new game's random numbers come from only 256 seeds: `Rng_ClockSeed` XORs the eight PS2-clock bytes into one byte and adds 1 (1 to 256), because bytes 0 and 4 are never written. `MsRandMize` multiplies it by `n + 1` and seeds 68 generators from it, so the same battles and drops repeat across new games (community: grayfox96.github.io/FFX-Info/rng/hd-seeds) | `Rng_ClockSeed` `0x00798950` (`ffx_menu::m5m_n::bridge::clock_seed`) | Hashes all eight clock bytes with the host's time to the nanosecond; never 0. A player who routes by seed turns the fix off | docs/formats/battle.md; FFX.exe `0x00798950`, `0x00798890` | `r5b1_clock_seed_matches_the_original` (off, `clock_seed_with(.., None)`), `clock_seed_original_has_256_values`, `clock_seed_fixed_varies_and_is_not_zero` | landed |
| `auto-item-ko-wearer` | Auto-Potion and Auto-Med are queued for a wearer the hit knocked out: `MsAutoCommandStatusCheck` `0x007b24a0` tests petrify, confusion/berserk, sleep, blown away and in-battle, never KO (`+0xdcc`) or 0 HP, and Auto-Potion's "HP at most half" holds at 0 HP (community: finalfantasy.fandom.com/wiki/List_of_bugs_and_glitches, item spent without being used) | `MsAutoPotionProcess` `0x007b2850`, `MsAutoCureProcess` `0x007b2510` (`ffx_battle::after_damage::bridge`) | Neither queues an item when the wearer is KO'd (`+0xdcc`) or at 0 HP (`+0x5d0`); Auto-Phoenix and Auto-Life are unchanged. The game run that shows the item is consumed in the original is not done (see results/33-fixes3.md) | FFX.exe `0x007b24a0`, `0x007b2510`, `0x007b2850` | `MsAutoCureProcess`/`MsAutoPotionProcess` in `battle_target.rs` (off), `ko_wearer_blocks` tests (on) | landed |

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
