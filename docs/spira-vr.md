# Spira VR: the game in a headset

Spira VR (`yuta.spira-vr`, `mods/spira-vr`) plays the game in a VR headset through OpenXR: the
player looks around Spira with their head and plays with a controller, with the menus on a screen in
front of them. Its target is Valve's Steam Frame (SteamOS on ARM64, SteamVR's OpenXR runtime,
ffx-rust's Linux ARM64 build); any OpenXR runtime with Vulkan works, on Linux and Windows.

It is ffx-rust's take on RobertTee93's [SpiraVR](https://github.com/RobertTee93/spira-vr) (MIT,
2026-10): a ReShade add-on for `FFX.exe` on Windows that turns the game's camera with the headset,
draws the world wider, puts the UI on a panel in front and sends the frame to SteamVR. The idea and
the experience are theirs; nothing of their code is used. What this one does differently, because
ffx-rust owns the renderer and the game's code:

| SpiraVR (ReShade add-on) | Spira VR (ffx-rust) |
|---|---|
| Hooks `MsCameraMatrix` (`0x007c1be0`) for the field camera's matrix (`g_CameraMatrix`) and turns it | Turns the renderer's camera after `graphicCameraSetWorldMatrix` (`0x00639860`) stored it; `g_CameraMatrix`, which the game projects its markers and its logic with, stays the game's |
| Widens the world's projection by rewriting copies of constant buffers per draw | Widens the renderer's field of view where the game sets it (`graphicCameraSetFOVy`, `graphicCameraSetAspectRatio`) |
| Tells UI from world by shader hashes and geometry patterns, battle markers by their batches | ffx-rust splits the frame where the game starts drawing its UI (the graphics layer, below) |
| Battle markers moved back into the world by hand | The UI screen covers exactly the game's own view, so a marker sits on what it marks |
| A compute shader re-projects the frame into each eye with a late rotation, once per game frame | Two OpenXR quad layers: the runtime keeps them in place as the head moves, at the headset's rate |
| OpenVR (SteamVR only), 32-bit Windows, Direct3D 11 | OpenXR (any runtime), ffx-rust's 64-bit wgpu back end on Vulkan |
| Optional depth-based stereo (off by default: outlines) | Mono (the world is one picture far away); stereo later (see "Later") |

## Use

- **On:** Spira VR ships with ffx-rust and is off. Turn it on in the launcher (SETTING, Mods) or in
  `mods.toml` beside `GameSetting.ini` (take it out of `disabled`), with an OpenXR runtime running
  (SteamVR, Monado) and the headset on. Without a runtime or a headset the game starts on the
  monitor as usual (the log says why: `xr: Unavailable: ...`).
- **Settings** (`mods/yuta.spira-vr/settings.toml`, the F8 window):
  - `vr.enabled`: start in the headset (read at the start);
  - `vr.head_look`: turn the camera with the head; off shows the whole game on the screen in front;
  - `vr.ui_distance`: how far the screen is (metres; read at the start);
  - `vr.margin`: how much wider than the headset's view the world is drawn (percent), against the
    picture's edge showing on fast head turns;
  - `vr.status`: a status line in the corner.
- **Keys:** F7 makes where the head looks now the front (the runtime's own recentre does the
  same); Shift+F7 turns head look on and off.
- **Frame rate:** the game draws at 30 fps by itself; the runtime still moves the picture with the
  head at the headset's rate, so looking around stays smooth, but the game's own camera moves at
  30. With FPS unlock on (the default), ffx-rust reports the headset's refresh rate as the
  monitor's, and the game draws at that rate.

## How it works

### The mod

Three hooks, all on the renderer's side of the game:

- `graphicCameraSetFOVy(float* radians)` (`0x006395e0`): notes the game's vertical field of view,
  passes on a wider one: the headset's extent (both eyes, `Xr.Eyes`) plus `margin`, never narrower
  than the game's, at most 3 (a tangent; about 143 degrees).
- `graphicCameraSetAspectRatio(float* ratio)` (`0x006395c0`): scales the ratio as the widened
  extent's shape is to the game's (the scene turns the PS2's 4/3 into 16:9 for 3D maps,
  docs/formats/render.md "Cameras", so the ratio is scaled, not replaced).
