// SPDX-License-Identifier: MIT

using System.Globalization;
using FfxRust.Modding;

namespace Yuta.FfxMods.SpiraVr;

/// <summary>
///     Spira VR (mod <c>yuta.spira-vr</c>, docs/spira-vr.md): the game in a VR headset. It asks ffx-rust for an
///     OpenXR session at the start; each frame it turns the renderer's camera by the head and draws the world wider
///     than the game does, so there is world to look at; ffx-rust shows that world far away in the direction it was
///     drawn and the UI on a screen in front of the player, and the runtime keeps both in place as the head moves.
///     The game's own camera, and with it where the game puts its markers and menus, stays as it is.
/// </summary>
/// <remarks>
///     <para>
///         After RobertTee93's SpiraVR (MIT, a ReShade add-on for <c>FFX.exe</c>): the idea, head look on the game's
///         view with the menus on a panel in front, is theirs; the way here is ffx-rust's. Its hooks turn the renderer's
///         camera after <c>graphicCameraSetWorldMatrix</c> stored it (not the game's <c>g_CameraMatrix</c>, which the
///         game projects its markers with), widen the field of view at <c>graphicCameraSetFOVy</c> and
///         <c>graphicCameraSetAspectRatio</c> (only the renderer's), and ffx-rust splits the frame into world and UI
///         where the game starts drawing its UI, instead of telling them apart by their shaders.
///     </para>
///     <para>
///         The hooks pass the game through untouched on the desktop, on maps drawn as 2D layers, during movies and
///         with head look off: those frames go onto the screen in front.
///     </para>
/// </remarks>
public sealed class SpiraVr : Mod {
    /// <summary><c>graphicCameraSetWorldMatrix(view*)</c>: the renderer's camera from the game's 4×4 view.</summary>
    private const uint SetWorldMatrix = 0x00639860;

    /// <summary><c>graphicCameraSetFOVy(float* radians)</c>: the renderer's vertical field of view.</summary>
    private const uint SetFovY = 0x006395e0;

    /// <summary><c>graphicCameraSetAspectRatio(float* ratio)</c>: the renderer's aspect ratio (the PS2's 4/3).</summary>
    private const uint SetAspect = 0x006395c0;

    /// <summary>
    ///     <c>graphicCameraGetViewProjectionMatrix(out)</c>: the renderer's view-projection, which the game projects its
    ///     battle markers and other things with: it must be the game's own camera's.
    /// </summary>
    private const uint GetViewProjection = 0x00639590;

    /// <summary>
    ///     <c>graphicCameraSetWorldMatrixSub(view*, on)</c>: with <c>on</c>, the view to the scene's alternative camera
    ///     (<c>+0xfa3c</c>; <c>Cam_Apply</c> takes it for two magic effects' camera 1 instead of the main one).
    /// </summary>
    private const uint SetWorldMatrixSub = 0x00639b30;

    /// <summary>
    ///     <c>g_PhyreScene</c>: the scene; its camera world matrix is at <c>+0xfa04</c>, the alternative one at
    ///     <c>+0xfa3c</c> (12 floats each).
    /// </summary>
    private const uint PhyreScene = 0x00ccb9d8, CameraWorld = 0xfa04, CameraWorldAlt = 0xfa3c;

    /// <summary>
    ///     <c>g_PhyreScene3D</c> (byte): clear on a map drawn as 2D layers (docs/formats/scene-maps.md, "How the game
    ///     draws the 2D layers": the PS2's backgrounds through an orthographic camera, which no head turn moves).
    /// </summary>
    private const uint Scene3D = 0x00ccb9c0;

    /// <summary>The movie byte: the frame shows a movie instead of the world.</summary>
    private const uint MovieOn = 0x012fb8fb;

    /// <summary>
    ///     The shape of the game's 3D picture: the scene stores 16:9 for every 3D map (the PS2's 4/3 widened,
    ///     docs/formats/render.md, "Cameras").
    /// </summary>
    private const float GameAspect = 16f / 9f;

    private ModContext _ctx = null!;
    private VrSettings _settings = new();

