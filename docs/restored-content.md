# Restored content

Pieces the original developers left in the game's program and data that
ffx-rust can switch back on. This is unofficial. Every piece is off by
default, and with all of them off the game runs exactly as the original.

## For players

### What it is

The developers left tools in the game and never took them out. ffx-rust can
bring two of them back:

- **Developer saves.** The game's archive holds 110 saves the developers used
  for testing. They never worked on PC. With this on you can load them.
- **Test rooms.** Four rooms the developers used to test the game: a map warp
  (test30), a story point warp (test01), a flag and scenario editor (test02)
  and a battle debug menu (testbattle).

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
test-rooms = true
```

The switches apply from your next game. A package without the folder keeps
everything off. `FFX_RESTORED=developer-saves,test-rooms` (or `all`, or
`none`) overrides the file for one run.

### Where to find it

Hold **Ctrl+Shift** and press:

- **F1** for test30 (map warp), **F2** for test01 (story point warp), **F3**
  for test02 (flag and scenario editor), **F4** for testbattle (battle debug
  menu);
- **F5** to load the next developer save (1 to 110, then back to 1), **F6** to
  load the previous one.

Each press acts once. The game shows nothing about which save loaded: press
again to move on.

## For modders and maintainers

### The pieces

| Piece | Where it comes from |
|---|---|
| Developer saves | The game's own loader: `debugLoadForViewer` (`0x00649040`) opens `savesforviewer/<n>` with `fopen`; `devsave.rs` wraps it to read the archive, as the harness's `devsave` does. `TkDebugLoadViewerSave` (`0x008b55e0`) is its caller in the debug menus. |
| Test rooms | Map numbers in `eventid.bin`: test01 = 3, test02 = 4, test30 = 33, testbattle = 328. The jump is `0x0086ff40(map, entrance, 1)`, the call `Native_MapChange` makes. |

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

A hidden-desktop run from the title screen with both pieces on (1280x720, no
audio, a copy of the settings folder) took Ctrl+Shift+F5 twice and F1 without
a crash or a bad access. The run's map words at `0x0112ca90` ended as
`0x015d 0x015c 0x0010`, where the same run with `FFX_RESTORED=none` (debug flag
read 0, chords ignored) ended as `0x0017 0x015c 0x02b2`; the title starts the
opening by itself in both, so the difference is the only sign so far that the
chords acted. That a developer save or a test room loaded as intended has not
been confirmed, and neither room has been looked at.

### Not shipped

No game data is in the repository: the developer saves stay in the player's
own archive, and the rooms are the player's own `eventid.bin` entries.
