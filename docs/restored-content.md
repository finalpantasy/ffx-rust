# Restored content

Pieces the original developers left in the game's program and data that
ffx-rust can switch back on. This is unofficial. Every piece is off by
default, and with all of them off the game runs exactly as the original.

## For players

### What it is

The developers left tools in the game and never took them out. ffx-rust can
bring two of them back (the second does not work yet):

- **Developer saves.** The game's archive holds 110 saves the developers used
  for testing. They never worked on PC. With this on you can load them.
- **Test rooms. Does not work yet.** Four rooms the developers left in the
  game's event list: test01, test02, test30 and testbattle. Jumping to test01
  or test30 stops the game while the room opens (see "Checked"), so it is off
  by default even with the master switch on. Do not turn it on for a game you
  care about.

These are bare tools for looking around and for modders. They are not story
content, and they can leave a save in a state the story never reaches. Keep a
copy of your save before you use them.

### Turn it on

Edit `settings.toml` in `mods/ffx-rust.restored/` beside `GameSetting.ini`
(create it if it is missing):

```toml
[restored]
enabled = true          # master switch, off by default
developer-saves = true  # one switch per piece
test-rooms = false      # does not work yet: the game stops opening the room
```

The switches apply from your next game. A package without the folder keeps
everything off. `FFX_RESTORED=developer-saves,test-rooms` (or `all`, or
`none`) overrides the file for one run.

### Where to find it

Hold **Ctrl+Shift** and press:

- **F1** for test30, **F2** for test01, **F3** for test02, **F4** for
  testbattle (a field event must be running; use them from the field, not in
  a battle, a menu or a movie);
- **F5** to load the next developer save (1 to 110, then back to 1), **F6** to
  load the previous one.

Each press acts once, and the game does not see the F-key (Ctrl and Shift
still reach it). The game shows nothing about which save loaded: the log
(`restored: developer save N ...`) says. A load that fails (no event running
yet, or the save is not in the archive) leaves the position where it was, so
the next press asks for the same save again.

## For modders and maintainers

### The pieces

| Piece | Where it comes from |
|---|---|
| Developer saves | The game's own loader: `debugLoadForViewer` (`0x00649040`) opens `savesforviewer/<n>` with `fopen`; `devsave.rs` wraps it to read the archive, as the harness's `devsave` does. `TkDebugLoadViewerSave` (`0x008b55e0`) is its caller in the debug menus. |
| Test rooms | Events in `eventid.bin` (`initEventList`, `0x00907f50`: 8-byte records, the first word the offset of the name): index 3 is `test01`, 4 `test02`, 33 `test30`, 328 `testbattle`, of 402. `crates/ffx-host/tests/restored_rooms.rs` reads the player's archive and asserts the four names at those indices (it skips without `FFX_GAME_DIR`). The jump is `devsave::jump`: `0x0086ff40(map, entrance, 1)`, the call `Native_MapChange` makes, set up as the harness's `loadsave` sets up its jump (the title left when the map is the title's, ctrl work 0 holding the control, the script context put back). |

### How it is wired

- `crates/ffx-host/src/restored.rs` holds the items, the master switch and the
  `FFX_RESTORED` override. `restored::load` runs once at start in `ffx-rust`,
  after `fixes::load`. The harness, replays and benchmarks never read the
  settings file (`FFX_RESTORED` still works there).
- `input.rs` hands the keyboard state to `restored::poll_hotkeys` when any
  item is on. A chord stores a request; `requests::boundary` runs it at the
  next frame boundary on the main thread (`devsave::load`, or the map
  change). `Request::MapJump` is the same jump for tools.
- The mod `mods/ffx-rust.restored` has no code. `mods::runs_other_mods`
  ignores it, as it does the fixes mod, so it never brings the overlay up. It
  is listed in `tools/release/bundled-mods.txt`.

### Off means off

With the master switch off (or the folder absent) no code path differs from
the original: no key state is read for a chord, and `boundary` finds no
request. No ported function of FFX.exe is touched, so there is no new parity
test in `ffx-oracle`. The unit tests in `restored.rs` pin the defaults and the
chords.

### The game's debug mode does not run yet

`FFX.exe debug` sets `g_FFXIsDebug` (`0x0133c910`) in `GameMain`
(`0x00822490`) and shows the on-screen tweak menus (`DebugMenuManager` update
`0x006b4a90`; X cycles them). It cannot be a piece yet: with the flag on, the
host stops at the first field frame with `unported address 0x0092cf10`, the
map debug overlay that `Yn_FieldProc_0091a8c0` and `Yn_SceneStep_00922060`
tail-jump to (it reads flag bytes of `g_RcuiWork` and calls `0x007eb370` with
`0x0092c930`, `0x0092cfa0` and `0x00937190`; `0x0092c130` is ported). The
flag is read by 36 functions; a debug mode needs each of their debug-only
callees ported with an `ffx-oracle` parity test first. The PS2 build's Gu
debug GUI (pages CHR/MAP/SYS/BTL/CAM/EFF/EVENT, the event selector and the
battle console `Ms_Gui_BattleConsoleProc`) is GS-packet based and probably
draws nothing on PC; that is not verified.

### Checked

Hidden-desktop runs (`FFX_RESTORED=all`, a copy of the settings folder, no
audio, 3840x2160 Vulkan). The harness `loadsave` put the game on a field map,
then the harness held the chords (`key 1d,2a,<key>`: Ctrl, Shift, F-key). The
harness game reads its keyboard through the stub in `gfx.rs`, which also
calls `restored::poll_hotkeys`; the player's path in `input.rs` makes the same
call but was not run.

- **Developer saves work.** Ctrl+Shift+F5 logged `restored: developer save 1
  at frame 394: Ok("developer save 1 map 49 entrance 2 scenario 42 place
  10 ...")`, and the map words at `0x0112ca90` went from `0x0046` (the
  loaded save's map 70) to `0x0031` (49). A second F5 loaded save 2 (map 63,
  scenario 52); F6 went back to save 1.
- **Test rooms do not work.** F1 logged `restored: room 33 entrance 0 ...
  Ok("map jump 33 entrance 0: map words 33 49 0 ...")`, and F2 the same for
  room 3: the map change was accepted, then `TkInitScene` stopped in
  `AtelEventSetUp` (`0x00872ef0`) after `bad access: read of 1 bytes at
  0x00000000` (in `0x0076b970`, called from `0x0088d2c0`): the host's hang
  watchdog ended the run after 60 s. Each room's `.ebp` is in the archive
  (`jppc/event/obj/te/<name>/<name>.ebp`; the test checks it), `test30` has
  no `.mgrp` beside it. The cause was not found: whether the original stops
  there too, or the debug flag `FFX.exe debug` sets is needed, is open.
  test02 and testbattle were not reached (the run ended at the first hang).

Not run: a jump from a battle, a menu or a movie (the jump refuses only when
no event runs yet).

### Not shipped

No game data is in the repository: the developer saves stay in the player's
own archive, and the rooms are the player's own `eventid.bin` entries.
