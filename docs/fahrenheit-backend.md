# A 64-bit ffx-rust backend for Fahrenheit

A proposal, not a plan with a date (`docs/mods.md`, Plan item 5). It says
what a Fahrenheit backend for ffx-rust needs, so that a Fahrenheit mod can
run in ffx-rust with small changes. The backend belongs in Fahrenheit's
repository and with its crew; no Fahrenheit code is in ffx-rust and none
is proposed to be. ffx-rust offers an interface (below); Fahrenheit
decides what to build on it.

Facts about Fahrenheit are from its public documentation (the
`docs/` folder of `fahrenheit-crew/fahrenheit`, read 2026-12-02). It is
LGPL-3.0-or-later; ffx-rust is MIT OR Apache-2.0. Calling across a
documented interface keeps the two apart.

## What a Fahrenheit mod is

- A folder `mods/<id>/` with `<id>.manifest.json`, `<id>.dll` (managed,
  with its `.deps.json` and `.runtimeconfig.json`), and optional `efl/x/`
  (files for `FFX_Data.vbf`), `efl/x2/` (FFX-2), `lang/` and `resources/`.
  A file named `loadorder` in `mods/` lists the mods to load.
- The DLL holds modules (classes deriving from `FhModule`). A module is
  built, then `init` runs; hooks are set in `init` and game functions are
  callable after it.
- A game function is a call handle: a delegate type with the calling
  convention and signature, and a location (an address, or an offset in a
  named library such as `fmodex.dll`). Hooks go in load order, and a hook
  either returns or passes on to the next with `chain_from`.
- Addresses and pointers are `nint`. Fahrenheit runs inside the 32-bit
  `FFX.exe` process, where that is 4 bytes.

## What ffx-rust is, for a backend

- A 64-bit process. The game's memory is the arena, one 4 GB block; a game
  address is a `u32` offset from its base (`docs/host.md`, "The arena").
  `FFX.exe`'s image is at `0x00400000` in it, so the addresses in
  `symbols/ffx.sym` are game addresses.
- No machine code of `FFX.exe` runs in the release. Its functions are
  Rust ports in one function table, keyed by the original address. A mod
  hooks an entry (`ctx.Hook(addr, hook)`, or `ctx.Hook(addr, caller,
  hook)` for the calls one function makes); the hooks form a chain, each
  calling `Next()` to go on (`docs/mods.md`, "For modders"). An address
  without an entry cannot be hooked: `ctx.Hook` returns false and logs it.
- The interface is a C table of functions (`Api` in
  `crates/ffx-host/src/mods/dotnet.rs`, mirrored in `mods/sdk/Native.cs`):
  hook, call a game function, read the arena's base, allocate game
  memory, log, overlay text and window, settings. `api = 1` in `mod.toml`
  names its version. The runtime is the player's .NET 10, hosted by
  ffx-rust (`hostfxr`).

## What the backend has to do

1. **Translate addresses.** Every game address a module holds, writes or
   reads is a `u32`. A host pointer is `arena base + address`. The backend
   keeps the two apart in its types (a game address type that is not
   `nint`) and converts at the edge: ffx-rust's `Game.Ptr<T>(addr)` and
   `Game.Read/Write` do it for the SDK's own users. Fahrenheit's
   absolute addresses (the `FFX.exe` ones) are already game addresses;
   offsets in a named library (`fmodex.dll`, `iggy_w32.dll`) have no
   target, because ffx-rust implements FMOD's 40 imports and Iggy's in
   Rust (`docs/host.md`). A call handle on one of those needs an ffx-rust
   entry first.
2. **Make pointer fields 32 bits.** A struct the game owns holds 4-byte
   pointers. Fahrenheit's struct definitions that use `nint` for them are
   8 bytes in a 64-bit process and shift every field after. They need a
   4-byte type (`u32` read through the arena), and arrays of pointers are
   arrays of `u32`. The same holds for a pointer a module stores into game
   memory: it must be a game address of memory the game can see
   (`Game.Alloc` gives some; a managed or native heap address does not
   fit in 32 bits).
3. **Hooks through ffx-rust's API, not code patches.** A Fahrenheit hook
   on a function entry maps to `ctx.Hook`: the delegate's arguments are
   `call.Arg(i)`, `Ecx`/`Edx` for `thiscall` and `fastcall`, and the
   original is `call.Next()` (with `Game.Call(addr, conv, args)` for other
   calls). What cannot map:
   - a byte patch of code, or a hook inside a function: there is no code
     to patch and no entry inside a function. The patch needs the effect
     it had, written as a hook of the function around it, or as an option
     ffx-rust gives (FPS unlock turned its limiter patches into
     `Frame.SetInterval` and `Frame.SetVsync`, `docs/fps-unlock.md`);
   - a hook of a function ffx-rust has no entry for (the log says so at
     the start; the entry is a small addition to ffx-rust's port list);
   - reading `.text` for a signature scan: the release maps only the
     data sections.
4. **Put its GUI on ffx-rust's overlay.** ffx-rust draws one overlay at
   the D3D11 layer's `Present` (and the wgpu device's): corner text and a
   window on F8, built from a mod's `settings.default.toml` hints
   (`docs/mods.md`, "Settings for players to change"). A backend maps a
   module's settings to that file and its status text to
   `ctx.Overlay.Show`. A GUI of its own that draws with another library
   needs a drawing call the interface does not have yet (the plan lists
   images and more widgets for mods under "Later"). Fahrenheit's
   compatibility notes already show how fragile injected overlays are
   (RivaTuner needs a setting for Fahrenheit's UI); the overlay inside
   ffx-rust avoids a second injection.
5. **Keep the files path.** ffx-rust reads a mod's `efl/x/` already
   (`docs/mods.md`, "Using existing FFX mods"); `efl/x2/` is FFX-2's and
   is skipped. Fahrenheit's integrated file loader and ffgriever's loader
   exclude each other, and in ffx-rust neither DLL loads.
6. **Load order and state.** Fahrenheit's `loadorder` file maps to the
   order in `mods.toml`. Its `saves/` and `state/` folders (save sets with
   a state file per module) are Fahrenheit's own; ffx-rust uses the game's
   Documents folder for saves, the same files as `FFX.exe`
   (`docs/formats/save.md`), and a mod's settings folder
   (`ctx.DataFolder`).
7. **Threads.** A hook runs on the thread that made the call;
   `Game.Call` is only for game threads. `ctx.Frame` runs on the render thread and may read memory
   but not call game functions. A module written for Fahrenheit's
   threading may assume less.

## What to check first

- The addresses Fahrenheit's own mods hook, against `symbols/ffx.sym` and
  the function table: how many are function entries ffx-rust has. This
  needs a list from Fahrenheit; without it nothing is claimed here.
- One small module end to end (a hook that logs a call, one that changes
  an argument), then a mod that writes game memory through pointers, which
  tests items 1 and 2 together.
- The Cheat Engine rule in `docs/mods.md` (a process address is the base
  plus the game address) is the same translation; `tools/ce-addr.py`
  finds the base of a running process.

## What ffx-rust does not promise

The mod API is `api = 1` and may change before 1.0. Mods are not
sandboxed, as in Fahrenheit. A function a mod hooks may be replaced by a
different port later: the address and calling convention stay, the
internals do not.
