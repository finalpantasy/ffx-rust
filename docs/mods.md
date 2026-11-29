# Mods

ffx-rust loads mods: folders with files that replace the game's own and
.NET assemblies that hook the game's functions by address. The first mod
is FPS unlock, shipped in every package and on by default.

Decisions (2026-11-29):
- **Code mods are C# on .NET 10.** ffx-rust hosts the runtime itself
  (`hostfxr`); every package bundles it, so players install nothing.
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
  dotnet/                     the bundled .NET runtime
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

## For modders

A code mod references `FfxRust.Modding` (the SDK, MIT, in this
repository under `mods/sdk`) and has one class deriving from `Mod`:

```csharp
public sealed class FpsUnlock : Mod {
    public override void Load(ModContext ctx) {
        // runs once, before the game boots
        ctx.Hook(0x00821e80, Conv.Cdecl, words: 1, OnFrameSync);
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
- **Arguments and results** are the original's: `call.Arg(i)` (32-bit
  words, `ArgF(i)` as a float), `call.Ecx`/`Edx` for `thiscall` and
  `fastcall`, `call.Eax`, `call.Edx`, `call.St0` for the result.
  Changing an argument before `Next()` passes the change on.
- **Calling game functions:** `Game.Call(addr, conv, args...)`, also
  from a hook.
- **Game memory:** `Game.Ptr<T>(addr)` is a pointer to the game's
  address `addr` (an unmanaged `T`); `Game.Read<T>`/`Write<T>`. Game
  addresses are 32-bit and so are pointers stored in game memory:
  `Game.Ptr<T>(*(uint*)p)` follows one.
- **Settings, logging, files:** `ctx.Settings` (the mod's TOML),
  `ctx.Log`, `ctx.ModFolder`.
- **The frame:** `ctx.Frame` events (`BeforeTick`, `AfterTick`,
  `BeforePresent`), and the presentation's controls ffx-rust offers mods
  (vsync, a frame-rate cap).

## How it works

- **Loading** (`crates/ffx-host/src/mods.rs`): before the game boots,
  ffx-rust reads `mods/*/mod.toml` and `mods.toml`, puts each enabled
  mod's `files/` in front of the game folder, and when a mod has an
  assembly starts .NET from `dotnet/` beside it (`hostfxr`,
  `hostfxr_initialize_for_runtime_config`, then
  `load_assembly_and_get_function_pointer`), loads the SDK and hands it
  a table of ffx-rust's functions (hook, call, log, the arena's base).
  The SDK loads each mod in its own `AssemblyLoadContext` and runs its
  `Load`.
- **Hooks** live in the function table: a hooked address gets an entry
  whose port runs the chain (`Port::Hooked`); the replaced entry is the
  chain's end. `Exec::call` finds it as it finds any port, so a hook
  costs one call into .NET per call of the function.
- **Memory** is the arena: a game address is an offset from its base
  (docs/host.md, "The arena"), which the SDK adds.
- **Files:** a game file a mod's `files/` holds (the same path as in the
  game folder or in an archive, without case) is read from there.

## Packages

`tools/package-release.sh` puts three things beside the programs:

- `modding/`: the SDK, built by `tools/build-mods.py` (`dotnet build -c
  Release`, deterministic, no PDBs, build paths mapped to `/ffx-rust`).
- `mods/<id>/`: the bundled mods (`tools/release/bundled-mods.txt`, folders
  under `mods/`), built the same way, without a copy of the SDK.
- `dotnet/`: Microsoft's .NET runtime for the package's platform
  (`tools/fetch-dotnet.py`): the version, address and SHA-512 per platform
  are pinned in `tools/release/dotnet-runtime.txt`, the download is
  checked against the hash and cached in `target/package/cache`. Its
  licence and notices go to `licences/dotnet-LICENSE.txt` and
  `licences/dotnet-ThirdPartyNotices.txt`. About 80 MB unpacked.

The package check (`tools/release-files.py check`) allows `dotnet/` and
the bundled mods' files (`mod.toml`, `settings.default.toml`,
`README.txt`, assemblies and their `.deps.json`/`.runtimeconfig.json`)
by place and kind, requires the runtime's `host/fxr/` and
`shared/Microsoft.NETCore.App/`, and searches their strings like every
other file's. The release workflow installs the .NET 10 SDK
(`actions/setup-dotnet`) and caches the runtime by its pin.

To move to a newer runtime, take the `dotnet-runtime-*` files of the
release from Microsoft's `releases.json` (address and `hash`) into
`dotnet-runtime.txt`.

## Plan

1. **Loader and files.** `mods.rs`: discovery, `mod.toml`, `mods.toml`,
   the order, `FFX_NO_MODS`/`FFX_MODS`; file overrides for the game
   folder, then for the archives' files. Tests with a mod folder in a
   temporary directory.
2. **.NET host and the SDK.** `hostfxr` from `dotnet/` beside ffx-rust
   (development: `DOTNET_ROOT` or the system's), the SDK (`mods/sdk`),
   hooks through the function table (`Port::Hooked`), `Game.Call`,
   memory, logging, settings. A test mod that hooks a function and
   counts its calls, on Windows and Linux.
3. **FPS unlock as a mod** (`mods/fps-unlock`): the ffx-mods mod (MIT,
   the user's) moved onto this API. Its code patches become hooks or
   options ffx-rust offers; vsync and the frame-rate cap through the
   presentation's controls. On by default, vsync on. In-game tests:
   camera, characters, cloth, effects, the time scale.
4. **Packages.** CI builds the SDK and the bundled mods (`dotnet
   publish`) and puts the .NET runtime (Microsoft's official build for
   the package's platform, checked by hash) into `dotnet/`. The launcher
   lists the mods and turns them on and off.
5. **Fahrenheit proposal.** A write-up for the Fahrenheit crew: what a
   64-bit ffx-rust backend in Fahrenheit needs (address translation,
   32-bit pointer fields, hooks through ffx-rust's API instead of code
   patches, its GUI on ffx-rust's overlay).
6. Later: an in-game overlay for mod settings (FPS unlock's F8 window),
   typed hook signatures generated from `ffx.sym`.
