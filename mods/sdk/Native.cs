// The structures ffx-rust and the SDK share (crates/ffx-host/src/mods/dotnet.rs).
using System.Runtime.InteropServices;

namespace FfxRust.Modding;

/// <summary>ffx-rust's functions for the SDK (<c>Api</c> in dotnet.rs).</summary>
[StructLayout(LayoutKind.Sequential)]
internal unsafe struct NativeApi {
    public uint Size;
    public uint Version;
    public delegate* unmanaged<int, byte*, nuint, void> Log;
    public delegate* unmanaged<uint, uint, int> Hook;
    public delegate* unmanaged<CallFrame*, void> Next;
    public delegate* unmanaged<uint, uint, uint, uint, uint*, uint, uint, CallOut*, int> Call;
    public delegate* unmanaged<byte*> Arena;
    public delegate* unmanaged<double, int> FrameInterval;
    public delegate* unmanaged<int, int> Vsync;
    public delegate* unmanaged<uint> RefreshHz;
    public delegate* unmanaged<uint, uint, uint> Alloc;
    public delegate* unmanaged<byte*, nuint, byte*, nuint, void> OverlayText;
    public delegate* unmanaged<byte*, nuint, byte*, nuint, void> SettingsShow;
    public delegate* unmanaged<int> OverlayOpen;
    public delegate* unmanaged<float, int> XrRequest;
    public delegate* unmanaged<int> XrStatus;
    public delegate* unmanaged<float*, void> XrHead;
    public delegate* unmanaged<float*, void> XrEyes;
    public delegate* unmanaged<float*, int, void> XrSetView;
    public delegate* unmanaged<void> XrRecenter;
}

/// <summary>What a frame hands the mods (<c>FrameInfo</c> in dotnet.rs).</summary>
[StructLayout(LayoutKind.Sequential)]
internal unsafe struct FrameInfo {
    public uint Size;
    public uint Presses;
    public ushort* Press;
    public byte* Held;
    public byte* Settings;
    public nuint SettingsLen;
}

/// <summary>One hooked call (<c>CallFrame</c> in dotnet.rs).</summary>
[StructLayout(LayoutKind.Sequential)]
internal unsafe struct CallFrame {
    public uint Addr;
    public uint Conv;
    public uint Ecx;
    public uint Edx;
    public uint* Stack;
    public uint Words;
    public uint Eax;
    public uint RetEdx;
    public uint Flags;
    public double St0;
    public nint Exec;
    // the host's Next: a u32 and a usize
    public uint NextChain;
    public nuint NextLeft;
    public uint Caller;

    public const uint RetEax = 1, RetEdxFlag = 2, RetSt0 = 4;
}

/// <summary>A call's registers after it returned (<c>CallOut</c>).</summary>
[StructLayout(LayoutKind.Sequential)]
internal struct CallOut {
    public uint Eax;
    public uint Edx;
    public double St0;
}

/// <summary>What <c>Start</c> hands back (<c>Callbacks</c>).</summary>
[StructLayout(LayoutKind.Sequential)]
internal unsafe struct Callbacks {
    public delegate* unmanaged<uint, CallFrame*, void> Dispatch;
    public delegate* unmanaged<FrameInfo*, void> Frame;
}
