// ffx-rust's way into the SDK: Start loads the mods, Dispatch runs their hooks.
using System.Reflection;
using System.Runtime.CompilerServices;
using System.Runtime.InteropServices;
using System.Runtime.Loader;
using System.Text;
using System.Text.Json;

namespace FfxRust.Modding;

/// <summary>Called by ffx-rust (crates/ffx-host/src/mods/dotnet.rs); not for mods.</summary>
public static unsafe class Host {
    internal static NativeApi* Api;
    private static readonly List<(Mod Owner, string Id, HookFn Fn)> Hooks = [];
    private static readonly List<ModContext> Loaded = [];
    private static bool _loading;

    private sealed record ModEntry(string id, string name, string folder, string assembly, string data);
    private sealed record StartInfo(uint api, ModEntry[] mods);

    /// <summary>
    ///     Loads each mod's assembly in a context of its own and runs its <see cref="Mod.Load" />. 0: started (a mod
    ///     that fails is logged and left out).
    /// </summary>
    [UnmanagedCallersOnly]
    public static int Start(NativeApiHandle api, byte* json, int len, CallbacksHandle callbacks) {
        try {
            Api = (NativeApi*)api.Ptr;
            ((Callbacks*)callbacks.Ptr)->Dispatch = &Dispatch;
            ((Callbacks*)callbacks.Ptr)->Frame = &OnFrame;
            StartInfo? info = JsonSerializer.Deserialize<StartInfo>(new ReadOnlySpan<byte>(json, len));
            if (info is null) return 1;
            _loading = true;
            foreach (ModEntry m in info.mods) LoadMod(m);
            _loading = false;
            return 0;
        }
        catch (Exception e) {
            Log.Write(2, $"FfxRust.Modding: {e}");
            return 2;
        }
    }

    private static void LoadMod(ModEntry entry) {
        try {
            var context = new ModLoadContext(entry.assembly);
            Assembly asm = context.LoadFromAssemblyPath(entry.assembly);
            Type[] types = asm.GetTypes().Where(t => t.IsSubclassOf(typeof(Mod)) && !t.IsAbstract).ToArray();
            if (types.Length != 1) {
                Log.Write(2, $"{entry.id}: {types.Length} classes derive from Mod in {Path.GetFileName(entry.assembly)} (one is needed)");
                return;
            }
            var mod = (Mod)Activator.CreateInstance(types[0])!;
            var ctx = new ModContext(mod, entry.id, entry.name, entry.folder, entry.data);
            mod.Context = ctx;
            mod.Load(ctx);
            Loaded.Add(ctx);
            Log.Write(0, $"{entry.id}: loaded ({ctx.HookCount} hooks)");
        }
        catch (Exception e) {
            Log.Write(2, $"{entry.id}: not loaded: {e}");
        }
    }

    internal static bool Hook(ModContext ctx, uint addr, HookFn fn) {
        if (!_loading) throw new InvalidOperationException("hooks are added in Mod.Load, before the game runs");
        uint id = (uint)Hooks.Count;
        Hooks.Add((ctx.Mod, ctx.Id, fn));
        int rc = Api->Hook(addr, id);
        if (rc != 0) {
            Log.Write(2, $"{ctx.Id}: cannot hook 0x{addr:x8} (no function there)");
            return false;
        }
        return true;
    }

    [UnmanagedCallersOnly]
    private static void Dispatch(uint id, CallFrame* frame) {
        var call = new Call(frame);
        (Mod owner, string modId, HookFn fn) = Hooks[(int)id];
        try {
            fn(ref call);
        }
        catch (GameStoppedException) {
            // the run ends: nothing more to do in the game
        }
        catch (Exception e) {
            Log.Write(2, $"{modId}: hook at 0x{frame->Addr:x8} failed: {e}");
            // the game goes on as if the hook weren't there
            if (!call.WentOn) call.Next();
        }
    }

    /// <summary>
    ///     Before a frame is presented (the render thread): the keys for <see cref="Keys" />, the mod window's changes
    ///     into each mod's <see cref="ModContext.Settings" /> (<see cref="ModContext.SettingsChanged" />), then each
    ///     mod's <see cref="ModContext.Frame" />.
    /// </summary>
    [UnmanagedCallersOnly]
    private static void OnFrame(FrameInfo* info) {
        try {
            Keys.Begin(new ReadOnlySpan<byte>(info->Held, 256), new ReadOnlySpan<ushort>(info->Press, (int)info->Presses));
            if (info->SettingsLen > 0) {
                string[] parts = Encoding.UTF8.GetString(info->Settings, (int)info->SettingsLen).Split('\0');
                Dictionary<string, List<KeyValuePair<string, string>>> byMod = [];
                for (int i = 0; i + 2 < parts.Length; i += 3) {
                    if (!byMod.TryGetValue(parts[i], out var list)) byMod[parts[i]] = list = [];
                    list.Add(new(parts[i + 1], parts[i + 2]));
                }
                foreach (ModContext ctx in Loaded) {
                    if (byMod.TryGetValue(ctx.Id, out var changes)) ctx.RaiseSettingsChanged(changes);
                }
            }
            foreach (ModContext ctx in Loaded) ctx.RaiseFrame();
        }
        catch (Exception e) {
            Log.Write(2, $"FfxRust.Modding: frame: {e}");
        }
    }

    /// <summary>A mod's assemblies: its own, with the SDK shared with ffx-rust's.</summary>
    private sealed class ModLoadContext(string path) : AssemblyLoadContext(Path.GetFileNameWithoutExtension(path)) {
        private readonly AssemblyDependencyResolver _resolver = new(path);

        protected override Assembly? Load(AssemblyName name) {
            if (name.Name == typeof(Mod).Assembly.GetName().Name) return typeof(Mod).Assembly;
            string? p = _resolver.ResolveAssemblyToPath(name);
            return p is null ? null : LoadFromAssemblyPath(p);
        }

        protected override nint LoadUnmanagedDll(string name) {
            string? p = _resolver.ResolveUnmanagedDllToPath(name);
            return p is null ? 0 : LoadUnmanagedDllFromPath(p);
        }
    }
}

/// <summary>A pointer ffx-rust passes (the API table).</summary>
#pragma warning disable CS0649 // set by ffx-rust
public readonly struct NativeApiHandle { internal readonly nint Ptr; }

/// <summary>A pointer ffx-rust passes (the callbacks it gets back).</summary>
public readonly struct CallbacksHandle { internal readonly nint Ptr; }
#pragma warning restore CS0649

/// <summary>The log: ffx-rust's own (its console, its log file).</summary>
public static unsafe class Log {
    internal static void Write(int level, string text) {
        if (Host.Api is null) return;
        byte[] bytes = Encoding.UTF8.GetBytes(text);
        fixed (byte* p = bytes) Host.Api->Log(level, p, (nuint)bytes.Length);
    }

    /// <summary>An information line.</summary>
    public static void Info(string text) => Write(0, text);

    /// <summary>A warning.</summary>
    public static void Warn(string text) => Write(1, text);

    /// <summary>An error.</summary>
    public static void Error(string text) => Write(2, text);
}