    /// <summary>
    ///     Game memory for the floats the hooks pass on: the widened field of view and aspect, and the game's own two
    ///     for the view-projection.
    /// </summary>
    private uint _scratch;

    /// <summary>The game's own field of view and aspect as it passed them, and the camera before the turn.</summary>
    private float _gameFovY, _gameAspectArg;
    private readonly float[] _unturned = new float[12];

    /// <summary>Set while the mod calls the setters itself: its hooks let the call through.</summary>
    private bool _bypass;

    // this frame, as the hooks saw it (the game thread)
    private Fov _game = Fov.FromFovY(1f, GameAspect);
    private Fov _render = Fov.FromFovY(1f, GameAspect);
    private Quaternion _head = Quaternion.Identity;
    private bool _flat = true;
    /// <summary>What the last turn left in each scene camera (to tell a skipped store from a new one).</summary>
    private readonly float[] _turned = new float[12], _turnedAlt = new float[12];
    private bool _hasTurned, _hasTurnedAlt;
    private bool _statusShown;

    /// <summary>
    ///     <c>SPIRA_VR_TEST_HEAD=yaw,pitch</c> (degrees; yaw to the left, pitch up): a fixed head instead of the
    ///     headset's, for checking the turned camera in captures without a headset.
    /// </summary>
    private static readonly Quaternion? TestHead = ParseTestHead(Environment.GetEnvironmentVariable("SPIRA_VR_TEST_HEAD"));

    private VrSettings Settings => Volatile.Read(ref _settings);

    private static Quaternion? ParseTestHead(string? v) {
        string[] parts = (v ?? "").Split(',');
        if (parts.Length != 2
            || !float.TryParse(parts[0], NumberStyles.Float, CultureInfo.InvariantCulture, out float yaw)
            || !float.TryParse(parts[1], NumberStyles.Float, CultureInfo.InvariantCulture, out float pitch)) return null;
        const float Rad = MathF.PI / 180;
        return Quaternion.CreateFromAxisAngle(Vector3.UnitY, yaw * Rad) * Quaternion.CreateFromAxisAngle(Vector3.UnitX, pitch * Rad);
    }

    public override void Load(ModContext ctx) {
        _ctx = ctx;
        VrSettings s = VrSettings.From(ctx.Settings.Get);
        Volatile.Write(ref _settings, s);
        if (!s.Enabled) {
            ctx.Log("off (vr.enabled = false): the game stays on the monitor");
            return;
        }
        if (!Xr.Available) {
            ctx.Warn("this ffx-rust has no VR (an older one): the game stays on the monitor");
            return;
        }
        if (!Xr.Request(s.UiDistance)) {
            ctx.Warn("ffx-rust didn't take the request for VR (the game's device already exists)");
            return;
        }
        bool ok = ctx.Hook(SetWorldMatrix, OnSetWorldMatrix)
            & ctx.Hook(SetWorldMatrixSub, OnSetWorldMatrixSub)
            & ctx.Hook(SetFovY, OnSetFovY)
            & ctx.Hook(SetAspect, OnSetAspect)
            & ctx.Hook(GetViewProjection, OnGetViewProjection);
        if (!ok) ctx.Error("not every hook went in; head look may not work");
        ctx.Frame += OnFrame;
        ctx.SettingsChanged += _ => Volatile.Write(ref _settings, VrSettings.From(_ctx.Settings.Get));
        ctx.Log($"asked for VR: menus at {s.UiDistance.ToString(CultureInfo.InvariantCulture)} m, head look {(s.HeadLook ? "on" : "off")}, "
            + $"{s.Margin.ToString(CultureInfo.InvariantCulture)} % extra field of view ({ctx.Settings.Path})");
    }

    /// <summary>Why this frame keeps the game's own view (onto the screen in front); null: head look.</summary>
    private string? FlatReason(VrSettings s) =>
        !Xr.Running ? "the headset isn't showing the game"
        : !s.HeadLook ? "head look is off"
        : Game.Read<byte>(MovieOn) != 0 ? "a movie"
        : Game.Read<byte>(Scene3D) == 0 ? "a map drawn as 2D layers"
        : null;

    private string? _lastReason = "";