- `graphicCameraSetWorldMatrix(view*)` (`0x00639860`): after the original stored the camera at
  `g_PhyreScene +0xfa04`, turns it by the head (`Xr.Head`, predicted for when the frame is shown).
  The scene keeps the camera as `PMatrix4_toWorldMatrix3x4` packs the 4×4 whose rows are the
  camera's axes and its eye (y in floats 0-2, z in 4-6, the eye in 8-10, x in 3, 7 and 11); after
  the original's sign flips those axes are OpenXR's (x right, y up, z back), so the head's
  rotation applies to them as it is. A store the game skipped (`g_GraphicSkipFrame`) isn't turned
  twice. Then it tells ffx-rust the frame's views (`Xr.SetView`): the game's extent, the drawn
  one, the head.
- `graphicCameraSetWorldMatrixSub(view*, on)` (`0x00639b30`): the same for the scene's
  alternative camera (`+0xfa3c`), which `Cam_Apply` takes for two magic effects' camera 1.
- `graphicCameraGetViewProjectionMatrix(out)` (`0x00639590`): the game projects its battle
  markers (and more) with the renderer's view-projection, not with `g_CameraMatrix`; seen in a
  capture, the target cursor floated off its target with the turned, widened camera. Around the
  call the mod puts the game's own camera back (the stored matrix before the turn, the game's
  field of view and aspect through the setters, its own hooks let through), and the turned,
  widened one after it. With that the cursor sits on its target in the headset's UI quad as in
  the game.

The hooks leave the game alone (and report a flat frame) on the desktop, with head look off,
during movies (`0x012fb8fb`) and on maps drawn as 2D layers (`g_PhyreScene3D` clear: the PS2's
backgrounds through an orthographic camera, `docs/formats/scene-maps.md` "How the game draws the 2D
layers", which no head turn can move; the salvage ship's deck is one). A log line says when and why
frames go onto the screen in front. Because the camera is turned after the store, it doesn't
matter where the hooks sit in the chain: FPS unlock's camera hook (which interpolates
`g_CameraMatrix` before the store) may run before or after.

### The host's part

`crates/ffx-host/src/xr.rs` (shared state), `crates/ffx-host/src/gfx/wgpu/xr.rs` (the session),
feature `xr`:

- **The back end:** VR runs on the wgpu back end's Vulkan; on Windows a run that asked for VR gets
  it instead of the D3D11 device (other back ends report VR unavailable).
- **The loader:** the Khronos OpenXR loader is built into ffx-rust (the `openxr` crate's `static`
  feature: CMake and a C++ compiler at build time; its licence ships in `licences/`), so no system
  copy is needed; it finds the runtime as every OpenXR app does (the active runtime's manifest,
  `XR_RUNTIME_JSON`).
