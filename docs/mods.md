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
  the listed ones, in name order.
- A mod's settings are `settings.toml` in its folder under the settings
  folder (`mods/<id>/settings.toml`), written from
  `settings.default.toml` on its first start.
- `FFX_NO_MODS=1` starts the game without any mod. Under the test
  harness and in replays no mod runs unless `FFX_MODS` names it.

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
- **The boundary:** a panic in a call from .NET (the executor's stop
  unwinds as one) is caught where it enters .NET, reported to the mod
  and raised again once the hook returned, so it never unwinds through
  .NET's frames.
- **The frame's controls** are the clock's (`Clock::set_frame_interval`,
  `set_vsync`): `Game_Main`'s loop and the virtual clock's limiter sleep
  read the interval, the `Renderer_PresentFlip` wrapper the vsync; the
  refresh rate is the platform's (`Platform::refresh_hz`: the monitor of
  the window on Windows, winit's on the native platform).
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
  under `mods/`), built the same way, without a copy of the SDK.

The .NET runtime is not in the package: the installer provides it.

The package check (`tools/release-files.py check`) allows the bundled
mods' files (`mod.toml`, `settings.default.toml`, `README.txt`,
assemblies and their `.deps.json`/`.runtimeconfig.json`) by place and
kind, and searches their strings like every other file's. The release
workflow installs the .NET 10 SDK (`actions/setup-dotnet`) to build them.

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
   counter and hotkeys wait for an overlay (6.). In-game tests: camera,
   characters, cloth, effects, the time scale.
4. **Packages.** CI builds the SDK and the bundled mods into the
   package; the installer sees to .NET 10 on the player's computer. The launcher
   lists the mods and turns them on and off.
5. **Fahrenheit proposal.** A write-up for the Fahrenheit crew: what a
   64-bit ffx-rust backend in Fahrenheit needs (address translation,
   32-bit pointer fields, hooks through ffx-rust's API instead of code
   patches, its GUI on ffx-rust's overlay).
6. Later: an in-game overlay for mod settings (FPS unlock's F8 window),
   typed hook signatures generated from `ffx.sym`.