    /// <summary>Whether this frame keeps the game's own view; a change is logged.</summary>
    private bool Flat(VrSettings s) {
        string? why = FlatReason(s);
        if (why != _lastReason) {
            _ctx.Log(why is null ? "head look" : $"the screen in front: {why}");
            _lastReason = why;
        }
        return why is not null;
    }

    private uint Scratch() {
        if (_scratch == 0) _scratch = Game.Alloc(16, 16);
        return _scratch;
    }

    /// <summary>The renderer's field of view: the game's noted, the drawn one widened to the headset's.</summary>
    private void OnSetFovY(ref Call call) {
        if (_bypass) {
            call.Next();
            return;
        }
        uint p = call.Arg(0);
        VrSettings s = Settings;
        _flat = Flat(s);
        if (p == 0) {
            call.Next();
            return;
        }
        float fovY = Game.Read<float>(p);
        if (!float.IsFinite(fovY) || fovY <= 0 || fovY >= MathF.PI) {
            call.Next();
            return;
        }
        _gameFovY = fovY;
        _game = Fov.FromFovY(fovY, GameAspect);
        _render = _flat ? _game : ViewMath.Widen(_game, Xr.Eyes, s.Margin / 100f);
        if (_render != _game) {
            uint at = Scratch();
            Game.Write(at, ViewMath.FovY(_render));
            call.Arg(0) = at;
        }
        call.Next();
    }

    /// <summary>The renderer's aspect ratio: scaled as the widened extent's shape is to the game's.</summary>
    private void OnSetAspect(ref Call call) {
        uint p = call.Arg(0);
        if (_bypass) {
            call.Next();
            return;
        }
        if (p != 0 && _render != _game) {
            float a = Game.Read<float>(p);
            if (float.IsFinite(a) && a > 0) {
                _gameAspectArg = a;
                uint at = Scratch() + 4;
                Game.Write(at, a * ViewMath.Aspect(_render) / ViewMath.Aspect(_game));
                call.Arg(0) = at;
            }
        }
        call.Next();
    }

    /// <summary>The renderer's camera, once stored, turned by the head.</summary>
    private void OnSetWorldMatrix(ref Call call) {
        call.Next();
        Turn(CameraWorld, _turned, ref _hasTurned);
    }

    /// <summary>The alternative camera (<c>on</c> set), once stored, turned by the head.</summary>
    private void OnSetWorldMatrixSub(ref Call call) {
        bool on = call.Arg(1) != 0;
        call.Next();
        if (on) Turn(CameraWorldAlt, _turnedAlt, ref _hasTurnedAlt);
    }

    /// <summary>
    ///     Turns the scene camera at <paramref name="offset" /> by the head (unless the frame is flat, or the store
    ///     was skipped and it holds the last turn, <paramref name="last" />), and tells ffx-rust the frame's views.
    /// </summary>
    private void Turn(uint offset, float[] last, ref bool turned) {
        if (_flat) {
            _head = Quaternion.Identity;
            Xr.SetView(_game, _game, _head, flat: true);
            return;
        }
        uint scene = Game.Read<uint>(PhyreScene);
        if (scene == 0) return;
        Span<float> m = stackalloc float[12];
        for (int i = 0; i < 12; i++) m[i] = Game.Read<float>(scene + offset + (uint)(4 * i));
        // a skipped store (g_GraphicSkipFrame) leaves the last turned camera: not turned twice
        if (turned && m.SequenceEqual(last)) return;
        _head = TestHead ?? Xr.Head;
        ViewMath.TurnCamera(m, _head);
        if (offset == CameraWorld) {
            for (int i = 0; i < 12; i++) _unturned[i] = Game.Read<float>(scene + offset + (uint)(4 * i));
        }
        for (int i = 0; i < 12; i++) Game.Write(scene + offset + (uint)(4 * i), m[i]);
        m.CopyTo(last);
        turned = true;
        // what this frame is drawn with, for ffx-rust's layers at the present
        Xr.SetView(_game, _render, _head, flat: false);
    }

