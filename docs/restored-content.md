# Restored content

Pieces the original developers left in the game's program and data that
ffx-rust can switch back on. This is unofficial. Every piece is off by
default, and with all of them off the game runs exactly as the original.

## For players

### What it is

The **developer debug layer** is the debug mode Square built into the game and
never took out. It gives you:

- the game's own debug menus (basic information, battle debug, character and
  game parameter tweaks), drawn on screen as plain text;
- the 110 developer saves, which are stored in the game's archive but never
  worked on PC;
- the developers' test rooms, reachable by keyboard: a map warp, a story point
  warp, a flag and scenario editor, and a battle debug menu.

It is a toolbox for looking around and for modders. It is not story content,
the menus are bare, and the tweaks can leave a save in a state the story never
reaches. Keep a copy of your save before you use them.

### Turn it on

Edit `settings.toml` in `mods/ffx-rust.restored/` beside `GameSetting.ini`
(create it if it is missing):

```toml
[restored]
enabled = true       # master switch, off by default
debug-layer = true   # one switch per piece
```

The switches apply from your next game. A package without the folder keeps
everything off. `FFX_RESTORED=debug-layer` (or `all`, or `none`) overrides the
file for one run.

### Where to find it

- Press **X** on the keyboard to cycle the debug menus on screen. Each press
  moves to the next menu, and one more hides them.
- The basic menu loads a developer save from its list.
- Hold **Ctrl+Shift** and press **F1** for test30 (map warp), **F2** for test01
  (story point warp), **F3** for test02 (flag and scenario editor) or **F4**
  for testbattle (battle debug menu).

## For modders and maintainers

### The pieces

| Piece | Where it comes from |
|---|---|
| Debug mode | `GameMain` (`0x00822490`, `ffx_system::m5b_pc::game_main`) sets `g_FFXIsDebug` (`0x0133c910`) when `argv[1]` is `debug` (strings at `0x00b59148` and `0x00b59150`). It does so before `Sg_DbInitAll` and the creation of the `DebugMenuManager`, so the flag has to be set through `argv`, not later. |
| Debug menus | `DebugMenuManager` update (`0x006b4a90`): key binding `0x49` (DIK `0x2d`, X) cycles the menu type at `[this+4]` modulo 11. Pad buttons `0x13`+`0xb` do the same. |
| Developer saves | `TkDebugLoadViewerSave` (`0x008b55e0`) reads them through `debugLoadForViewer` (`0x00649040`), which opens `savesforviewer/<n>` with `fopen`. `devsave.rs` wraps that to read the archive. The wrapper stays off unless the layer (or the harness) is on. |
| Test rooms | Map numbers in `eventid.bin`: test01 = 3, test02 = 4, test30 = 33, testbattle = 328. The jump is `0x0086ff40(map, entrance, 1)`, the call `Native_MapChange` makes. |

### How it is wired

- `crates/ffx-host/src/restored.rs` holds the items, the master switch and the
  `FFX_RESTORED` override. `restored::load` runs once at start in `ffx-rust`,
  after `fixes::load`. The harness, replays and benchmarks never read the
  settings file (`FFX_RESTORED` still works there).
- `imports.rs` `command_line_to_argv` returns `["FFX.exe", "debug"]` with the
  layer on and `["FFX.exe"]` otherwise (the original's value, byte for byte).
- `devsave.rs` `load_for_viewer` lets the game's own loader read the archive
  with the layer on.
- `input.rs` watches the keyboard state for the room chords when the layer is
  on, and `requests::boundary` makes the jump at the next frame boundary on
  the main thread. `Request::MapJump` is the same jump for tools.
- The mod `mods/ffx-rust.restored` has no code. `mods::runs_other_mods`
  ignores it, as it does the fixes mod, so it never brings the overlay up. It
  is listed in `tools/release/bundled-mods.txt`.

### Off means off

With the master switch off (or the folder absent) no code path differs from
the original: the argument list is the original's, the save reader is not
installed, no key is read for a chord, and `boundary` finds no jump. No ported
function of FFX.exe is touched, so there is no new parity test in
`ffx-oracle`. The unit tests in `restored.rs` pin the defaults.

### Not shipped

No game data is in the repository: the developer saves stay in the player's
own archive, and the rooms are the player's own `eventid.bin` entries.

### Left for later

The PS2 build's Gu debug GUI (pages CHR/MAP/SYS/BTL/CAM/EFF/EVENT, the event
selector and the battle console `Ms_Gui_BattleConsoleProc`) is GS-packet
based and probably draws nothing on PC. That is not verified.