- **The device:** asked for before the boot (`Xr.Request` in the mod's `Load`), the wgpu back end
  makes its Vulkan instance and device through the runtime (`XR_KHR_vulkan_enable2`) with the
  extensions wgpu-hal wants, and wraps them in wgpu (`Instance::from_raw`, `device_from_raw`,
  `create_device_from_hal`). The rest of the back end runs as without VR.
- **The session:** a `LOCAL` space (gravity-aligned, the runtime's origin) and a `VIEW` space for
  the head. The state machine follows the runtime's events (`READY` begins the session, `STOPPING`
  ends it, `EXITING`/`LOSS_PENDING` end VR and the game goes on on the monitor; a reference-space
  change, the runtime's recentre, recentres).
- **The frame,** at the game's `Present`: the game's commands go to the GPU, then the world and the
  UI each go into a swapchain through a small pass that turns the game's sRGB-encoded colours
  linear (sRGB swapchains when offered; premultiplied alpha kept for the UI), then the frame ends
  with two quad layers in `LOCAL`:
  - the **world**, 50 m away in the direction the camera was turned (forward × head), as big as
    the drawn extent: far enough that both eyes see the same picture;
  - the **UI**, at `ui_distance` in front of the player's forward, as big as the game's own
    extent, so the game's markers land on what they mark.
  A flat frame shows the game's part of the world under the UI on the UI quad, opaque; a frame
  without a split, the whole back buffer.
- **The pace:** after `xrEndFrame` the game thread waits for the next frame (`xrWaitFrame`) and
  locates the head at its predicted display time; that's the pose the mod turns the next frame
  by. The window presents without vsync while the headset paces. The headset's refresh rate is
  `Frame.RefreshRate` for the mods while the session runs.
- **Recentre:** the player's forward is the head's heading (yaw only: the horizon stays level)
  at the first pose, at F7 and at the runtime's recentre; the UI quad sits in front of it, from
  where the head was then.

### The split

The graphics layer (`crates/ffx-host/src/gfx/split.rs`) copies the world aside where the game
starts drawing its UI and lets the UI draw onto a transparent target, so that at `Present` the
back buffer holds the UI alone (premultiplied alpha) and a texture of the layer's the world; the
desktop window gets both composed again. `FFX_XR=split` runs the split and the desktop picture
without OpenXR.

**Where the UI starts.** `PhyreScene_render` (`0x00668930`, `docs/formats/postfx.md` "Order")
draws the world and its post-processing into the post-process colour (pp `+0x8c`), then the UI
step into the same colour (pp `+0x9c` while a movie fades): with the minimap
`PhyreScene_RenderMinimapStencil_00650340`, then `PhyreScene_DrawNormalUI` (`0x00650cb0`: the
Tk menus, windows and text, the battle menus, the HUD, the minimap); the fades after the UI;
`PostProcessManager_copyBuffer` (`0x00692c40`, target 0) to the back buffer; the Iggy menus on
the back buffer. The 2D VFX (`PhyreScene_DrawUI2DVFX`, `0x00650ea0`, only while fading) stay
with the world.

`PhyreScene_render` runs on the main thread and only queues 72-byte render commands, which the
render thread plays a frame later (`docs/draw.md`, "Where the map is drawn"); so the mark is
made in the command stream:

1. hooks on `DrawNormalUI`, the minimap stencil (the UI's target: the next draw's render
   target) and `copyBuffer` to the back buffer (a frame without UI: the copy's source) arm a
   tag on the main thread;
2. the next 8 commands `PRenderRingBufferSegmented_allocate` (`0x00613e10`) hands out get it;
3. on the render thread, `handleNonRenderInstanceCommand` (`0x00614c60`) and
   `runMeshCommand`/`2` (`0x006144f0`, `0x00614610`) mark the frame in the layer when they play
   a tagged command (8, because the first may be a target switch the thread plays inline or a
   mesh it skips);
4. at the next draw the layer copies that target into its world texture (`CopyResource`, or a
   resolve with MSAA) and clears it to (0, 0, 0, 0).

The hooks are installed only when the split may run (`FFX_XR=split`, or a mod's `Xr.Request` in
its `Load`); runs without VR keep their calls unchanged.

**The UI over transparency.** From the mark to `Present` the game's blend states are swapped for
derived ones (made once per state) whose alpha factors give coverage; the colour factors stay, so
rgb comes out premultiplied. The UI uses three (all with alpha `ONE`, `ZERO`):

| Colour | What | Alpha becomes |
|---|---|---|
| `ONE`, `INV_SRC_ALPHA` | the Tk menus and windows (premultiplied textures) | `ONE`, `INV_SRC_ALPHA` |
| `SRC_ALPHA`, `INV_SRC_ALPHA` | the Tk font | `ONE`, `INV_SRC_ALPHA` |
| `ONE`, `ONE` | additive highlights | `ZERO`, `ONE` (light adds no coverage) |

The rule for the others: the destination's coverage is kept as much as the colour keeps the
destination (`INV_SRC_ALPHA`, `INV_BLEND_FACTOR`, `ZERO`; anything else keeps it all), and the
source adds as much as it adds of its own colour (`SRC_ALPHA` and `ONE`: `ONE`; the blend
factor: the blend factor); additive, subtracting and multiplying blends add none (a darkening
can't be shown over a transparent layer). Blend-off draws stay as they are (the step-19 copy
writes the colour's alpha as it is). Iggy's composite and the mods' overlay blend `ONE`,
`INV_SRC_ALPHA` for colour and alpha already.

**The target afterwards.** The game reads that target again later (the menu background is
captured from it; a paused frame shows it again): once the copy to the back buffer has read it
(a draw sampling it), and before any copy of it, the layer draws the world back under the UI
there (blend `INV_DEST_ALPHA`, `ONE`).

**At `Present`,** after the mods' overlay: `Backend::xr_present` with the world texture and the
back buffer, then for the window the world's part under the game's view (`view.game` within
`view.render`) under the UI in the back buffer, with the same blend. A frame with no mark
(logos, movies, loading screens, the sphere grid) has no world: the whole back buffer is the
frame. The harness's screenshots are taken before `Present`: in a split frame they get the same
composition on the CPU.

**Checks.** `FFX_XR_DUMP=<dir>[,<every>]` writes the world, the UI, its alpha (grey) and the
window's composite of every `<every>`-th split frame and of each frame a harness `shot` takes;
`FFX_XR_LOG=1` (with `FFX_HOST_NOTES=1`) notes per frame what the split did. On the title, a
dialogue window, the field (deck, minimap), a battle's command menu and the main menu
(2026-12-01) the composite matches the run without the split within 3 steps (8-bit rounding of
the premultiplied UI, only where the UI is partly transparent); without `FFX_XR` the frames are
byte-identical.

**Fades.** The fades drawn after the UI (`PhyreScene_render` step 18: with 2D VFX pending, scene
`+0x3860`, or `te/test20`) land on the UI quad: with a widened field of view the world outside
the game's view stays lit. The usual fade is drawn before the UI, into the world (late stage,
scene `+0xf9c5`). Not handled yet ("Later").

### The controllers

While an OpenXR session has the focus, the headset's controllers reach the app only through OpenXR
actions, and the player may have no gamepad. So while VR is asked for (`crate::xr::status()`
`Requested`, `Idle` or `Running`) the game gets one more XInput pad, "VR controllers"
(`crates/ffx-host/src/input.rs`, platform-neutral: the native platform and Windows alike).

**Actions** (`gfx/wgpu/xr.rs`, `Actions`): the action set `gameplay`, attached once with the
session: `a`, `b`, `x`, `y`, `menu`, both thumbstick clicks (booleans), both triggers and both
squeezes (floats), both thumbsticks (`vector2f`), and `rumble` (haptic, both hands as subaction
paths). Before each `xrWaitFrame`, while the session is `FOCUSED`, `xrSyncActions` and the states
become the pad (`crate::xr::set_pad`), so the game's next update reads them; without the focus the
pad reads nothing pressed. Suggested bindings (SteamVR maps a suggested profile onto the
controllers it knows, the Steam Frame's included):

| Action | `oculus/touch_controller` | `valve/index_controller` | `khr/simple_controller` |
|---|---|---|---|
| A, B | right `a/click`, `b/click` | right `a/click`, `b/click` | A: right `select/click`, B: left `select/click` |
| X, Y | left `x/click`, `y/click` | left `a/click`, `b/click` | none |
| menu | left `menu/click` | left `trackpad/force` (a firm press) | `menu/click`, both hands |
| stick clicks | `thumbstick/click` | `thumbstick/click` | none |
| triggers | `trigger/value` | `trigger/value` | none |
| squeezes | `squeeze/value` | `squeeze/value` | none |
| sticks | `thumbstick` | `thumbstick` | none |
| rumble | `output/haptic` | `output/haptic` | `output/haptic` |

The gaps: the Touch has no menu button on the right hand (its `system` is the runtime's); the Index
has no menu button at all (`system` is reserved), so START is a firm press on the left trackpad,
and its left hand's A and B are X and Y; the simple controller has two buttons per hand and nothing
analog (enough for the menus and confirming, not for walking).

**The mapping** (`crate::xr::Pad::map`, a pure function):

| VR controllers | XInput | FFX (`docs/formats/platform.md`, "Pad buttons and axes") |
|---|---|---|
| right A, right B | A, B | Cross, Circle |
| left X, left Y | X, Y | Square, Triangle |
| left squeeze, right squeeze (on above 0.6, off below 0.4) | LB, RB | L1, R1 |
| left trigger, right trigger (0 below 0.05, then 1..255) | the triggers | L2, R2 (the game counts any non-zero trigger) |
| left stick, right stick | the sticks (up positive in both) | the sticks |
| menu | START | Start |
| left stick click | BACK | Select |
| right stick click | RIGHT_THUMB | R3 (no binding: unused) |

The packet number advances whenever the state changes (the game decodes a pad only then).

**No D-pad.** The Steam Frame's controllers have none, and none is made from the stick: the
field's walk (`Sg_ControlPlayer`, `docs/formats/main.md`) takes a held D-pad over the stick, so a
stick pressing D-pad directions would make the walk digital. The menus make their own D-pad from
the left stick (`TOGetPadStatus`, `TOMenuGetPadStatus`: past 0x18 or 0xe8 of the stick's byte,
`docs/formats/system.md` "Pad repeat"), as with any gamepad.

**One pad for the game.** The game reads only its first pad: the mapper attaches pads in list
order and every read is pad 0's (`Input_KeyDown(button, 0)`, `PInputMapper_getStickAxis` on pad 0,
`PInputMapper_attachPads` `0x00626aa0`). A second pad would be ignored, so:

- with no real `XInput` pad, the VR pad is listed first (a `DirectInput`-only gamepad, which would
  else be the game's pad 0, is then pad 1 and not read while VR runs); otherwise it is listed after
  the real controllers (`EnumDevices`; Valve's vendor id 0x28de and a
  product id of the host's own, 0x7672, which `Input_IsXInputDevice` knows), and takes the XInput
  index after the real XInput pads (the game numbers them in enumeration order, the first listing
  decides);
- XInput pad 0 reads the real pad 0 and the VR controllers merged: the buttons of both, the larger
  trigger, per stick the one pushed further, with a packet number of its own. A real gamepad and the
  controllers both work, whichever the player picks up, and a gamepad plugged in later (slot 0 on
  the platform) works too;
- the VR pad's own index reads the controllers alone (the game ignores it when it isn't pad 0);
- once VR is `Unavailable` or `Ended`, pad 0 is the real pad alone again and the VR pad's index
  answers `ERROR_DEVICE_NOT_CONNECTED`.

The VR pad follows the real devices' rule (`input::real`) but for the platform's devices: none in
a background harness game, none with `FFX_HOST_INPUT=0`; on the headless platform (no keyboard,
mouse or gamepad of its own) it is there all the same, the controllers being the player's.

**Rumble.** `XInputSetState` on pad 0 or the VR pad goes to the hands too (`crate::xr::rumble`):
the left motor to the left hand, the right to the right, amplitude = speed / 65535, 100 ms pulses
renewed every 50 ms while it stays on, stopped when it goes to 0. (The game's motors are on or off
in effect: `docs/formats/platform.md`, "Vibration".)

## Testing without a headset

Monado runs without a headset or a display: its simulated headset and its null compositor
(`XRT_COMPOSITOR_NULL=1`), on lavapipe. On this machine: Ubuntu's `monado-service` and
`libopenxr-loader1` unpacked without installing (`~/ffx-work/m6/xr/root`, OpenCV's unused codec
libraries stubbed), `~/ffx-work/m6/xr/env.sh` and `run-xr.sh` (a headless run with the mod).
`SPIRA_VR_TEST_HEAD=yaw,pitch` (degrees) gives the mod a fixed head for checking the turned
camera in captures (`FFX_XR_DUMP`, "The split").

## Status

(2026-12-01) Against Monado (simulated headset, null compositor, lavapipe): instance, Vulkan
device, session to `FOCUSED`, the controllers' action set attached and read, frames submitted
every present without an error; no runtime falls back to the monitor. In a battle the dumps show
the world turned by a test head (30 degrees left) and drawn to the simulated headset's field of
view, and the window's picture is the game's own camera again; the deck of the salvage ship (2D
layers) goes onto the screen in front. Two reviews (the host's session, the split and the C#
side) were worked in. Not yet seen in a headset, nor with real controllers.

## Later

- The fades the game draws after the UI (above): while `renderScreenFade` (`0x00697490`) draws
  after the mark, draw it over the world too (its colour at pp `+0x1238c`, alpha `+0x12398`, blend
  mode `+0x1239c`) and leave it out of the UI.
- The 4:3 output (`PostProcessManager_setNon16By9Viewport`): the step-19 copy then doesn't cover
  the back buffer, but the window's picture draws the world over all of it.
- Headsets whose displays are angled outward: the drawn extent is the union of both eyes'
  tangents, which ignores the views' rotation.

- Stereo: a second world view per eye, or a depth-based shift as SpiraVR offers.
- The minimap's camera gets the widened field of view too (`PhyreScene_setCameraFOVy` sets both).
- The game culls by its own camera in places: things outside the game's view may be missing.
