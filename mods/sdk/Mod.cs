// What a mod sees: its base class, its context, hooked calls and the game.
using System.Runtime.CompilerServices;

namespace FfxRust.Modding;

/// <summary>A mod: one class per mod assembly derives from this.</summary>
public abstract class Mod {
    /// <summary>The mod's context, set before <see cref="Load" />.</summary>
    public ModContext Context { get; internal set; } = null!;

    /// <summary>Runs once, before the game boots: add hooks here.</summary>
    public abstract void Load(ModContext ctx);
}

/// <summary>A hook: the call, which it passes on with <see cref="Call.Next" /> (or doesn't, to replace the function).</summary>
public delegate void HookFn(ref Call call);

/// <summary>A function's calling convention in FFX.exe (<c>symbols/ffx.sym</c> names them).</summary>
public enum Conv : uint {
    /// <summary>Arguments on the stack, the caller pops them.</summary>
    Cdecl = 0,
    /// <summary>Arguments on the stack, the callee pops them.</summary>
    Stdcall = 1,
    /// <summary><c>this</c> in <c>ecx</c>, the rest on the stack.</summary>
    Thiscall = 2,
    /// <summary>The first two in <c>ecx</c> and <c>edx</c>, the rest on the stack.</summary>
    Fastcall = 3,
    /// <summary>As <see cref="Fastcall" />, the caller pops.</summary>
    FastcallCallerPops = 4,
}

/// <summary>What a mod has: its id and folders, its hooks, its log.</summary>
public sealed class ModContext {
    internal ModContext(Mod mod, string id, string name, string folder, string data) {
        Mod = mod;
        Id = id;
        Name = name;
        ModFolder = folder;
        DataFolder = data;
        _settings = new Lazy<ModSettings>(() => ModSettings.Load(this));
    }

    private readonly Lazy<ModSettings> _settings;

    internal Mod Mod { get; }
    internal int HookCount { get; private set; }

    /// <summary>The mod's id (<c>mod.toml</c>).</summary>
    public string Id { get; }

    /// <summary>The mod's name.</summary>
    public string Name { get; }

    /// <summary>The mod's folder (its assembly, its <c>settings.default.toml</c>).</summary>
    public string ModFolder { get; }

    /// <summary>The player's folder for this mod (its <c>settings.toml</c>); created on first use.</summary>
    public string DataFolder { get; }

    /// <summary>
    ///     The mod's settings: <c>settings.toml</c> in <see cref="DataFolder" />, written from the mod's
    ///     <c>settings.default.toml</c> on its first start; a key it lacks has the default's value.
    /// </summary>
    public ModSettings Settings => _settings.Value;

    /// <summary>
    ///     Hooks the function at <paramref name="addr" /> (its address in FFX.exe). Several mods may hook one
    ///     function: the hook added last runs first. Only in <see cref="Mod.Load" />. False when nothing is there to
    ///     hook (logged).
    /// </summary>
    public bool Hook(uint addr, HookFn hook) {
        bool ok = Host.Hook(this, addr, hook);
        if (ok) HookCount++;
        return ok;
    }

    /// <summary>
    ///     Hooks the calls <paramref name="caller" /> (a function's address in FFX.exe) makes to the function at
    ///     <paramref name="addr" />: <paramref name="hook" /> runs for those, and every other call goes on as if it
    ///     weren't there (<see cref="Call.Caller" />).
    /// </summary>
    public bool Hook(uint addr, uint caller, HookFn hook) =>
        Hook(addr, (ref Call call) => {
            if (call.Caller == caller) hook(ref call);
            else call.Next();
        });

    /// <summary>
    ///     Every drawn frame, before it is presented, on the render thread (not the game's): read
    ///     <see cref="Keys" />, update <see cref="Overlay" /> text, change <see cref="Frame" />'s controls here. Runs
    ///     while the overlay is on (a player's run with mods; not under the test harness or in replays). No
    ///     <see cref="Game.Call" /> here (it is not on a game thread); game memory may be read. A handler that throws is
    ///     logged and not called again.
    /// </summary>
    public event Action? Frame;

    /// <summary>
    ///     The player changed settings in the mod window (F8): <see cref="Settings" /> holds the new values. Raised on
    ///     the render thread before <see cref="Frame" />, once per frame with the keys changed then (a slider being
    ///     dragged: every frame). ffx-rust writes them into <c>settings.toml</c> once the control is let go; a setting
    ///     marked <c>@restart</c> needs no handling until the next start.
    /// </summary>
    public event Action<SettingsChange>? SettingsChanged;

