# PC UI (`ffx-pcui`)

The PC port's own screens are Iggy (Flash) movies driven from C++
(`IggyMenu`, `IggyMenuManager`, `FFEscMenu`); the PS2 sphere grid screen
(`Abmap*`, data at `g_Abmap`) sits in the same part of `FFX.exe`. What is
ported is the state and data logic; calls into Iggy, PhyreEngine and
Direct3D stay original (glue).

## Iggy data values

`IggyDataValue`, 16 bytes, filled before `IggyMenu_callIggyAS3External`
passes arguments to ActionScript:

| Offset | Size | |
|---|---|---|
| 0x00 | 4 | type: 3 boolean, 4 number, 5 UTF-8 string |
| 0x08 | 4 | boolean: the byte, zero-extended |
| 0x08 | 8 | number: `f64` |
| 0x08 | 4 | string: pointer (not copied) |
| 0x0c | 4 | string: length without the terminator |

Setters, each a no-op on a null value:

- `iggyDataValueSet(v, int)` (`0x00a28d30`): number; the integer goes
  through an `f32` (`fild`, `fstp dword`, `fld dword`, `fstp qword`), so
  integers past 2^24 lose their low bits.
- `iggyDataValueSet(v, const char *)` (`0x00a28d70`): string, `strlen`.
- `iggyDataValueSet_00a28db0(v, bool)` (`0x00a28db0`): boolean.

## Iggy menu

| Offset | Size | |
|---|---|---|
| 0x04 | 5 × 0x14 | handler slots |
| 0x70 | 1 | enabled (`IggyMenu_setEnable`, `0x00a28ef0`) |

A handler slot: used byte at `+0`, then four words at `+4..+0x14`; the
fourth is the function called with the other three.
`IggyMenuHandlers_add(this, a, b, c, handler)` (`0x00a28e40`) takes the
first slot whose used byte is 0, stores the words and sets the byte to 1;
`IggyMenuHandlers_addCall(this, f, arg)` (`0x00a28df0`) stores
`(0, f, arg, 0x00a28c00)`, a trampoline that calls `f(arg)` (the key
handlers such as `onDefaultKey`, `0x0068f6b0`). Both return `al` = 1
over the upper bytes of their last argument, or `eax` = 0 when all five
slots are used.

## Sphere grid helpers

`g_Abmap` (`0x02305834`) holds the address of the sphere grid's data
(`g_AbmapData`, `0x016ad8b0`, 0x12fc0 bytes, set once by `InitLpamng` and
never cleared; `g_AbmapRunning` `0x01a85f70` says whether the screen
runs); offsets here, and `g_Abmap + n` below, are from that address.
Nodes of 0x28 bytes at `+0x808` (x, y `i16` at `+0`, `+2`, kind `u16` at
`+6`, count `i16` at `+2`), links of 0x14 bytes at `+0xa808` (the two node
indices at `+0`, `+2`; count `i16` at `+4`), kind sizes `i16` at `+0xf834`
(0x30 each), the node under the cursor `u16` at `+0x112fc`
(`AbmapSetHelpMessage`), the current character byte at `+0x115bc`, zoom
level byte at `+0x115cc`.

- `AbmapZoomScale()` (`0x00a56820`): 1, 0.5, 0.25, 0.125 for zoom levels
  0..3 (jump table), 1 otherwise; in `ST0`.
- `AbmapNodeRadius(node)` (`0x00a56f30`): `(size >> 1) + 3.0`, the shift
  arithmetic on 16 bits, the sum in `f64` stored as `f32`; in `ST0`.
- `AbmapRangesOverlap(a, b, c, d)` (`0x00a57000`): 1 when `[a, b]` and
  `[c, d]` overlap: `c > a` needs `b >= c`, `c < a` needs `d >= a`, equal
  or unordered starts give 1. Its caller `0x00a49270` passes two boxes' y
  ranges.
- `AbmapResetVectors()` (`0x00a57120`): the eight vec4 at
  `g_Abmap + 0x11520..0x115a0` from the emulated `r0` (zero, `g_Ee_Gpr`),
  then `w` = 1.0 in the first four; `eax` = `g_Abmap`.
- `AbmapReadPad(no_stick, pad)` (`0x00a57520`): the sphere grid's pad
  state, `eax` = 0:

  | Offset | Size | |
  |---|---|---|
  | 0x00 | 2 | held now (`TOMenuGetControlPad2`; with `no_stick` 0 the stick, `TOMenuGetControlPadAnalogHist(0, 0, 3, -1)` + 0x80 as a signed byte, adds 0x1000 below -0x40, 0x4000 above 0x40) |
  | 0x02 | 2 | pressed this frame (`~held & now`) |
  | 0x04 | 2 | held last frame |
  | 0x06 | 2 | repeat: pressed, or held 6 frames or more |
  | 0x08 | 2 | first: pressed, or every third repeat frame |
  | 0x0a | 16 | frames held per button, up to 6 |
  | 0x1a | 16 | repeat cycle per button, 0..2 |
