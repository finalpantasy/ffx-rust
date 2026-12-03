# Mods

ffx-rust loads mods: folders with files that replace the game's own and
.NET assemblies that hook the game's functions by address. The first mod
is FPS unlock, shipped in every package and on by default.

Decisions (2026-11-29):
- **Code mods are C# on .NET 10.** ffx-rust hosts the runtime itself
  (`hostfxr`). The runtime is the player's: the installer makes sure
  .NET 10 is there and installs it when it isn't (the packages don't
  carry it; user, 2026-11-29).
  Modders deliver ordinary .NET assemblies. Mods are not sandboxed (as
  with Fahrenheit on `FFX.exe`).
- **FPS unlock is the first mod** on this API, not a core feature: it
  proves the API on a demanding mod. It ships enabled, with vsync on.
- **Fahrenheit:** existing Fahrenheit mod DLLs can't run in ffx-rust
  (they are 32-bit, overwrite `FFX.exe`'s machine code and read game
  memory through raw 32-bit pointers; ffx-rust is 64-bit, has no machine
  code of `FFX.exe` and keeps the game's memory at a base of its own). A
  Fahrenheit backend for ffx-rust, in Fahrenheit's repository with its
  crew, is proposed separately; ffx-rust's API follows Fahrenheit's
  ideas (a module per mod, hook chains, calling the original) so a mod
  moves over with small changes. No Fahrenheit code goes into ffx-rust.

## For players

```text
ffx-rust/
  ffx-rust(.exe)
  modding/                    the mod SDK ffx-rust loads
  mods/
    yuta.fps-unlock/
      mod.toml                what the mod is
      yuta.fps-unlock.dll     its code (optional)
      settings.default.toml   its settings and their defaults (optional)
      files/                  files that replace the game's (optional)
```

- A mod is a folder in `mods/` beside `ffx-rust`. Remove the folder to
  remove the mod.
- Which mods run, and in which order, is in `mods.toml` in ffx-rust's
  settings folder (the documents folder the game uses). A mod not listed
  there runs when its `mod.toml` says `enabled = true` (the default), after
  the listed ones, in name order. A mod folder without a `mod.toml` (the
  32-bit hook's and FFX Studio's file mods) is off until the player turns
  it on in the launcher or the F8 window (which lists it in `mods.toml`).
- A mod's settings are `settings.toml` in its folder under the settings
  folder (`mods/<id>/settings.toml`), written from
  `settings.default.toml` on its first start.
- **In the game, F8** opens the mod window: every mod with its settings
  (they apply at once and are saved in `settings.toml`), and whether it
  runs from the next start (`mods.toml`). F8 closes it again. Mods may
  show text in the screen's corners (FPS unlock's fps counter, top right).
- Both packaged Windows launch paths load enabled mods by default.
  `FFX_NO_MODS=1` starts the game without any mod. Under the test
  harness and in replays no mod runs unless `FFX_MODS` names it.

The game fixes (`mods/ffx-rust.fixes`, a mod without code that gives the
launcher and the F8 window a switch per fix; the package ships it like the
other bundled mods) are in `docs/fixes.md`. The restored content
(`mods/ffx-rust.restored`, also without code, off by default: the developers'
developer saves and test rooms) is in `docs/restored-content.md`.

## `mod.toml`

```toml
id = "yuta.fps-unlock"          # unique, lower case, the folder's name
name = "FPS unlock"
version = "1.0.0"
authors = ["Yutamago"]
description = "Draws at your monitor's rate; the game keeps its 30 ticks a second."
api = 1                          # the mod API version it was built for
assembly = "yuta.fps-unlock.dll" # optional: the code
enabled = true                   # when mods.toml doesn't list it
```

## Settings for players to change

A mod's `settings.default.toml` is also the description of its settings,
which the launcher (its mod settings) and the in-game mod window (F8) show
as controls. Plain TOML with comments; no extra file.

- Each setting's comment lines directly above it are its help text.
- A table (`[frames.speed]`) is a group, shown in file order.
- Lines in a comment that start with `# @` are hints, not help text:

