// What a mod shows over the game and the keys it reads (docs/mods.md, "The overlay").
using System.Text;

namespace FfxRust.Modding;

/// <summary>A corner of the screen.</summary>
public enum Corner : uint {
    /// <summary>Top left.</summary>
    TopLeft = 0,
    /// <summary>Top right.</summary>
    TopRight = 1,
    /// <summary>Bottom left.</summary>
    BottomLeft = 2,
    /// <summary>Bottom right.</summary>
    BottomRight = 3,
}

/// <summary>A line of overlay text and its colour (<c>0xRRGGBBAA</c>).</summary>
public readonly record struct OverlayLine(string Text, uint Color = OverlayLine.White) {
    /// <summary>White.</summary>
    public const uint White = 0xffffffff;
    /// <summary>The grey of secondary lines.</summary>
    public const uint Grey = 0xb3b3b3ff;
    /// <summary>A warning's yellow.</summary>
    public const uint Yellow = 0xffd94dff;
    /// <summary>A problem's red.</summary>
    public const uint Red = 0xff7366ff;

    /// <summary>A colour from its red, green, blue and alpha.</summary>
    public static uint Rgba(byte r, byte g, byte b, byte a = 255) => (uint)(r << 24 | g << 16 | b << 8 | a);

    /// <summary>A white line.</summary>
    public static implicit operator OverlayLine(string text) => new(text);
}

/// <summary>A mod's overlay (<see cref="ModContext.Overlay" />): text boxes in the screen's corners.</summary>
public sealed unsafe class ModOverlay {
    private readonly string _mod;

    internal ModOverlay(string mod) => _mod = mod;

    /// <summary>
    ///     Shows text box <paramref name="id" /> (the mod's own name for it) in <paramref name="corner" /> with
    ///     <paramref name="lines" />, until it is shown again or hidden. Boxes in one corner are stacked by the mods'
    ///     ids and theirs. From any thread; usually from <see cref="ModContext.Frame" />.
    /// </summary>
    public void Show(string id, Corner corner, params ReadOnlySpan<OverlayLine> lines) {
        if (Host.Api is null) return;
        using MemoryStream m = new();
        using (BinaryWriter w = new(m, Encoding.UTF8, leaveOpen: true)) {
            w.Write((uint)corner);
            w.Write((uint)lines.Length);
            foreach (OverlayLine l in lines) {
                byte[] t = Encoding.UTF8.GetBytes(l.Text);
                w.Write(l.Color);
                w.Write((uint)t.Length);
                w.Write(t);
            }
        }
        Send(id, m.ToArray());
    }

    /// <summary>Shows text box <paramref name="id" />: <paramref name="text" />'s lines, white.</summary>
    public void Show(string id, Corner corner, string text) {
        string[] parts = text.Split('\n');
        OverlayLine[] lines = new OverlayLine[parts.Length];
        for (int i = 0; i < parts.Length; i++) lines[i] = parts[i];
        Show(id, corner, lines);
    }

    /// <summary>
    ///     Shows <paramref name="lines" /> in the mod's part of the mod window (F8), under its settings: live numbers,
    ///     what it is doing, its hotkeys. Until shown again; nothing (no lines) hides them.
    /// </summary>
    public void ShowInWindow(params ReadOnlySpan<OverlayLine> lines) {
        if (lines.IsEmpty) Hide(WindowId);
        else Show(WindowId, InWindow, lines);
    }

    /// <summary>The id and the corner of <see cref="ShowInWindow" />'s lines (the overlay's "corner" 255).</summary>
    private const string WindowId = "#window";
    private const Corner InWindow = (Corner)255;

    /// <summary>Hides text box <paramref name="id" />.</summary>
    public void Hide(string id) {
        if (Host.Api is null) return;
        Send(id, []);
    }

    /// <summary>Whether the mod window (F8) is open.</summary>
    public static bool WindowOpen => Host.Api is not null && Host.Api->OverlayOpen() != 0;