    /// <summary>What the mod draws over the game (corner text).</summary>
    public ModOverlay Overlay => _overlay ??= new ModOverlay(Id);

    private ModOverlay? _overlay;
    private bool _frameFailed;

    internal void RaiseFrame() {
        if (_frameFailed || Frame is not { } f) return;
        try {
            f();
        }
        catch (Exception e) {
            _frameFailed = true;
            Error($"its Frame handler failed and is not called again: {e}");
        }
    }

    internal void RaiseSettingsChanged(IReadOnlyList<KeyValuePair<string, string>> changes) {
        Settings.Apply(changes);
        try {
            SettingsChanged?.Invoke(new SettingsChange(changes.Select(c => c.Key).ToArray()));
        }
        catch (Exception e) {
            Error($"its SettingsChanged handler failed: {e}");
        }
    }

    /// <summary>An information line in ffx-rust's log, with the mod's id.</summary>
    public void Log(string text) => Modding.Log.Info($"{Id}: {text}");

    /// <summary>A warning in ffx-rust's log, with the mod's id.</summary>
    public void Warn(string text) => Modding.Log.Warn($"{Id}: {text}");

    /// <summary>An error in ffx-rust's log, with the mod's id.</summary>
    public void Error(string text) => Modding.Log.Error($"{Id}: {text}");
}

/// <summary>One call of a hooked function: its arguments, the rest of the chain, its result.</summary>
public unsafe ref struct Call {
    private readonly CallFrame* _f;
    internal bool WentOn;

    internal Call(CallFrame* f) {
        _f = f;
        WentOn = false;
    }

    /// <summary>The function's address.</summary>
    public readonly uint Address => _f->Addr;

    /// <summary>Its convention.</summary>
    public readonly Conv Conv => (Conv)_f->Conv;

    /// <summary>The function that made the call (its address in FFX.exe), 0 when unknown.</summary>
    public readonly uint Caller => _f->Caller;

    /// <summary><c>ecx</c> (<c>this</c> of a <see cref="Conv.Thiscall" />).</summary>
    public readonly ref uint Ecx => ref _f->Ecx;

    /// <summary><c>edx</c>.</summary>
    public readonly ref uint Edx => ref _f->Edx;

    /// <summary>How many stack words the caller passed.</summary>
    public readonly int Words => (int)_f->Words;

    /// <summary>
    ///     Argument <paramref name="i" /> in the function's order: the register ones first (<c>this</c> for a
    ///     <see cref="Conv.Thiscall" />), then the stack words. Writable: a change before <see cref="Next" /> is passed on.
    /// </summary>
    public readonly ref uint Arg(int i) {
        int regs = Conv switch { Conv.Thiscall => 1, Conv.Fastcall or Conv.FastcallCallerPops => 2, _ => 0 };
        if (i < regs) return ref i == 0 ? ref _f->Ecx : ref _f->Edx;
        int s = i - regs;
        if ((uint)s >= _f->Words) throw new ArgumentOutOfRangeException(nameof(i));
        return ref _f->Stack[s];
    }

    /// <summary>Argument <paramref name="i" /> as a float (a 32-bit float argument).</summary>
    public readonly float ArgF(int i) => BitConverter.UInt32BitsToSingle(Arg(i));

    /// <summary>Sets argument <paramref name="i" /> to a float.</summary>
    public readonly void SetArgF(int i, float v) => Arg(i) = BitConverter.SingleToUInt32Bits(v);

    /// <summary>Runs the rest of the chain (the hooks added before this one, then the function) with the arguments as they are now.</summary>
    public void Next() {
        WentOn = true;
        Host.Api->Next(_f);
    }

    /// <summary>The result in <c>eax</c> (after <see cref="Next" />, or set to replace it).</summary>
    public readonly uint Eax {
        get => _f->Eax;
        set { _f->Eax = value; _f->Flags |= CallFrame.RetEax; }
    }

    /// <summary>The result in <c>edx</c> (the high half of a 64-bit one).</summary>
    public readonly uint EdxResult {
        get => _f->RetEdx;
        set { _f->RetEdx = value; _f->Flags |= CallFrame.RetEdxFlag; }
    }

    /// <summary>A float result (<c>ST0</c>).</summary>
    public readonly double St0 {
        get => _f->St0;
        set { _f->St0 = value; _f->Flags |= CallFrame.RetSt0; }
    }

    /// <summary>Whether the function returned a float (<c>ST0</c>).</summary>
    public readonly bool HasSt0 => (_f->Flags & CallFrame.RetSt0) != 0;
}

/// <summary>The game: its functions and its memory.</summary>
public static unsafe class Game {
    private static byte* _base;