| Hint | On | Means |
|---|---|---|
| `@label Text` | a setting or a table (above its `[header]`) | the name shown (default: the key, `_` as spaces) |
| `@choices a=Label \| b=Label` | a string | the values allowed, each with the name shown (`=Label` optional) |
| `@range MIN MAX` | a number | a slider from MIN to MAX |
| `@step N` | a number | its step (1 for whole numbers) |
| `@advanced` | a setting or a table | shown folded, under "Advanced" |
| `@hidden` | a setting or a table | not shown |
| `@restart` | a setting | takes effect at the next start (the UI says so) |

- A `true`/`false` value is a checkbox; a string without `@choices` and a
  number without `@range` are text and number fields.
- The player's values are `settings.toml` in the mod's folder under the
  game's settings folder (`mods/<id>/settings.toml` beside
  `GameSetting.ini`), made from the defaults on first use. The launcher and
  the in-game window write only the lines that changed, and keep the
  comments.

## For modders

A code mod references `FfxRust.Modding` (the SDK, MIT, in this
repository under `mods/sdk`) and has one class deriving from `Mod`:

```csharp
public sealed class FpsUnlock : Mod {
    public override void Load(ModContext ctx) {
        // runs once, before the game boots
        ctx.Hook(0x00821e80, OnFrameSync);
    }
    static void OnFrameSync(ref Call call) {
        // before the original
        call.Next();          // the next hook, else the original
        // after it; call.Eax, call.St0 are its result
    }
}
```

- **Hooks** replace a function by its address in `FFX.exe` (the names
  and addresses in `symbols/ffx.sym`). Several mods may hook one
  function: the hooks form a chain in load order, each calls `Next()` to
  go on (or doesn't, to replace it). Every call to the function reaches
  the chain, whoever makes it: ffx-rust's ports call each other through
  one dispatcher (`Exec::call`, docs/host.md "The function table").
  `ctx.Hook` returns false (and logs it) for an address with no function
  of ffx-rust's.
- **The caller:** `call.Caller` is the function that made the call (its
  `FFX.exe` address; 0 when unknown). `ctx.Hook(addr, caller, hook)`
  hooks only the calls `caller` makes; every other call goes on as if
  the hook weren't there (FPS unlock holds the effect calls of
  `Sg_MainLoop`'s draw loop this way and leaves their other callers
  alone). The patches of a call site that Fahrenheit mods make become
  this.
- **Arguments and results** are the original's: `call.Arg(i)` (32-bit
  words, `ArgF(i)` as a float), `call.Ecx`/`Edx` for `thiscall` and
  `fastcall`, `call.Eax`, `call.Edx`, `call.St0` for the result.
  Changing an argument before `Next()` passes the change on.
- **Calling game functions:** `Game.Call(addr, conv, args...)` from a
  hook (on the game thread that runs it). The call goes through the
  whole chain of a hooked function, the caller's own hook included: a
  mod that calls a function it hooks lets its own call through (a flag
  it sets around the call). When the run ends during the call (the
  executor stops), it throws `GameStoppedException`; the SDK takes it
  quietly when the hook returns, and the stop goes on in ffx-rust.
- **Game memory:** `Game.Ptr<T>(addr)` is a pointer to the game's
  address `addr` (an unmanaged `T`); `Game.Read<T>`/`Write<T>`. Game
  addresses are 32-bit and so are pointers stored in game memory:
  `Game.Ptr<T>(*(uint*)p)` follows one. What a mod hands the game by
  address (a matrix, an argument block) must be game memory too:
  `Game.Alloc(size, align)` gives zeroed blocks of a region ffx-rust maps
  for the mods at the boot (1 MB, never freed; from the first hook on).
- **Settings:** `ctx.Settings` is `settings.toml` in the mod's folder
  under the settings folder, copied from the mod's
  `settings.default.toml` (comments and all) on its first start; a key
  the file lacks has the default's value. `Settings.Get("frames.vsync")`
  gives a value as text (`on`, `true`, `120.0`), `Settings.Problems` the
  lines it could not read, `Settings.Write(...)` changes values in place
  (keeping the comments). The subset of TOML read: comments, tables,
  dotted keys, strings, booleans, numbers.