    private void Send(string id, byte[] data) {
        byte[] name = Encoding.UTF8.GetBytes($"{_mod}/{id}");
        fixed (byte* pn = name)
        fixed (byte* pd = data)
            Host.Api->OverlayText(pn, (nuint)name.Length, pd, (nuint)data.Length);
    }
}

/// <summary>The settings the mod window changed (<see cref="ModContext.SettingsChanged" />).</summary>
public sealed class SettingsChange {
    internal SettingsChange(string[] keys) => Keys = keys;

    /// <summary>The dotted keys that changed (<c>frames.vsync</c>).</summary>
    public IReadOnlyList<string> Keys { get; }

    /// <summary>Whether <paramref name="key" /> changed.</summary>
    public bool Has(string key) => Keys.Contains(key);
}

#pragma warning disable CS1591 // the keys' names say it
/// <summary>A key: its Windows virtual key code (the same on every platform ffx-rust runs on).</summary>
public enum Key : byte {
    Backspace = 0x08, Tab = 0x09, Enter = 0x0d, Shift = 0x10, Ctrl = 0x11, Alt = 0x12, Pause = 0x13,
    Escape = 0x1b, Space = 0x20, PageUp = 0x21, PageDown = 0x22, End = 0x23, Home = 0x24,
    Left = 0x25, Up = 0x26, Right = 0x27, Down = 0x28, Insert = 0x2d, Delete = 0x2e,
    D0 = 0x30, D1, D2, D3, D4, D5, D6, D7, D8, D9,
    A = 0x41, B, C, D, E, F, G, H, I, J, K, L, M, N, O, P, Q, R, S, T, U, V, W, X, Y, Z,
    NumPad0 = 0x60, NumPad1, NumPad2, NumPad3, NumPad4, NumPad5, NumPad6, NumPad7, NumPad8, NumPad9,
    Multiply = 0x6a, Add = 0x6b, Subtract = 0x6d, Decimal = 0x6e, Divide = 0x6f,
    F1 = 0x70, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12,
}

/// <summary>The modifier keys held with a press.</summary>
[Flags]
public enum KeyMods {
    None = 0,
    Ctrl = 1,
    Shift = 2,
    Alt = 4,
}
#pragma warning restore CS1591

/// <summary>
///     The keyboard as the game's window gets it, for hotkeys: read in <see cref="ModContext.Frame" /> (the render
///     thread). A press is seen in the one frame after it happened. Nothing while the mod window's text field has the
///     keyboard; F8 is the mod window's.
/// </summary>
public static class Keys {
    private static readonly byte[] HeldNow = new byte[256];
    private static ushort[] _presses = [];

    internal static void Begin(ReadOnlySpan<byte> held, ReadOnlySpan<ushort> presses) {
        held.CopyTo(HeldNow);
        _presses = presses.ToArray();
    }

    /// <summary>Whether <paramref name="key" /> is held.</summary>
    public static bool Held(Key key) => (HeldNow[(int)key] & 0x80) != 0;

    /// <summary>The modifiers held now.</summary>
    public static KeyMods Modifiers =>
        (Held(Key.Ctrl) ? KeyMods.Ctrl : 0) | (Held(Key.Shift) ? KeyMods.Shift : 0) | (Held(Key.Alt) ? KeyMods.Alt : 0);

    /// <summary>
    ///     Whether <paramref name="key" /> was pressed since the last frame with exactly <paramref name="mods" /> held
    ///     (Ctrl+F9 is not Ctrl+Shift+F9). <paramref name="repeat" />: the keyboard's repeats of a held key count too.
    /// </summary>
    public static bool Pressed(Key key, KeyMods mods = KeyMods.None, bool repeat = false) {
        foreach (ushort p in _presses) {
            if ((p & 0xff) != (byte)key) continue;
            if (!repeat && (p & 0x100) != 0) continue;
            KeyMods m = ((p & 0x200) != 0 ? KeyMods.Ctrl : 0) | ((p & 0x400) != 0 ? KeyMods.Shift : 0) | ((p & 0x800) != 0 ? KeyMods.Alt : 0);
            if (m == mods) return true;
        }
        return false;
    }
}