    private static byte* Base {
        get {
            if (_base == null) _base = Host.Api->Arena();
            if (_base == null) throw new InvalidOperationException("the game's memory exists once the game booted");
            return _base;
        }
    }

    /// <summary>A pointer to game address <paramref name="addr" />. Game addresses (and pointers stored in game memory) are 32-bit.</summary>
    [MethodImpl(MethodImplOptions.AggressiveInlining)]
    public static T* Ptr<T>(uint addr) where T : unmanaged => (T*)(Base + addr);

    /// <summary>The game address of a pointer <see cref="Ptr{T}" /> gave.</summary>
    public static uint Address(void* p) => (uint)((byte*)p - Base);

    /// <summary>Reads a <typeparamref name="T" /> at game address <paramref name="addr" />.</summary>
    public static T Read<T>(uint addr) where T : unmanaged => Unsafe.ReadUnaligned<T>(Base + addr);

    /// <summary>Writes a <typeparamref name="T" /> at game address <paramref name="addr" />.</summary>
    public static void Write<T>(uint addr, T value) where T : unmanaged => Unsafe.WriteUnaligned(Base + addr, value);

    /// <summary>
    ///     <paramref name="size" /> bytes of game memory for the mod, zeroed and aligned to <paramref name="align" />
    ///     (a power of two up to 4096): their game address, for what the mod hands the game by address (a matrix, an
    ///     argument block). They stay for the run. Once the game booted (from a hook).
    /// </summary>
    public static uint Alloc(uint size, uint align = 16) {
        uint at = Host.Api->Alloc(size, align);
        if (at == 0) throw new InvalidOperationException($"no game memory for {size} bytes (the mods' 1 MB is used up, or the game hasn't booted)");
        return at;
    }

    /// <summary>
    ///     Calls the game's function at <paramref name="addr" /> on the game thread (from a hook): its <c>eax</c>.
    ///     <paramref name="args" /> are its arguments in order (<c>this</c> first for a <see cref="Conv.Thiscall" />).
    /// </summary>
    public static uint Call(uint addr, Conv conv, params ReadOnlySpan<uint> args) => Invoke(addr, conv, args, 0).Eax;

    /// <summary>As <see cref="Call" /> for a function returning a float (<c>ST0</c>).</summary>
    public static float CallF(uint addr, Conv conv, params ReadOnlySpan<uint> args) => (float)Invoke(addr, conv, args, 1).St0;

    private static CallOut Invoke(uint addr, Conv conv, ReadOnlySpan<uint> args, uint flt) {
        int regs = conv switch { Conv.Thiscall => 1, Conv.Fastcall or Conv.FastcallCallerPops => 2, _ => 0 };
        uint ecx = args.Length > 0 && regs > 0 ? args[0] : 0;
        uint edx = args.Length > 1 && regs > 1 ? args[1] : 0;
        ReadOnlySpan<uint> stack = args.Length > regs ? args[regs..] : [];
        CallOut o = default;
        int rc;
        fixed (uint* s = stack) rc = Host.Api->Call(addr, (uint)conv, ecx, edx, s, (uint)stack.Length, flt, &o);
        return rc switch {
            0 => o,
            -2 => throw new GameStoppedException(),
            _ => throw new InvalidOperationException("Game.Call works on a game thread, from a hook"),
        };
    }
}

/// <summary>
///     The game stopped (the run ends) while a mod called into it (<see cref="Game.Call" />): the hook should return.
///     The SDK takes it quietly when it leaves the hook.
/// </summary>
public sealed class GameStoppedException() : Exception("the game stopped");

/// <summary>The presentation's controls: how often the game draws and presents (docs/mods.md, "The frame").</summary>
public static unsafe class Frame {
    /// <summary>
    ///     The frame limiter's interval: the game starts a frame once <paramref name="seconds" /> passed since the last
    ///     (0: at once, uncapped), instead of its own 2 vsyncs (1/29.97 s; 1 in the main menu). <c>null</c>: the
    ///     game's again. False before the game booted.
    /// </summary>
    public static bool SetInterval(double? seconds) => Host.Api->FrameInterval(seconds ?? -1) == 0;

    /// <summary>
    ///     Every present with vsync (<c>true</c>), without (<c>false</c>), or as the game's own setting has it
    ///     (<c>null</c>). False before the game booted.
    /// </summary>
    public static bool SetVsync(bool? on) => Host.Api->Vsync(on is null ? -1 : on.Value ? 1 : 0) == 0;

    /// <summary>The refresh rate of the monitor the game's window is on, in Hz; 0 when unknown.</summary>
    public static int RefreshRate => (int)Host.Api->RefreshHz();
}