- `AbmapTryChangePlayer()` (`0x00a58ec0`, Fahrenheit's name): unless a
  state is stacked (`+0x115b0`), pad edge bit 4 (`TkMenuSetPrevPlayer`,
  direction 1) or 8 (`TkMenuSetNextPlayer`, direction 2) at `+0x11672`
  changes character: direction `+0x115be`, previous `+0x115bd`, current
  `+0x115bc` (`TkMenuGetCurrentPlayer`, a byte; same character clears the
  direction, another sets `+0x116ac` = 1, `+0x116a8` = -1 and plays
  0x80000004), then `AbmapInitHoming(node at +0x110cc + 0x50 * current,
  0.25)`, `AbmapState_HomeOnNode` pushed over `+0x115a8` (into `+0x115b0`)
  when nothing is stacked by then, `AbmapCheckAchievements`,
  `AbmapMarkEmptyMenus`. Always ends with a tail call of
  `AbmapResetCursorCamera`, whose `eax` it returns.
- `AbmapFlagConnectedLinks(flag)` (`0x00a58df0`, Fahrenheit's name): for
  each node (count `i16` at `+2`) of a kind other than 0xffff whose record
  `MsGetExcelData(kind, [0x01a860e0])` has bit 0x8000 at `+0x10`, ORs the
  `flag` byte into `+0xe` of every link (`+0xa808`, 0x14 bytes: node `u16`
  at both ends, count `i16` at `+4`) touching it. `eax`: the node pointer
  past the last, 0 with no nodes.

### Name tags

Seven party members' name tags on the grid, 0x50 bytes each at
`g_Abmap + 0x11088 + 0x50 * chr`:

| Offset | Size | |
|---|---|---|
| 0x00 | 16 | position (the node's `i16` x, y as `f32`), 0, 1 |
| 0x10 | 16 | anchor, 0, 1 |
| 0x20 | 12 | three words from the caller |
| 0x2c | 4 | name (`TOGetSaveChrName`) |
| 0x30 | 2 | name width: `ftol(max(TOGetTextWidth(name, 1), [0x00b41d84]))`, a NaN or equal width kept |
| 0x32 | 2 | 16 |
| 0x3c | 4 | radius (`AbmapNodeRadius` of the node) |
| 0x40 | 4 | scale |
| 0x44 | 2 | node |
| 0x46 | 8 | box offsets (`i16`): horizontal, vertical, text, height |
| 0x4e | 1 | corner: bits 0-1 which, bit 2 the wide box |

- `AbmapInitPlyTag(chr, node, scale, a, b, c)` (`0x00a57f80`, name ours):
  fills the table's fields; the name and width only for `chr <= 6`
  (signed). Returns the tag.
- `AbmapPositionPlyTag(chr)` (`0x00a58080`): `AbmapSetupPlyTag(tag)`
  (which leaves box words at `0x02305804..0x02305834`), then the anchor:
  `x + cos(a) * r`, `y - sin(a) * r` (x87, stored `f32`) with
  `a = corner * 0x4000 + 0x2000` in `u16` turns (`g_pppSinTable`, cosine
  at `a + 0x4000`), the corner read before the call; the box offsets from
  the corner read after it: the words at `0x02305814`/`0x02305818` (bit
  2) or `0x0230581c`/`0x02305820` give vertical/horizontal, the vertical
  negated for corners 0 and 1, the horizontal for 1 and 2; the text
  offset is `[0x02305810]` for corners 0 and 3, else
  `-([0x02305830] + [0x0230580c])`; the height `[0x02305808]` for corners
  0 and 1, else `[0x02305804]`. Returns the tag.

## Pointer zones

Mouse and touch input on the PC screens (`GuiTouch_*`, names ours). The
update at `0x0068a3a0` resets the buttons, then for each pointer event
of the input device calls `GuiTouch_hover` (moves: kinds 0, 4, 5) and
`GuiTouch_handleEvent`. Counts mask off their top bit.

| Offset | Size | |
|---|---|---|
| 0x150 | 4 | hover regions |
| 0x154 | 4 | → regions, 0x150 bytes each |
| 0x158 | 4 | button groups |
| 0x15c | 4 | → groups, 0x1c8 bytes each |

A region: active byte `+1`, the hit rectangle index `+4` (-1 none), 32
rectangles of 10 bytes from `+0xe` (`i16` left, top, right, bottom). A
group: active byte `+1`, 8 buttons of 0x38 bytes from `+8`:

| Offset | Size | |
|---|---|---|
| 0x00 | 16 | left, top, right, bottom (`f32`) |
| 0x10 | 1 | this frame's event: 1 hover, 2 press, 3, 4 release |
| 0x14 | 1 | pointer id that pressed it |
| 0x15 | 1 | copy of `+0x10` |
| 0x16 | 1 | phase: 1 held, 2 released outside, 3 moved while held inside, 4 off |
| 0x17 | 1 | released this frame |
| 0x18 | 4 | press time (`graphicGetTime`) |
| 0x1c | 8 | release minus press position |
| 0x24 | 8 | press position |
| 0x2c | 8 | release position |

Event: `+8` x, `+0xc` y (`f32`), `+0x18` kind, `+0x1c` pointer id.
Tests are strict (`<`) on all four edges; any NaN misses.

- `GuiTouch_resetButtons` (`0x0068ab30`): clears `+0x10`, `+0x15`,
  `+0x17`; phase 3 or 4 becomes 0; phase 0 zeroes the time.
- `GuiTouch_hover(x, y)` (`0x0068b6d0`): `+4` of each active region.
- `GuiTouch_handleEvent(event)` (`0x0068b470`): first each button under
  the pointer: kinds 0/4/5 set `+0x10`/`+0x15` to 1; kind 1 records the
  pointer, phase 1, press position, sets 2 and the time; kind 2 sets 3.
  Then each button whose pointer id matches: kinds 0/4/5 set phase 3 if
  inside and held, else 4; kind 3 (release) moves phase 1 to 2 when
  outside, sets 4, `+0x17`, the end position and the drag.

`GuiTouch_update(this)` (`0x0068a3a0`, thiscall, name ours) is the
update: the pointer device (`0x00623c90(3, 0)`, `InputManager`),
`GuiTouch_resetButtons`, then each event of the device's ring (head at
the device's `+0x164`, each event's first word the next; the head ends
it): `GuiTouch_hover(x +8, y +0xc)` for moves (kind `+0x18` 0, 4, 5;
signed), `GuiTouch_handleEvent` for all.

`GuiTouch_initGroup(group)` (`0x0068a420`, fastcall) empties a button
group: `+0` (`u16`), `+4`, `+0x1c4` (`u32`) zero; in each button the
rectangle, `+0x10`, `+0x16`, `+0x18` and `+0x34` zero and the `u16` at
`+0x14` 0xff (no pointer); the drag fields stay.

## Speed-up booster

`SpdCtrl_ScaleElapsedTime` (`0x006f7340`, Fahrenheit's name) scales the
frame time while the PC booster is on, except where these say no (names
ours):

- `SpdCtrl_IsMapExcluded(map)` (`0x006f6fa0`): 1 for the maps at
  `g_SpdCtrlExcludedMaps` (`0x00b4bf74`: 0x3e, 0x163, 0x181), and for map
  0x118 outside battle (`MsBattleGetStatus` not 1) while
  `getScenerioFlag` is 0x71c..0x721 (asked only then).
- `SpdCtrl_IsMagicExcluded()` (`0x006f6ff0`): `al` = 1 when a magic file
  is loaded (`MagicFile_GetHandle` not -1) and its magic
  (`MagicFile_GetMagicId`) is 0x15b, 0x186..0x18d, 0x19b..0x19e, 0x1a9,
  0x1b7..0x1bd, 0x1bf..0x1c2, 0x1eb..0x1ef, 0x1f4, 0x2b9 or 0x2ba (two
  jump tables; signed range checks), unless `g_BtlWindowOpen` is set and
  `TOGetBtlWindowControlEnable()` returns 1. The upper bytes of `eax`
  are what the switch left (-1 with no magic file, the id less the range
  start when outside both tables, the id for 0x1b7..0x1bd, the control
  call's result), reproduced by the port.

## Item menu pieces

Three item menu functions the PC build placed among its UI code (names
ours; `ffx_pcui::item`):

- `MenuItem_ParseTargetKeys(t)` (`0x008c5320`): nothing for `t < 0`;
  else the message id `u16` at `0x00c5a0d8 + 4t` (Japanese,
  `TOGetFFXLangJmp` 0) or `0x00c5a120 + 4t` (the other languages),
  `TOMenuGetNameMes` of it, and `Menu_ParseItemKeys` on the string (a
  tail call; both void).
- `MenuItem_DrawRow(window, x, y, index)` (`0x008c9a70`): for `index` in
  `0..u16 window+0x30`: `TODrawMenuPlateXYWHType(x, y, rx2(740),
  ry2(60), 5)` (`rx2`/`ry2` are `graphicUiRemapX2`/`Y2`); then, when the
  signed byte `+0x45` is positive and `index` equals the `i16` at `+0x2c`,
  `TkMn2DrawCrossCmdCursor(x + rx2(160), y + ry2(4), 1)` (each sum stored
  as a float); then, when `g_TkMenuItemList[index]` byte `+2` is set,
  `DrawCrossMenuIconWeaponName2(MsGetSaveWeapon(id, &local), x, y, 0)`.
  The window bytes are read after the plate is drawn.
- `MenuItem_GetLinePos()` (`0x008c9b60`): `TkMn2SeqGetPos("p_linmline",
  0x0186a400)` and `("p_rinmline", 0x0186a404)`.

## rcui sea speed

`rcuiSeaAddUvSpd(axis, step)` (`0x00930c00`, name ours; no callers in the
image, among the `rcui` debug screens): the first time (`g_RcuiWork + 4`
is 0) it sets that word to 1 and the two floats at `g_RcuiWork + 0x2c`
and `+0x30` to 0; then `speed[axis] = speed[axis] + step / 10.0` (x87:
`fdiv` by the double, `fadd` of the float, one store; `axis` is not
checked) and `Yn_SeaSetUvSpd(speed[0], speed[1])`.

## Sphere grid cursor

The cursor's move and the node searches of the sphere grid's cursor
update (`0x00a58ff0`; names ours, `ffx_pcui::cursor`). Floats follow the
x87 code (53-bit arithmetic, rounded where stored).

- `AbmapReadCursorStick(move)` (`0x00a56bd0`): `move` is 4 floats;
  `move[1]`, `move[0]` = 0 first. The stick:
  `TOMenuGetControlPadAnalogHist(0, 0, 2, -1)` and `(0, 0, 3, -1)`, the
  low bytes less `0x80` as `x`, `y`. When either byte is outside
  `0x41..=0xbf` (`(b - 0x41) as u8 > 0x7e`): the acceleration (`f32` at
  `g_Abmap + 0x115e4`) goes up by the double 0.1 (stored, then at most 2)
  when `x² + y² > 0x3840`, else down 0.1 (at least 1); each axis past its
  dead zone (`> 0x40` less 0x40, `< -0x40` plus 0x40, else 0, byte
  arithmetic) gives `move[0] = x * 0.125 * accel`, `move[1] = 0.125 * y *
  accel` (the acceleration read back after its store); returns 1.
  Otherwise the d-pad (`g_Abmap + 0x1166c`): `0x8000` gives `move[0] =
  -1`, else `0x2000` 1; `0x1000` gives `move[1] = -1`, else `0x4000` 1.
  Nothing pressed clears the counter byte `g_Abmap + 0x115ca`; one axis
  alone increments it and, while it is below 2, zeroes the move (from 2
  it stays 2); both axes pass at once. `move[2]`, `move[3]` = 0, 1;
  returns 0.
- `AbmapFindNearestNode(dist, pos, filter)` (`0x00a56a40`) and
  `AbmapFindNodeInDirection(pos, dir, filter)` (`0x00a56860`, returns the
  node in `eax` though Ghidra says void) walk the nodes (`0x28` bytes from
  `g_Abmap + 0x808`, `i16` count at `+2`, the end `g_Abmap + (5n + 0x101)
  * 8`), skipping those without a kind (`+6` = `0xffff`) or refused by
  `filter(node)` (cdecl, none when 0). The offset is `(f32)(x - pos.x)`,
  `(f32)(y - pos.y)` from the node's `i16` position. Its length goes
  through the emulated VU0 as the PS2 code did: `vf10` (`0x00c8f830`)
  gets `(x², x² + y², x² + y² + 0², 1)` in place, `g_Vu0_Q` =
  `sqrt|sum|` (`_CIsqrt`), `vf10.x = vf00.x + Q` is the length; the
  scratch keeps the last node's values.
  - The nearest: the first node strictly below the best so far (from
    1e9, `0x00b7b70c`); `*dist` = the best; returns the node or 0.
  - In a direction: `dot = FFXVu0InnerProduct((dx, dy, 0, 1), dir)` must
    be above 0.5 and the length above 0; the score `dot / (len * len)`
    (the square kept at 53 bits) must be strictly above the best (from 0);
    returns the node or 0.

## Sphere grid panels

`AbmapPadCtrl()` (`0x00a583e0`, name ours, `ffx_pcui::panel`; only
caller `eiAbmCalc`, which reads no `eax`) drives the open list panel of
`g_AbmapPad` (`0x01a86108`): panels of `0x340` bytes, the open one's
index at `+0x2700` (`i16`, negative for none), the handler at `+0x2704`.
A panel's list: `+0x16` rows shown, `+0x18` cursor, `+0x1a` first shown,
`+0x1c` the first shown before a page flip, `+0x1e` count, `+0x23`
shown, `+0x24` flags, `+0x26` scroll animation (`u16`; the panel takes
no input while its low byte is set), entries of 12 bytes at `+0x40`
(byte `+4` locked).

- Repeating buttons (`g_Abmap + 0x11674`): when the list is longer than
  a page, bit 0 flips a page up while the first shown is above 0
  (first shown less a page, at least 0; the cursor moves as much;
  animation 3), else bit 1 a page down while a page fits below
  (`first < count - page`; first plus a page, at most `count - page`;
  animation 4); a flip ends the frame. Otherwise `0x1000` moves the
  cursor up (sound only when above 0; at least 0; scrolls with animation
  1), else `0x4000` down (sound only when below `count - 1`; at most
  `count - 1`; scrolls with animation 2 when `first + page <= cursor`).
- Pressed buttons (`g_Abmap + 0x1166e`): `0x20` chooses: a locked entry
  buzzes (`0x80000003`); else the cursor sound unless flag 8, the panel
  hidden (`+0x23` = 0), none open (`+0x2700` = -1) and
  `handler(panel, entry, cursor, 1)`. Else `0x40` cancels: flag 4 puts
  the cursor on entry 1 (cursor sound), else flag 2 closes the same way
  with `0x80000004` and `handler(..., 0)`, else the buzz.
- Sounds are `SndSepPlaySimple(0x80000001)` unless stated. `i16`
  arithmetic wraps; the comparisons are signed, some in 32 bits as the
  original does them.

## Sphere grid links

The outlines of the links between nodes (Fahrenheit's names;
`ffx_pcui::link`). Both normalise through the emulated VU0 as the PS2
code did: `vf09` (`0x00c8f810`) = offset + `vf00` (`vf00.z + 0` third),
`vf10` (`0x00c8f830`) gets the squares in place (`x²`, `y²`, `0·0`,
`x² + y²` over `vf10.y`... as in the node searches), `sqrt|sum|`
(`_CIsqrt`) + `vf00.x` over `vf10.x` is the length, `Q = vf00.w /
length` (`g_Vu0_Q`), the unit `vf09 * Q` over `0x00c8f820`. The scratch
keeps the last normalisation.

- `AbmapCalcLinkPointsStraight(out, a, b, ra, rb, kind)` (`0x00a581f0`):
  `*kind` = 2; `u` the unit of `b - a`; `a += ra u`, `b -= rb u` (both
  written back); `out` gets `a, (uy, -ux), (-uy, ux)` then the same at
  `b` (12 floats); returns `out + 0x30`.
- `AbmapCalcLinkPointsCurved(out, a, b, c, ra, rb, kind)` (`0x00a57710`):
  around the centre `c`: `ang = _CIatan2` of `a - c` and `b - c` (stored
  as floats), `R1 = |a - c|`, `R2 = |b - c|` (VU0 lengths). `diff = ang2 -
  ang1` (float) brought within ±pi when `ang1 <= ang2` and `diff > pi`
  (less 2pi) or otherwise `diff < -pi` (plus 2pi), pi being `f32` pi as a
  double (`0x00b92288`, `0x00b39378`, `0x00b5c008`). For `diff > 0`:
  `start = ang1 + ra/R1`, `sweep = diff - ra/R1 - rb/R2`, else `start =
  ang1 - ra/R1`, `sweep = ra/R1 + diff + rb/R2` (stored once each). `n =
  clamp(i16(ftol(|(R2 + R1) sweep| / 20)), 2, 6)`, `step = 1/(n + 1)`,
  `dang = sweep step`, `drad = (R2 - R1) step`. Points: `a`, then `n + 2`
  points at radius `R1 + k drad` and angle `start + k dang` (each stored)
  from `g_pppSinTable` (index `ftol(angle * 32768 / pi) & 0xffff`, sine
  `>> 4`, cosine `+ 0x4000` first), then `b`. For each of the `n + 2`
  inner points: the units from the previous point and to the next one
  (normalised without storing `Q`), summed, normalised; the row is
  `(point, (uy, -ux), (-uy, ux))`. `*kind = n + 2`; returns the end of the
  rows (the caller `0x00a5a8e0` returns it).

`AbmapPadActivateHandler` (`0x00a56160`, name ours) is the handler of the
panel that asks whether to keep nodes just activated: see its `ffx.sym`
line and `ffx_pcui::panel::bridge::activate_handler`.

## Movie camera tracks (`g_CameraData`)

`LoadCameraData(movie)` (`0x006f6dc0`, Fahrenheit's name), called by
`PhyreScene_fieldMapLoad` for the four maps whose movie plays over the 3D
scene (map 0x1f20 movie 0x2e, 0x220 0x48, 0xc04 0x20, 0xa6c 0x46; any
other map calls `UnloadCameraData`). The file is
`/FFX_Data/GameData/PS3Data/Video/<movie>.dat` (decimal), read in
0xa8-byte records, one per movie frame, into a zeroed `operator new` block
of fixed size: 0x38658, 0xfff0, 0x3ba30, 0x29388 bytes; the block's size
in words goes to `g_CameraDataWords` (`0x00c38e18`), which the frame code
at `0x0076ee38` divides by 42 for the frame count. Reads stop at the
first one that does not return a full record; nothing checks the block's
end. Port: `ffx_pcui::camera`.

## The world map window

`MenuWorldMap_Draw_008e2b60` is the draw callback `MenuWorldMap_OpenWindow`
(`0x008e2d60`) stores at `+0x10` of `g_TkMenuWorldMapWindow`; `+0x64` is the
fade alpha (`Menu_FadeStep` moves it by `+0x68`). Only at alpha 0x80 does it
draw the map (place `"scene30"`, the marker, at half the map marker's
coordinates, y 16 higher), the title plate and the save's dictionary name.
Port: `ffx_pcui::worldmap`.

## Panel lists and the free cursor

`AbmapPadDrawList_00a58900(panel, dx)` draws one list panel of
`g_AbmapPad` (the pass `0x00a58660` slides panels 7 and 8 in by `dx`):
rows of 0x14 pixels through the panel's row callback `+0x38`
(`cb(panel, entry, index, x, y)`, 12-byte entries from `+0x40`), in `+0x22`
columns, the scroll animation `+0x26` (1/2 one row, 3/4 a page) stepped
by `+0x27`. Its sym line has the offsets. Port: `ffx_pcui::panel::bridge::draw_list`.

`AbmapFreeCursorStep_00a58ff0(filter)` moves the free cursor one frame
(the cursor position `g_Abmap + 0x112b8`, its radius `+0x112f4`, the node
under it `+0x112fc`). It is called from code Ghidra left as labels
(`AbmapState_ChoosingMoveTarget_00a44ef0`), so the dump's `calls.tsv` shows
no caller: search the disassembly for `call 0x...` before calling a function
unreachable. Port: `ffx_pcui::cursor::bridge::free_cursor_step`.

## Input pass, Iggy viewport, help callbacks

`Input_UpdateAll_00630e80` runs the PC input objects once a frame (input
manager, pointer zones, Iggy input, then the menu manager by tail call)
unless the word at `0x0133c930` is set. `IggyMenuManager_ApplyViewport_00a265a0`
hands every menu the manager's viewport with y counted from the bottom
(`screen h - y - h`). The sphere grid panels' help callbacks are
`AbmapPadMenuHelp_00a570a0` (menu text help) and `AbmapPadItemHelp_00a57040`
(item help through the item's help id `+0x5d`, 0xff for none); the item one
uses its own `entry` argument slot as the strings word. Ports:
`ffx_pcui::input`, `ffx_pcui::menus`, `ffx_pcui::panel`.

## Map name overlay, dynamic geometry shaders

`MapNameText_Show_006bb480(this, show)` is a member of the PC text overlay:
the `TextUtil` at `+0x114` is enabled when `show` and the line flag `+0x110`
are set; with `show` it gets the map name (`yiGetMapName` into `+8`) and
lines 2, 1, 0 (`0x006b6ef0` into a 0x100-byte buffer, then
`TextUtil_changeLine`). Port: `ffx_pcui::mapname`.

Two `ClassDynamicGeometry` vtable slots, `0x006a4800` and `0x006a48d0`, look
up the geometry's shader in `VfxShaderManager` by its key `+0x3c` (then by
8 or 0) and hand it to `0x006a46e0`; the first sets the scene flag
`g_PhyreScene + 0xf9c6` for maps 0x10a, 0xdf, 0xcd, 0xdd, the second takes
the shader's name from the material path after `"GL/"`. Both pass a name
buffer the first never fills (stack garbage in the original). Port:
`ffx_pcui::dyngeo`.

## Esc menu pop-ups, Iggy viewport setter

The Esc menu's pop-ups are queued handlers (`IggyMenuHandlers_addCall`):
`FFEscMenu_ShowQuitPopUp_0068fb20` (for `EscMenuQuit`) and the settings
pages' "incomplete" pop-ups `FFEscMenu_ShowKeyIncompletePopUp_00701470`
and `FFEscMenu_ShowPadIncompletePopUp_00701c50`. Each builds 16-byte
`IggyDataValue`s and calls `showPopUpWithBtn` through
`IggyMenu_callFlashFunction_3_0068ddd0` / `_5_0068def0`, which take the
values by value (14 and 22 stack words: menu, name, then four words per
value). Texts are localised (`graphicGetLocTextWithLength`) and passed
through `LocText_ConvertLineBreaks_006e9700`, which turns `@el@` into a
line break; the incomplete pop-ups use the 0x110-byte `LocString`
(`0x0068e180` load, `0x0068e270` value at `+0x100`). The quit pop-up then
puts its answer callback `0x0068fcf0` at `g_FFEscMenu + 0x10c`. Word 1 of
each value (and word 3 of a boolean) is never written: the original
passes stack garbage there, the port whatever its frame holds.

`IggyMenuManager_SetViewport_00a26a20(this, w, h)` fits the menus to the
screen: with `r = f32(f32(w) / f32(h))` against `g_IggyTargetAspect`
(`0x00c6b270`), equal aspects give `(0, 0, w, h)`, a wider target
letterboxes (`k = f32(r * 0.5625)`, height `ftol(k h)`, offset
`ftol((1 - k) h * 0.5)`), anything else (NaN too) pillarboxes
(`q = f32(a * (1 / r))`, width `ftol(q w)`, offset `ftol((1 - q) w * 0.5)`).
It calls `IggyMenuManager_ApplyViewport_00a265a0` only when one of the six
words `+0x18..+0x2c` changes. Port: `ffx_pcui::menus`.

## Movie audio

`PVideoPlaybackWin32_AudioRead_00a27170(player, out)` fills the FMOD
stream (read callback `0x00a27ee0`) with `+0x2a4` interleaved 16-bit
samples per channel (`+0x184` channels): Vorbis blocks from
`vorbis_synthesis_pcmout` (`+0x1b0`), each float as
`ftol(floor(f32(x * 32767 + 0.5)))` clamped to `-0x8000..0x7fff` (a clamp
prints `"Clipping in frame %ld"` with `+0x1f0` on `stderr`); without
decoded samples it feeds queued packets (`+0x80`) to `vorbis_synthesis`
and `vorbis_synthesis_blockin`, counting them in the `u64` at `+0x178`.
It stops early when `+0xd8` is 1 and does nothing when `+0x2a8` is set.
Port: `ffx_pcui::video`.

## Iggy calls

What `FFX.exe` asks of `iggy_w32.dll` for the PC screens (M5 pilot,
2026-10-27). Static: `tools/iggy-names.py` (every name the game hands its
Iggy wrappers, by call site). Run time: the hook's Iggy call log
(`FFX_IGGY_LOG=<file>`, `crates/ffx-hook/src/iggy_log.rs`,
`tools/replays/run-all.sh --iggy-log`), which wraps 40 of the 41 imports
(not the varargs `IggyGDrawSendWarning`) and the AS3 callback, and notes
the harness's screenshots in the same sequence.

**Movies.** `IggyMenu_ctor_00a288f0(path, x, y, w, h, flags)` reads the
`.swf` from the archive and creates the player from memory
(`Iggy_createPlayer_00a3e4f0`: `IggyPlayerCreateFromMemory` at
`0x00a3d91d`, `InitializeAndTickRS`, `Play`, `Properties`). The pilot's
screens:

| Screen | Movie | Opened by |
|---|---|---|
| PC menu (Esc) and its pages | `escmenu.swf` (1280x720, 30 fps, 1 frame, AS3) | `PhyreScene_initScene` `0x0065f450` |
| pause | `pausemenu.swf` | `PhyreScene_initScene` |
| save and load lists | `saveload_jp.swf` for every language but Korean (9: `_kr`) and Chinese (10: `_ch`), English included; then `SetLanguage("JPN")` | `SaveLoadMenu_open_00702a80` |
| tips; the only font | `box.swf` (`BOX%s.swf`), `TBUDGothic Std B` | `0x006e85f0` |
| start-up logos | `OpeningScreen.swf` (1920x1080), callback `Finish` | `PhyreScene_beginRenderOpeningScreen` |

The title menu (New Game / Load) is not Flash: it is the PS2 menu code;
no Iggy player draws on the title.

The logos (Square Enix, Virtuos, CRI, Dolby) are that one movie.
`PhyreScene_beginRenderOpeningScreen` (`0x006579d0`) registers
`PhyreScene_onOpeningScreenFinish_00652400` for its `Finish` callback
(`push 0x00652400` at `0x00657a08`) and sets `g_PhyreSceneOpeningPlaying`
(`0x00ccb9c2`); the callback only clears that byte. `graphicInitScene`
(`0x006416c0`) loops `PInput_Update` and `PhyreScene_renderOpeningScreen`
while `PhyreScene_isOpeningScreenPlaying` (`0x00660400`, `mov al,
[0x00ccb9c2]`; its only caller, `0x0064185a`) answers 1, then deletes the
player (`PhyreScene_deleteIggyMenu_0065b750`). A hook that returns 0
there skips the logos; the player is still created and deleted, unseen
(ffx-demaster `docs/patches.md`, run under Fahrenheit; the harness clears
the byte instead, `docs/host.md`).

**AS3 functions the game calls** (`IggyMenu_callIggyAS3External`
`0x00a28ba0`: `IggyPlayerCreateFastNameUTF8` at `0x00a28bcc`, then
`IggyPlayerCallFunctionRS` at `0x00a28be7`, on the main thread; arguments
are `IggyDataValue`s, see above; the result is never read). These are the
names the movies register with `ExternalInterface.addCallback`.

- `escmenu.swf`, at start-up: `SetLanguage(s)` ("INT" for English;
  `FFEscMenu_setLanguage_0068f400`), `setHomePage(5 s)`,
  `setSysSettingPage(3 s)`, `setAudioPage(s)`, `setVideoPage(s)`,
  `setKeyBindingPage(2 s)`, `setKeyboardPage(3 s)`,
  `setControllerPage(2 s)`, `setControlBar(3 s)`, `setSubTitle(4 s)`,
  `setMouseVisible(b)` (`FFEscMenu_initializeMainSettingPage`);
  `addVideoPageItem(n index, s kind, s label, s value, ref options, n)`
  (12 rows; the options are a string array: `IggyValueRefCreateArray`,
  `IggyValuePathFromRef`, `IggyValuePathMakeArrayRef` / `SetArrayIndex`,
  `IggyValueSetStringUTF8RS` per entry; `IggyStringArray_ctor_006fcbc0`),
  `videoSettingMSAAHDAOPopUpMessageInit(b, s, s)`,
  `addAudioPageItem(n, s, s, s, n max, s callback)`,
  `addControllerPageItem(n, s, s, s, s, s)`,
  `addKeyboardPageItem(n, s, s, s, s, s, s, s)`,
  `addSpecialFeaturePageItem(n, s, s, s, s)`,
  `addChangeParaPageItem(n, s, s, s)`.
- `escmenu.swf`, while open: `setEnableChangePara(b)`,
  `setEnableSpecialFeature(b)`, `setEnableKeyBindings(b)`, `showEscMenu()`,
  `onEscClose()`; the keys as calls: `keyUp()`, `nextItem()`,
  `prevItem()`, `confirmSelect()`, `onCancelKey()`, `onConfirmKey()`,
  `onDefaultKey()` (`FFEscMenu_update` `0x0068ffb0`); and `setHelpText(s)`,
  `setKeyBinding(..)`, `showPopUpWithBtn(..)`, `showPopUpStd(s)`,
  `changeSelectedBtn()`, `hidePopUpStd()`, `hidePopUpWithBtn()`.
- `saveload_jp.swf`: `setMouseVisible(b)`, `showSaveLoad()`,
  `SetLanguage(s)`, `clearSaveLoad()`, `showPopUpStd(s)`,
  `addSaveLoadItem(n index, s slot, s place, s date, s name, s play time,
  s, s, s party "_<n>", s thumbnail "m<n>", s label, s)`,
  `setSaveLoadHelpText(s, s count)`, `setSaveLoadFocus(s index)`,
  `hidePopUpStd()`, `showPopUpWithBtn(s, s yes, s no, b)`,
  `changeSelectedBtn()`, `hidePopUpWithBtn()` (`SaveLoadMenu_open_00702a80`
  and the `SaveDataMachine_*` helpers from `0x00702cd0`).
- Others: `TipSystem` `OnPlay(n)`, `SpdCtrl` `OnEnable()` / `OnDisable()`,
  pause `showPause(b)` / `hidePause()`.

**AS3 calls into the game.** One callback for all players
(`IggySetAS3ExternalFunctionCallbackUTF8` at `0x00a26466`, in
`IggyMenuManager_init_00a262e0`): `IggyMenuManager_callback_00a260f0`
(stdcall(user, player, call); the call is the name pointer and length, the
argument count at +8, `IggyDataValue`s from +0x10) hashes the name (DJB)
and runs every handler registered for that name and player
(`IggyMenu_addCallback_00a28e90`, `IggyCallbackTable_add_00a266b0`); it
returns 1. Names: `EscMenuResume`, `EscMenuQuit`, `EscMenuOnConfirmKey`,
`EscMenuVideoSettingRefresh`, `EscMenuAudioSettingRefresh`,
`EscMenuKeyboardSettingRefresh`, `EscMenuControllerSettingRefresh`,
`EscMenuStartKeyEditing`, `EscMenuStartControllerEditing`,
`EscMenuHelpTextRefresh` (an array of two numbers, page id and index, read
with `IggyValueRefFromTempRef` and `IggyMenu_getArrayS32_00a28b20`; the
game answers by calling `setHelpText`), `EscMenuButtonClick`,
`EscMenuPopUpConfirmed`, `EscMenuKeyboardSettingIncomplete`,
`EscMenuControllerSettingIncomplete`, `EscMenuOnDefaultKey`,
`playEscSound(s)` ("change", "click", "cancel": the game plays the sound)
(`FFEscMenu_registerCallbacks` `0x0068fd40`); `ExitAudioMenu(n)` and the
four volume callbacks (`FFEscMenu_registerAudioPreviewCallbacks`);
`getLocByStr`, `getLocById`, `getFontBitmapSuffix` (players opened by
`IggyPlayerOpen_006e93f0` / `IggyPlayerOpenScaled_006e9250`: the answer is
a string put into `IggyPlayerCallbackResultPath` with
`IggyValueSetStringUTF8RS`); `Finish` (opening); `Hide` (button icons).
`saveload_jp.swf` makes no external calls: the save/load machine reads the
keys itself and drives the list by calls.

**Input.** Keys reach the movies only as the AS3 calls above. The mouse:
each frame `IggyMenuManager_dispatchMouse_00a26ce0` builds
`IggyMakeEventNone` + `IggyMakeEventMouseMove(x, y)` (and `MouseButton`
1-6 / `MouseWheel` from `IggyMouseQueue_update_00a25ab0`), and
`IggyMenu_handleMouseEvent_00a28c10` dispatches it
(`IggyPlayerDispatchEventRS`) to each enabled menu; event type 7 is a
move. Harness games keep the cursor far off screen (-32108, -32131).

**Display, viewport, ticking.** The movies are 1280x720 at 30 fps
(`IggyPlayerProperties`: width, height, the frame rate twice as `f32`).
`IggyMenuManager_SetViewport_00a26a20` fits the menus to the window
against `g_IggyTargetAspect` (above); each draw sets
`IggyPlayerSetDisplaySize` (1280x720 in the harness) on the render thread.
A queued draw (`IggyMenu_Draw_00a28eb0`, `IggyPlayer_QueueDraw_00a3d9b0`,
command `0x00a3d6d0`) runs `while IggyPlayerReadyToTick: IggyPlayerTickRS`
(`0x00a3da30`, `0x00a3da3c`), `SetDisplaySize` (`0x00a3dab2`),
`GetBackgroundColor` (`0x00a3dac4`) and `IggyPlayerDraw` (`0x00a3dafe`).
The game updates 30 times a second, so a visible menu ticks once per
update (3,001 ticks over 3,000 updates of the PC menu in the pilot);
hidden menus are not drawn and do not tick. `GotoFrameRS` is never called
on these screens.

## The 19 movies

`ffx_data/gamedata/ps3data/flash/` (WP12, 2026-11-12). "Offers" are the
`addCallback` names with their argument counts (`swf-abc`), "calls" the
`ExternalInterface.call` names. Replays: which ones open the movie.

| Movie | Opened by | Offers / calls | Replays |
|---|---|---|---|
| `escmenu.swf` | `PhyreScene_initScene` | 38 (pages, items, keys, pop-ups) / 10 `EscMenu*`, `playEscSound`, `ExitAudioMenu` | iggy-menus (all pages), iggy-lang-kr/ch |
| `pausemenu.swf` | `PhyreScene_initScene`; shown by `Pause_Update` (`showPause("pause"/"pausa")`) | `SetLanguage`, `showPause/1`, `hidePause` / `playEscSound` | created in every replay, shown by `tools/replays/pause-menu.txt` (Start on the field: `Atel_CheckPause` -> `Pause_Enter`; `TkMenuStart` -> `Pause_Request` is the other way in) |
| `saveload_jp.swf` (every language but kr, ch) | `SaveLoadMenu_open_00702a80` | 12 / `playEscSound` | menu-save, iggy-menus 11-12 |
| `saveload_kr.swf`, `saveload_ch.swf` | the same, languages 9, 10 | the same | iggy-lang-kr, iggy-lang-ch |
| `box.swf` (`BOX%s.swf`; the font) | `0x006e85f0` (TipSystem) | `OnPlay/2` / `Hide` | created everywhere; a tip played by iggy-hud |
| `box_kr.swf`, `box_ch.swf` | the same, kr, ch | the same | iggy-lang-kr, iggy-lang-ch |
| `openingscreen.swf` | `PhyreScene_beginRenderOpeningScreen` | - / `Finish`, `getLocByStr`, `getFontBitmapSuffix` | boot, menu-browse |
| `chocobo.swf` (autosave, 50x50 at 1220,660) | `IggyPlayerOpenScaled_006e9250` | - | event-besaid, event-agency |
| `speed_2.swf`, `speed_4.swf` | `IconPanel_showIcon` 0, 1 (`SpdCtrl_Tick`, F1) | `OnEnable`, `OnDisable` | iggy-hud |
| `invincible.swf` | icon 2 (F2) | - | iggy-hud |
| `enemy_0.swf`, `enemy_1.swf` | icons 3, 4 (F3) | - | iggy-hud |
| `autobattle.swf` | icon 5 (F4) | - | iggy-hud |
| `autobattle_disable.swf` | icon 6: never (no `IconPanel_showIcon(6)`, `refs.py` lists 7 calls with 5, 2, 3/4, 0, 1, 9, 8) | - | none: dead |
| `freecamera.swf`, `time_stop.swf` | never: `SetFields_006f7700` stores their paths at `+0x3c`/`+0x40` and overwrites both with the icons' position bytes; `FreeCamera_handleInput` asks for icons 8 and 9, which `IconPanel_showIcon` refuses (`i < 7`) | - | none: dead |

## How Iggy draws

GDraw, Iggy's D3D11 back end, is game code in `FFX.exe`
(`gdraw_d3d1x_shared.inl` in its strings; ported in M4:
`ffx_pcore::p5_gdraw_device`, `ffx_glue_other::h4b_*`). The facts below
come from its machine code and shaders (`tools/swf-pilot/gdraw-facts.py`,
`tools/swf-pilot/gdraw-shaders.sh`) and from a pilot run with the Iggy call
log noting GDraw's calls (`FFX_SWF_PILOT_RUST=1 tools/swf-pilot/record.sh`:
the AA ramp, textures, the first 4,000 draw states and 64 vertex buffers).

- **Target.** The menus draw straight into the game's back buffer
  (`IggyMenuManager_Render_00a267f0`, no depth), after the scene:
  RGBA8, one sample in the harness. GDraw has two rasterizer states
  (`+0x7ac`: solid, no culling, scissor; multisampling off and on) and
  picks the second only when the bound target is multisampled (`+0x790`,
  from the view's description in `gdraw_setRenderTargetView_00a38300`).
  No internal resolution scale: the display size is the window's
  (`IggyPlayerSetDisplaySize`, 1280x720 in the harness). Offscreen targets
  for filters are RGBA8 at screen size (`gdraw_allocRenderTarget_00a3b610`),
  masks use a D24S8 depth-stencil (`gdraw_createDepthBuffer_00a3b840`).
- **Shape and outline edges: no MSAA, a 1-pixel fringe.** Shapes come in
  vertex format 1 (`float2` position, `int16x4`: AA coordinate, offset
  x, y). Every edge vertex is doubled: the outer copy has AA coordinate 8
  and an offset of half a pixel outwards, the inner copy 24 and half a
  pixel inwards; interior vertices have 32 and no offset. The vertex
  shader (`vs_4_0`, hash `3ed98be438f1788c`) scales the offset (`/64`)
  through `x_off` and the world matrix so it is half a screen pixel at any
  scale, and passes `aa/32` on. Every pixel shader multiplies its colour by
  texture 7 sampled there: a 2x1 RGBA texture (transparent, opaque white;
  `gdraw_createRowTexture_00a3a9f0`, the texels Iggy hands over) with the
  linear clamp sampler, so alpha runs linearly 0 to 1 across the band from
  half a pixel outside to half a pixel inside the edge (0.25 and 0.75 are
  the two texel centres). That is the coverage of a 1-pixel box filter.
  Bitmap draws (formats 0 and 2: texgen or explicit UVs) pass AA 1: no
  fringe.
- **Bitmaps.** RGBA8 textures (`gdraw_makeTextureBegin_00a3a070`, format
  0; format 1 would be R8) with a full mip chain (flag bit 0; each level
  the 2x2 average of the one above, `op_texels_mip_00a384d0`). Samplers
  (`GDraw_createDeviceObjects_00a34cc0`): filter `MIN_MAG_MIP_LINEAR`
  (index 0) or `MIN_LINEAR_MAG_MIP_POINT` (1), address modes CLAMP, WRAP,
  MIRROR, CLAMP (`0x00b7a894`), LOD bias 0, MinLOD 0, MaxLOD `FLT_MAX`,
  anisotropy 1. Every one of the pilot's 4,000 logged draws used index 0,
  CLAMP: the SWF's smoothing flags do not matter. The game's text is
  bitmap glyphs (89 and 107 pixels high) drawn minified, hence trilinear
  and soft.
- **Blending.** Premultiplied alpha: blend state 1 (`ONE`,
  `INV_SRC_ALPHA`) for every logged draw; the table `0x00c85ab0` also has
  opaque, multiply (`DEST_COLOR`, `INV_SRC_ALPHA`) and add (`ONE`, `ONE`).
- **Filters.** Blur (`0x00a36490`, passes `+0x14` of the filter; each
  direction by `0x00a36590`): a box of the exact fractional width, its
  taps sampled in bilinear pairs (weight `2/w`, the end taps fractional),
  up to 9 per pass (shaders `0x00c842b8`, `tap[9]`), wider blurs first
  downsampled; float sums written to RGBA8 targets. Glow and drop shadow
  (the filter shaders `0x00c806d8`): `min(blur.a * strength, 1) * colour`,
  composited with the source; the result goes back to the screen as a
  textured quad (format 2).

## Ruffle (M5 pilot)

`crates/ffx-swf` plays the same movies with Ruffle (a pinned dependency,
MIT OR Apache-2.0; no Ruffle code copied). `iggy-replay` replays a call
log; `swf-compare` builds the comparison page
(`~/ffx-work/m5/swf-pilot/index.html`). The mapping:

| Iggy | Ruffle |
|---|---|
| `IggyPlayerCreateFromMemory` | `SwfMovieData::from_data`, `PlayerBuilder` with a wgpu `TextureTarget`, transparent window mode |
| `IggyPlayerCallFunctionRS(name, args)` | `Player::call_internal_interface` (the `addCallback` names); string arrays (type 9 refs) become `Value::List` |
| AS3 callback | an `ExternalInterfaceProvider` answering the recorded result strings (`iggy-replay`), or live (`Answers::live`: `ffx-host` runs the game's callback while the movie waits, docs/host.md "Iggy") |
| `IggyPlayerTickRS` | `Player::tick(1/fps)` (one frame, timers by the same time) |
| `IggyPlayerSetDisplaySize` | `set_viewport_dimensions` |
| `DispatchEventRS` mouse move | `PlayerEvent::MouseMove` |
| `DispatchEventRS` mouse button (types 1-6) | `PlayerEvent::MouseDown`/`MouseUp` (left, right, middle) at the last move's place |
| `DispatchEventRS` mouse wheel | `PlayerEvent::MouseWheel` (`MouseWheelDelta::Lines`, the game's value: AS3's `delta`) |
| `IggyPlayerDraw` | `render` + `capture_frame` (straight alpha), or `capture_premultiplied` (the target's premultiplied bytes, which `ffx-host` composites with `GDraw`'s blend) |

Mismatches found (round 2, 2026-10-27, measured: `tools/swf-pilot/measure.sh`):

- **Mipmaps** (the main one). The movies' text is not font text: the
  AS3 code builds it from bitmap glyphs (`escmenu.swf` has 1,027 bitmaps
  107 pixels high and 111 of 89; `saveload_jp.swf` 425 and 104), drawn at
  about a quarter of that size. GDraw gives every bitmap a full mip chain
  and samples it trilinear (below); Ruffle uploads one level and samples
  bilinear, so the minified glyphs and portraits alias: the "too sharp,
  with steps" look. Mipmapped bitmaps (Ruffle fork, `GDRAW_MIPMAPS`) bring
  the PC menu from 3.2% to 0.9% of pixels off by more than 8 levels and
  the save list from 12.8% to 0.75%.
- Fonts: the movies name `$NormalFont` / `$TitleFont`, and the pilot
  registers `box.swf`'s DefineFont3 under those names (`stage::GameFont`),
  but the pilot screens draw the same with or without it (their text is
  bitmap glyphs).
- Bitmap smoothing: Iggy smooths every bitmap; Ruffle follows the fill
  flags. Forcing it (fork, `FORCE_BITMAP_SMOOTHING`, or
  `patch::smooth_bitmap_fills` on the SWF) changes little here (3 fills in
  `escmenu.swf`, none in `saveload_jp.swf`).
- Blur: Ruffle truncates each blur pass to 8 bits (`floor`, as Flash
  Player does); GDraw sums its taps in floats and the RGBA8 target rounds.
  The fork rounds; a small gain on the text outlines (glow, blur 3.5).
- Edges: GDraw's analytic 1-pixel fringe (below) against Ruffle's 4x
  MSAA. Stage quality (low to 16x16) and supersampling change the numbers
  little once the bitmaps are mipmapped; supersampling makes them worse,
  because the glyphs are then less minified and take finer mip levels.
- `getTimer` reads the wall clock (`Instant::now`). The menus' tweens and
  key handling use it: an unpaced replay that rendered slowly (4x
  supersampling on llvmpipe) took another menu path (Special features
  instead of System setting). The fork's `DETERMINISTIC_GET_TIMER` reads
  the timers' clock (the sum of the `Player::tick` times), so a replay or
  a lockstep game sees the same times at the same frames.
- The first frame after `showEscMenu`: Iggy already draws the page,
  Ruffle one tick later.
- Ruffle needs `ExternalInterface` available (a provider set), or the
  movies' `addCallback` calls do nothing.
- **Argument counts** (WP12, 2026-11-12). Iggy runs an AS3 function the
  game calls with whatever it passes; Ruffle, like Flash Player, throws
  `ArgumentError` #1063 when a required argument is missing or one too
  many arrives. `FFEscMenu` calls `addChangeParaPageItem` with 4
  arguments (index, kind `spinnerButton`, label, button text) and
  `escmenu.swf`'s `EscPage.addChangeParaPageItem(int, String, String,
  String, initData:Array)` declares 5 without defaults: under Ruffle every
  call threw, and the Change parameters page drew no rows (iggy-menus shot
  9). `ffx_swf::abc` reads each movie's `DoABC` with Ruffle's `swf` crate
  and finds the method each `ExternalInterface.addCallback("name", f)`
  hands over (the class whose method makes the call, `f`'s name; two
  classes have a `confirmSelect`, the offered one is `EscPage`'s with no
  parameters); `Stage::call_values` fills missing required arguments with
  `undefined` (the parameter type coerces it: `null` for the `Array`) and
  drops extra ones. Shot 9 offline: 38,712 -> 1,151 pixels off by more than
  24 levels, the three rows and their Get buttons drawn. No other call in
  the iggy-menus, boot and menu-save logs needs fitting.
- **Text positions** (WP12). `BitmapTextField.text` places each glyph
  clip at `x = int(x + glyph.width - _offsetX)`; Flash and Ruffle report
  `width` from bounds rounded to twips, Iggy in floating point, so a
  truncation flipped here and there and lines drifted by a pixel (shots 7
  and 8). Fork switch `IGGY_FLOAT_BOUNDS` (getters and the `width` /
  `height` setters' scale).
- **Filtered objects** (WP12). Ruffle (like Flash Player) draws an object
  with filters (the labels' glow) into a cache whose origin is the
  object's whole-pixel bounds, dropping its sub-pixel position; `GDraw`
  draws it into a screen-sized target at its exact position. Labels sat
  0.1-0.4 px lower (measured by sub-pixel correlation). Fork switch
  `IGGY_FILTER_PHASE` keeps the phase inside the cache.
- **Stage quality** (WP12): with both switches, `low` (one sample, as
  `GDraw` has no MSAA) beats Ruffle's 4x MSAA: 9,148 against 12,029
  pixels off by more than 24 levels over iggy-menus 1-9 and the pilot's
  nine screens.
- `stage::gdraw_like()` + `Render::gdraw()` (`ffx-host`, `iggy-replay
  --gdraw`) turn all of this on. Offline, pixels off by more than 24
  levels, before (round 2 switches) -> after: iggy-menus 1: 4,053 -> 3;
  2: 1,456 -> 3; 3: 4,444 -> 2,005; 4: 2,310 -> 288; 5: 1,780 -> 273; 6:
  1,301 -> 3; 7: 9,797 -> 46; 8: 15,507 -> 51; 9: 38,712 -> 3; the pilot's
  save list 3,373 -> 179, its pop-up 8,863 -> 3,960. Left: thin outlines
  (the Audio page's volume bars, the pop-up's frame), `GDraw`'s 1-pixel
  analytic edge fringe that Ruffle's tessellator has no counterpart for.
- **Vector movies** (2026-12-02, claude/ruffle). `chocobo.swf` (the
  autosave icon, 50x50 at 1220,660) has no bitmap: 11 `DefineShape`s with
  one radial-gradient fill each, 3 morph shapes, no stroke, no text, drawn
  at 0.3144 scale in 8 frames of one sprite. devsave-109-sin shot 2 caught
  it (1,092 pixels, 306 off by more than 24 levels, x 1226..1262, y
  661..707; the animation frame, tick count (58) and position (+0,+0,
  found by matching) agree with the original, so it is rasterization).
  Offline (`iggy-replay <the original's devsave-109-sin Iggy log> <out>
  --gdraw --quality <q> [--ss <k>] --dump chocobo`, one run per setting, the
  box compared with the original's shot 2 by a script; the
  scene under the icon recovered from the Rust frame), pixels off by more
  than 24 levels / mean absolute level per channel over the 63x77 box:
  stage quality `low` (what `GDraw`-like plays with) 307 / 3.06; `medium`
  (2 samples) 257 / 2.56; `high` and `best` (4) 207 / 2.14; `8x8` and
  `16x16` (8: Ruffle's most) 184 / 1.99; supersampling with `low` 2x 226 /
  2.39, 4x 226 / 2.34, 8x 240 / 2.36; with `high` 2x 202 / 2.18, 4x 232 /
  2.29; with `8x8` 2x 205 / 2.16; no mipmaps 320 / 3.19 (no bitmaps, so
  only the host's noise). Exact coverage (8x8 supersampled box filter) is
  not the best: the original is darker than exact coverage along the
  edges (mean signed -1.6 levels over the box, blue in the residual map
  against the original), and 8 samples happen to be nearer. What is left
  (1,092 pixels still differ, 461 by more than 8 levels) is the two
  anti-aliasing methods, not a setting. Hypothesis, not proven (no test
  separates it from the alternatives), but what the fringe predicts: `GDraw` draws each shape alone with the 1-pixel fringe above
  (the 8-bit target rounds after each), so a pixel along an edge where two
  shapes meet is covered half by the first and half by the second, and a
  quarter of it shows what is under both (here the dark backdrop); Ruffle
  resolves its samples of all the shapes at once and has no such seam.
  That is the darkening along the edges, and a feature under a pixel wide
  gets its fringes crossed (outer copy outwards, inner inwards) and less
  than full alpha. Making Ruffle do the same means drawing every shape's
  mesh with doubled edge vertices (the boundary offset by half a pixel in
  the vertex shader, alpha from the 2x1 ramp) without MSAA: a change in
  `ruffle_render`'s tessellator and `ruffle_render_wgpu`'s shape pipeline
  (the fork), not a switch. `display_object` is private in `ruffle_core`,
  so the per-shape layers (to test the seam) could not be tried from
  `ffx-swf`.
  `Render::gdraw_for` (host with `FFX_HOST_IGGY_VECTOR_AA=1`, and
  `iggy-replay --vector-aa`) draws a movie that is shapes only (every
  top-level tag one of `SHAPE_ONLY_TAGS`; anything else falls back to one
  sample) with 8 samples, 307 -> 184 and 3.06 -> 1.99 in the offline
  render. `swf-dump <dir>` lists each of the 19 movies' counts of
  top-level bitmap, text and font tags and whether it is shapes only: only
  `chocobo.swf` is (0 bitmaps, 14 shapes); the 9 icon movies have 1 or 2
  bitmaps each (`autobattle*`, `enemy_*`, `freecamera`, `invincible`,
  `time_stop` 1, `speed_2` and `speed_4` 2); `pausemenu` has 102,
  `openingscreen` 137, `saveload_*` 719 to 866 and `escmenu` 1,162;
  `box*.swf` have 1 text and 1 font tag. The test
  `of_the_games_movies_only_the_chocobo_is_shapes_only` pins that set.
  **Off by default** (the 8-sample draw is opt-in) because the live
  replays do not agree with the offline gain (which is one icon, one box
  and one GPU and driver; MSAA sample positions differ between GPUs). `run-all.sh --extra
  devsave-109-sin` (the original's recorded run, pixels differing from the
  original's screenshot; 2026-12-02, one machine and GPU):

  | run | shot 2 (the chocobo) | shots 4, 5, 6 (battle) |
  |---|---|---|
  | one sample (`FFX_HOST_IGGY_VECTOR_AA` unset, twice) | 306 | 0, 0, 0 (both runs) |
  | 8 samples (`=1`, two runs) | 183 | 46,640 / 62,721 / 37,939 and 1,257 / 4,440 / 3,525 |

  The chocobo gets better (183 pixels off by more than 24 levels, 306
  before, in the screenshot's box x 1228..1261, y 662..703) but the battle
  screenshots, which show no chocobo and are drawn from the game's own 3D
  pass, stop matching the original (the differing pixels are the enemies'
  and characters' edges, x 80..1217, y 72..672). Not explained: that the
  traces were the same events in the second run says the game state agreed.
  `devsave-12-liki` matched with 8 samples in all 6 shots (0 pixels). Two
  more runs (one of each setting) died with a harness connection reset
  before the shots and are not counted. The mechanism was not found, so
  the 8-sample draw stays off until a run explains it; the replays that
  show the chocobo and were not run in either setting: `devsave-51-thunder`,
  `-73-bevelle`, `-92-gagazet`, `menu-save`, `saves-read`, `event-besaid`
  (its icon is masked there).
- **The movies' interfaces** (`swf-abc`, an example of `ffx-swf`, lists
  them from the player's archive; "The 19 movies" below).

`ffx-swf` depends on the user's Ruffle fork (github.com/yutamago/ruffle,
branch `ffx`, user decision 2026-10-28): upstream rev `07d3e430` plus one
commit (`23dc6580`, 168 lines) with three switches, all off by default,
`FORCE_BITMAP_SMOOTHING` and `GDRAW_MIPMAPS` in `ruffle_render_wgpu`,
`DETERMINISTIC_GET_TIMER` in `ruffle_core`, and the blur rounding.
`iggy-replay --mipmaps --force-smooth` turns the first two on (the
pilot's round 2 page).

## Left original

PhyreEngine library code in the same address range (verdicts, not
ported): `0x00a29320` (a `PArray` search by first word, called by
`Phyre_PText_PBitmapFontText_createMeshGeometry`), `0x00a29030` (the
first character of a string not in a set, used by the `PText` parser at
`0x00a290d0`, `0x00a29140`).