    /// <summary>
    ///     The view-projection the game asks for (its markers, what it projects): the game's own camera's, with its
    ///     own field of view, the turn and the widening taken back around the call and put back after it.
    /// </summary>
    private void OnGetViewProjection(ref Call call) {
        uint scene = Game.Read<uint>(PhyreScene);
        bool widened = _render != _game && _gameAspectArg > 0;
        if (_flat || !_hasTurned || scene == 0 || _bypass) {
            call.Next();
            return;
        }
        uint at = Scratch();
        _bypass = true;
        try {
            for (int i = 0; i < 12; i++) Game.Write(scene + CameraWorld + (uint)(4 * i), _unturned[i]);
            if (widened) {
                Game.Write(at + 8, _gameFovY);
                Game.Write(at + 12, _gameAspectArg);
                Game.Call(SetFovY, Conv.Cdecl, at + 8);
                Game.Call(SetAspect, Conv.Cdecl, at + 12);
            }
            call.Next();
        }
        finally {
            for (int i = 0; i < 12; i++) Game.Write(scene + CameraWorld + (uint)(4 * i), _turned[i]);
            if (widened) {
                Game.Call(SetFovY, Conv.Cdecl, at);
                Game.Call(SetAspect, Conv.Cdecl, at + 4);
            }
            _bypass = false;
        }
    }

    /// <summary>Before the present (while ffx-rust's overlay runs: a player's run): the keys, the status line.</summary>
    private void OnFrame() {
        VrSettings s = Settings;
        if (Keys.Pressed(Key.F7)) {
            Xr.Recenter();
            _ctx.Log("recentred (F7)");
        }
        if (Keys.Pressed(Key.F7, KeyMods.Shift)) {
            s = s with { HeadLook = !s.HeadLook };
            Volatile.Write(ref _settings, s);
            KeyValuePair<string, string> v = new("vr.head_look", s.HeadLook ? "true" : "false");
            // the window and the settings' values see it too (a later change there keeps it), then the file
            _ctx.Settings.Show([v]);
            try {
                _ctx.Settings.Write([v]);
            }
            catch (IOException e) {
                _ctx.Warn($"head look not saved: {e.Message}");
            }
            _ctx.Log($"head look {(s.HeadLook ? "on" : "off")} (Shift+F7)");
        }
        if (s.Status) {
            string line = Xr.Status switch {
                Xr.State.Running => $"VR · {(s.HeadLook ? "head look" : "screen")} · {Frame.RefreshRate} Hz",
                Xr.State.Idle => "VR · the headset shows something else",
                Xr.State.Unavailable => "VR · no headset (see the log)",
                Xr.State.Ended => "VR · ended",
                _ => "VR · starting",
            };
            _ctx.Overlay.Show("status", Corner.BottomLeft, line);
            _statusShown = true;
        }
        else if (_statusShown) {
            _ctx.Overlay.Show("status", Corner.BottomLeft, "");
            _statusShown = false;
        }
    }
}

/// <summary>The settings (<c>settings.default.toml</c>, table <c>vr</c>).</summary>
public sealed record VrSettings {
    public bool Enabled { get; init; } = true;
    public bool HeadLook { get; init; } = true;
    public float UiDistance { get; init; } = 2f;
    public float Margin { get; init; } = 15f;
    public bool Status { get; init; }

    public static VrSettings From(Func<string, string?> get) {
        VrSettings d = new();
        return new VrSettings {
            Enabled = Bool(get("vr.enabled"), d.Enabled),
            HeadLook = Bool(get("vr.head_look"), d.HeadLook),
            UiDistance = Math.Clamp(Number(get("vr.ui_distance"), d.UiDistance), 0.8f, 6f),
            Margin = Math.Clamp(Number(get("vr.margin"), d.Margin), 0f, 60f),
            Status = Bool(get("vr.status"), d.Status),
        };
    }

    private static bool Bool(string? v, bool fallback) => v switch {
        "true" => true,
        "false" => false,
        _ => fallback,
    };

    private static float Number(string? v, float fallback) =>
        float.TryParse(v, NumberStyles.Float, CultureInfo.InvariantCulture, out float f) && float.IsFinite(f) ? f : fallback;
}