- **Every drawn frame:** `ctx.Frame` (an event) runs on the render
  thread before the frame is presented: hotkeys, overlay text, the
  frame's controls go there. No `Game.Call` there (not a game thread);
  game memory may be read. A handler that throws is logged and not
  called again. It runs while the overlay is on (below).
- **Keys:** `Keys.Pressed(Key.F9, KeyMods.Ctrl)` (pressed since the last
  frame with exactly those modifiers held; `repeat: true` counts the
  keyboard's repeats), `Keys.Held(key)`, `Keys.Modifiers`, read in
  `ctx.Frame`. `Key` is the Windows virtual key, the same on every
  platform. F8 is the mod window's; nothing is pressed while its text
  field has the keyboard.
- **The overlay:** `ctx.Overlay.Show(id, Corner.TopRight, lines)` shows a
  text box in a corner until it is shown again or hidden
  (`ctx.Overlay.Hide(id)`); each `OverlayLine` has a colour
  (`OverlayLine.White`, `Grey`, `Yellow`, `Red`, `Rgba(...)`). Boxes in one
  corner stack. `ctx.Overlay.ShowInWindow(lines)` puts lines under the
  mod's settings in the mod window (live numbers, its hotkeys);
  `ModOverlay.WindowOpen` says whether it is open.
- **Settings changed in the mod window:** `ctx.SettingsChanged` (render
  thread, before `ctx.Frame`) with the keys that changed;
  `ctx.Settings` already holds the new values, and ffx-rust writes them
  into `settings.toml` once the control is let go (a slider being dragged
  changes them every frame). `ctx.Settings.Show(values)` shows a mod's own
  live changes (a hotkey's) in the window without writing them.
- **Logging, files:** `ctx.Log`, `ctx.Warn`, `ctx.Error` (ffx-rust's
  log and stderr, `mod: <id>: ...`), `ctx.ModFolder`, `ctx.DataFolder`.
- **The frame** (`Frame`, from a hook): `Frame.SetInterval(seconds)`
  sets the frame limiter's interval (`Game_Main`'s loop starts a frame
  once that much time passed since the last; 0 uncapped; `null` the
  game's own 2 vsyncs, 1 in the main menu). `Frame.SetVsync(on)` presents
  every frame with vsync, without, or (`null`) as the game's setting has
  it (the renderer's byte `+0x131c`, which `Renderer_PresentFlip` passes
  to `Present` as the sync interval, set around each flip).
  `Frame.RefreshRate` is the refresh rate of the monitor the window is
  on (0 unknown: headless). These work on the D3D11 device (Windows) and
  the wgpu one (Linux, macOS: `Fifo` with vsync, else `Immediate` or
  `Mailbox`). On the virtual clock (the harness, `--gfx-null` runs) the
  interval is at least 1 ms: game time moves only in the limiter's sleep
  there.
- **VR** (`Xr`, docs/spira-vr.md; builds with the feature `xr`):
  `Xr.Request(uiDistance)` in `Load` asks for an OpenXR session (the
  device is made through the runtime; false once the device exists).
  `Xr.Status` (`Off`, `Requested`, `Running`, `Idle`, `Unavailable`,
  `Ended`), `Xr.Head` (the head's rotation relative to the player's
  forward, predicted for the next frame's display; OpenXR's axes: x
  right, y up, the view along -z), `Xr.Eyes` (both eyes' extent as
  tangents, a `Fov`), `Xr.SetView(game, render, head, flat)` (the views
  a frame was drawn with: the game's own extent, the widened one, the
  head it was turned by; `flat` puts the whole frame on the UI's quad),
  `Xr.Recenter()`. ffx-rust splits each frame into the world and the UI
  and shows them as two quads; the runtime keeps them in place. While a
  session runs, `Frame.RefreshRate` is the headset's.

## How it works

- **Loading** (`crates/ffx-host/src/mods.rs`): before the game boots,
  ffx-rust reads `mods/*/mod.toml` and `mods.toml`, puts each enabled
  mod's `files/` in front of the game folder, and when a mod has an
  assembly starts the player's .NET 10 (`hostfxr`,
  `hostfxr_initialize_for_runtime_config`, then
  `load_assembly_and_get_function_pointer`), loads the SDK and hands it
  a table of ffx-rust's functions (hook, call, log, the arena's base).
  The SDK loads each mod in its own `AssemblyLoadContext` and runs its
  `Load`.
- **Hooks** live in the function table: a hooked address gets an entry
  whose port runs the chain (`Port::Chain`); the replaced entry is the
  chain's end. `Exec::call` finds it as it finds any port, so a hook
  costs one call into .NET per call of the function. The caller is the
  host entry the thread was in before the hooked one (`exec::spot`, the
  ports it is inside).
  With `FFX_HOST_DIRECT_CALLS=1` (docs/host.md, "Direct calls between ported
  functions") ported-to-ported calls skip the router, but only for plain
  ported entries: a hooked address is a chain, so its calls still reach the
  mod. `a_hooked_target_is_still_routed` tests it.
- **The boundary:** a panic in a call from .NET (the executor's stop
  unwinds as one) is caught where it enters .NET, reported to the mod
  and raised again once the hook returned, so it never unwinds through
  .NET's frames.
- **The frame's controls** are the clock's (`Clock::set_frame_interval`,
  `set_vsync`): `Game_Main`'s loop and the virtual clock's limiter sleep
  read the interval, the `Renderer_PresentFlip` wrapper the vsync; the
  refresh rate is the platform's (`Platform::refresh_hz`: the monitor of
  the window on Windows, winit's on the native platform).
- **The overlay** (`crates/ffx-host/src/overlay.rs`,
  `crates/ffx-host/src/gfx/overlay.rs`) is on in a run with mods that a
  player sees: not under the harness (`FFX_HARNESS`), not in replays,
  not without mods; `FFX_OVERLAY=0` turns it off, `FFX_OVERLAY=1` on
  under the harness too, `FFX_OVERLAY=open` with the window open from the
  start (screenshots). Off, nothing of the game changes: no message is
  held back, nothing is drawn, the mods' `Frame` doesn't run.
  - *Drawing:* egui (the launcher's, MIT/Apache) lays out the corner
    text and the window at the D3D11 layer's `Present`; the layer draws
    its triangles over the back buffer with objects of its own (a vertex
    and an index buffer made again only when the shapes change, the font
    atlas as a texture, `overlay.hlsl` compiled with `fxc`, a scissor per
    clip rectangle) and binds the game's state again, as Iggy's composite
    does, so the D3D11 device and the wgpu one draw the same. One point is
    the back buffer's height in 720ths. Nothing shown: no layout, no draw.
  - *Input:* the `PeekMessage` port hands the overlay the window's key and
    mouse messages on both platforms (`WM_KEYDOWN`..`WM_MOUSEWHEEL`). F8
    never reaches the game. While the window is open the mouse is its,
    and so are the keys while a text field has the focus (the keyboard's
    `GetDeviceState` then reads nothing held); the cursor shows while it
    is open. Every key press goes to the mods' `Keys`.
  - *Settings:* the window builds its controls from
    `settings.default.toml`'s hints and writes `settings.toml` and
    `mods.toml` through the `ffx-mod-settings` crate (the launcher's too),
    the changed lines only.
  - *The SDK's side:* `Callbacks::frame` (`FrameInfo`: keys held, presses,
    the window's changes) at `Renderer_PresentFlip` before the flip;
    `Api::overlay_text`, `settings_show`, `overlay_open`.
- **Memory** is the arena: a game address is an offset from its base
  (docs/host.md, "The arena"), which the SDK adds.
- **Files:** a game file a mod's `files/` holds (the same path as in the
  game folder or in an archive, without case) is read from there.
- **Where .NET is:** `dotnet/` beside ffx-rust (when an installer puts a
  private copy there), `DOTNET_ROOT`, then the usual installs: Windows
  `%ProgramFiles%\dotnet` and the per-user `%LOCALAPPDATA%\Microsoft\dotnet`,
  macOS `/usr/local/share/dotnet` and `/opt/homebrew/share/dotnet`, Linux
  `/usr/lib/dotnet`, `/usr/share/dotnet`, `/usr/lib64/dotnet`, and
  `~/.dotnet` everywhere (`dotnet-install`'s default). The newest
  `host/fxr/<version>/` there is used. Without .NET the code mods don't
  run (a line in the log says why) and file mods still do.

## Packages

`tools/package-release.sh` puts two things beside the programs:

- `modding/`: the SDK, built by `tools/build-mods.py` (`dotnet build -c
  Release`, deterministic, no PDBs, build paths mapped to `/ffx-rust`).
- `mods/<id>/`: the bundled mods (`tools/release/bundled-mods.txt`, folders
  under `mods/`), built the same way, without a copy of the SDK. A folder
  without a `.csproj` (`ffx-rust.fixes`) is copied as it is: `mod.toml` and
  `settings.default.toml`.

The .NET runtime is not in the package: the installer provides it.

The package check (`tools/release-files.py check`) allows the bundled
mods' files (`mod.toml`, `settings.default.toml`, `README.txt`,
assemblies and their `.deps.json`/`.runtimeconfig.json`) by place and
kind, and searches their strings like every other file's. The release
workflow installs the .NET 10 SDK (`actions/setup-dotnet`) to build them.

## Using existing FFX mods

Mods for `FFX.exe` come in two kinds. Files that stand in for the game's
work in ffx-rust. Code that runs inside the 32-bit `FFX.exe` process
(DLLs, tools that read and write its memory) does not: ffx-rust is a
64-bit program with no machine code of `FFX.exe` to patch. The table says
which is which. "Files" means the game's files by their archive path
(`ffx_data/gamedata/ps3data/...`, `ffx_ps2/ffx/master/...`; `ffx vbf list
data/FFX_Data.vbf` prints them). The examples are mods popular on Nexus
Mods, GitHub and GitLab (survey of 2026-12-02).

| Mod class | Examples | In ffx-rust | Why |
|---|---|---|---|
| Loose files in `data/mods` | ffgriever's External File Loader (EFL) mods: retextures, FMV and font replacements, gamepad icons, kernel edits | Should work: drop the files in place (synthetic mods tested; no real mod run) | ffx-rust reads `<game folder>/data/mods/<archive path>` as the mod "Loose game files". The loader's own `dinput8.dll` and `hook.ini` are not used |
| The same files in a folder of their own | a mod made for ffx-rust's `mods/<name>/files/`, the 32-bit hook's `mods/<name>/<archive path>` | Works | "For players" above |
| Unpacked archive trees | VBF Browser or VBFExtract output, a randomizer's output folder (FFXRando) | Should work: put the folder into `mods/<name>/` or `data/mods` | A path counts from the first place that looks like an archive path (`ffx_data/gamedata/...`, `ffx_ps2/ffx/...`), so a wrapper folder in front does no harm, even one named `FFX_Data` |
| Fahrenheit's file part | `mods/<id>/efl/x/<archive path>` in a Fahrenheit mod | Should work, with steps: copy the mod's folder into ffx-rust's `mods/` and turn it on | Only the files are used; its `<id>.dll` does not run. Its `efl/x2/` (FFX-2) is skipped |
| Repacked `FFX_Data.vbf` | a VBF Browser or `ffx vbf pack` archive replacing `data/FFX_Data.vbf` | Should work | The game's own archive code reads it, with the same header MD5 check as `FFX.exe`. `ffx vbf pack` writes a valid one (`docs/formats/vbf.md`); not run in a game |
| Voice, music, sound effects, FMV, fonts, UI images | FMVs Remastered, voice swaps, gamepad icon sets | Should work (files reach the game; not run in a game) | The sound reader (`FmodFile_open`) and the movie reader (`VbfMkvReader_Open`) open their file with `PStreamFile`, as the font and texture loads do, so the hook that serves mod files sees them. A file the game's own code cannot decode fails here as it does in `FFX.exe` |
| Textures and models | Catachrism's retextures, 4K and 8K character packs, Re-Remastered | The files reach the game; whether the picture matches is the texture work's | A `.phyre` file is read like any other. UnX's `UnX_Res/inject/textures/*.dds` form is a DLL feature and is not read |
| Randomizers and data editors that write files | FFXRando (nyterage), ffx-rust's own `ffx ... import --mod-dir` | Should work: the output is game files (not run in a game) | As the unpacked trees. Archipelago's FFX client and the speedrun cutscene remover are code (below) |
| Fahrenheit code mods | Archipelago FFX client, FFXCSRRando | Does not run | 32-bit modules that patch `FFX.exe` and read raw 32-bit pointers: `docs/fahrenheit-backend.md` |
| DLL wrappers for the 32-bit game | UnX / Untitled Project X (`dxgi.dll`), ffgriever's module loader (`dinput8.dll`) | Do not load | ffx-rust.exe is 64-bit and loads nothing from the game folder. Some of what they did has an ffx-rust mod or setting (FPS unlock, the launcher's window settings) |
| ReShade | FFX ReShade presets, E3FX | Untested, see below | A 64-bit ReShade next to `ffx-rust.exe` should attach to Direct3D 11 |
| Cheat Engine tables | the Nexus and gamepressure tables | Should work with steps, see below (reads translate by rule; a write is untried) | Static addresses translate by a fixed rule; pointer chains need Lua |
| Trainers and memory tools | WeMod, the +21 trainer, Farplane, the cutscene remover | Do not attach | They look for a process named `FFX.exe` and read 32-bit pointers |
| Save editors | FFXED, the checksum repair tools | Should work (same files; not run with an editor) | ffx-rust reads and writes the same files in the same folder with the same checksum (`docs/formats/save.md`; the cross-read is `tools/saves-roundtrip.sh`) |

### Player steps

1. **A mod that came as loose files.** Copy its folders (`ffx_data`,
   `ffx_ps2`) into `<game folder>\data\mods\`, or into a folder of its own
   under `mods\` beside `ffx-rust.exe`. It runs at the next start.
   `ffx-rust.log` says what it replaced: `mods: <n> game files replaced`,
   then `mods: <archive path> from <mod id>`, once for each file the game
   opens.
2. **Two mods with the same file.** The one that loads later wins and the
   log says so. The loose files of `data/mods` (the mod `loose-files`)
   load first, always; then the mods `mods.toml` lists, in its order, then
   the other mods by id. A mod folder of its own therefore wins over loose
   files.
3. **To turn them off.** Uncheck "Loose game files" in the launcher or the
   F8 window, or start with `FFX_NO_MODS=1`. Removing the files does the
   same.
4. **A Fahrenheit mod.** Copy its folder into `mods\`. It lists as a mod
   without `mod.toml`, so it is off until turned on. Only its `efl\x`
   files are used.
5. **Do not install the loaders' DLLs** (`dinput8.dll`, `hook.ini`, UnX's
   `dxgi.dll`) for ffx-rust; they are for the 32-bit game.

With none of these folders present nothing changes: no hook is installed
and the game reads only its own archive.

### ffgriever's loader settings

The loader's own settings are in `config/ff10-file-loader.ini` beside its
DLL (read from its public source, 2026-12-02; `hook.ini` belongs to the
module loader that hosts it). What each means in ffx-rust:

| Setting | In the loader | In ffx-rust |
|---|---|---|
| `[Paths]` (any keys) | folders searched in order for a file, the first that has it wins; relative ones from the game folder; default `data/mods` | `data/mods` is always read. Other folders: put each in `mods/<name>/` beside ffx-rust. Order is `mods.toml`'s; the loose files of `data/mods` load first, always, so a mod folder of its own wins over them |
| `[Logging] logAccess` | logs each file read from a folder or from the VBF | `ffx-rust.log` always names each replaced file (`mods: <archive path> from <mod id>`). `FFX_HOOK_LOG_OPENS` is the 32-bit hook's |
| `[General] allowNoVbf` | removes the check that `FFX_Data.vbf` exists, so the game starts from unpacked files alone | Not supported: ffx-rust reads the archive for every file a mod does not replace |

The loader matches a path with the file system, so case does not matter on
Windows. ffx-rust lowers ASCII case and turns `\` into `/` in both the mod's
path and the game's, so a folder written `FFX_Data\GameData` matches.

### Cheat Engine

Cheat Engine attaches to `ffx-rust.exe`, not `FFX.exe`. The game's memory
is one 4 GB block (the arena, `docs/host.md`) at a base of its own, and a
game address is an offset from it. `FFX.exe`'s image sits at its preferred
base `0x00400000` in that block, so:

```text
process address = arena base + game address
game address    = 0x00400000 + offset        for "FFX.exe"+offset
```

`python -I tools/ce-addr.py [--pid PID]` finds the base of a running
ffx-rust.exe (it reads the process's memory map; Windows) and prints the
process address of each game address or `FFX.exe+offset` it is given.
`--read ADDR LEN` reads game memory. Cheat Engine shows the block as a
4 GB reserved region with the committed parts inside.

- A table entry `"FFX.exe"+D35C34` is not found (there is no module of
  that name): use `base + 0x400000 + 0xD35C34`. In a table's Lua, set
  `base` once.
- A pointer in game memory is 4 bytes and is itself an arena offset. A
  Cheat Engine pointer chain reads 8 bytes and takes them as an address,
  so a table's chains do not work. In Lua, follow each step as
  `readInteger(base + p) + base`.
- Unicorn and the ported code share the arena's memory, so a write from
  Cheat Engine is seen by the game. Not tried here.

### ReShade

ffx-rust draws with Direct3D 11 on Windows. Install the 64-bit ReShade
for `ffx-rust.exe` (Direct3D 10/11/12 in its installer): it puts a
`dxgi.dll` next to `ffx-rust.exe`. That should work as it does for any
64-bit Direct3D 11 program. It has not been run here (nothing was
downloaded). The 32-bit ReShade in the game folder and presets that
need UnX do not apply.

With `FFX_HOST_GFX=wgpu` and `FFX_HOST_WGPU_BACKEND=dx12` or `vulkan`
(`docs/player.md`, "Direct3D 12 or Vulkan") the picture is drawn by wgpu,
and ReShade would have to attach to Direct3D 12 (a `dxgi.dll` route
again) or Vulkan (its Vulkan layer). Both are untested; those back ends
are a test option for the project anyway.

## Plan

1. **Loader and files.** `mods.rs`: discovery, `mod.toml`, `mods.toml`,
   the order, `FFX_NO_MODS`/`FFX_MODS`; file overrides for the game
   folder, then for the archives' files. Tests with a mod folder in a
   temporary directory.
2. **.NET host and the SDK.** `hostfxr` from the player's .NET 10
   ("Where .NET is" above), the SDK (`mods/sdk`),
   hooks through the function table (`Port::Chain`), `Game.Call`,
   memory, logging, settings. A test mod that hooks a function and
   counts its calls, on Windows and Linux.
3. **FPS unlock as a mod** (`mods/fps-unlock`, docs/fps-unlock.md):
   the ffx-mods mod (MIT, the user's) moved onto this API. Its code
   patches became hooks or options ffx-rust offers: the limiter's
   operands `Frame.SetInterval`, the vsync byte `Frame.SetVsync`, the
   call-site hooks plain hooks or hooks by caller; its checks of
   `FFX.exe`'s code (MinHook's 5 bytes, relocations) went, there is no
   machine code to patch. On by default, vsync on. Its F8 window, corner
   counter and hotkeys are on the overlay (6.). In-game tests: camera,
   characters, cloth, effects, the time scale.
4. **Packages.** CI builds the SDK and the bundled mods into the
   package; the installer sees to .NET 10 on the player's computer. The launcher
   lists the mods and turns them on and off.
5. **Fahrenheit proposal** (`docs/fahrenheit-backend.md`). A write-up for the Fahrenheit crew: what a
   64-bit ffx-rust backend in Fahrenheit needs (address translation,
   32-bit pointer fields, hooks through ffx-rust's API instead of code
   patches, its GUI on ffx-rust's overlay).
6. **The overlay** (done 2026-11-29): the mod window (F8) from the
   settings' hints, corner text, keys and a per-frame event for mods
   ("The overlay" under "How it works"); FPS unlock's counter, hotkeys and
   live settings on it. Checked on Windows (D3D11, a real window in the
   harness's background mode, keys and clicks posted to it) and on Linux
   (wgpu, headless). Later: images and more widgets for mods, a mod's own
   window parts, typed hook signatures generated from `ffx.sym`.
