// VR through OpenXR (crates/ffx-host/src/xr.rs, docs/spira-vr.md).
using System.Numerics;

namespace FfxRust.Modding;

/// <summary>
///     A view's extent as the tangents of its half-angles: <see cref="Left" /> and <see cref="Down" /> negative, as
///     OpenXR's field of view after <c>tan</c>.
/// </summary>
public readonly record struct Fov(float Left, float Right, float Up, float Down) {
    /// <summary>A symmetric extent for a vertical field of view (radians) and an aspect ratio (width / height).</summary>
    public static Fov FromFovY(float fovY, float aspect) {
        float v = MathF.Tan(fovY * 0.5f), h = v * aspect;
        return new Fov(-h, h, v, -v);
    }

    /// <summary>Width and height in tangents.</summary>
    public float Width => Right - Left;

    /// <inheritdoc cref="Width" />
    public float Height => Up - Down;

    /// <summary>Whether every edge is a number and the extent isn't empty.</summary>
    public bool IsValid =>
        float.IsFinite(Left) && float.IsFinite(Right) && float.IsFinite(Up) && float.IsFinite(Down) &&
        Right > Left && Up > Down;
}

/// <summary>
///     VR: ask for it at the start, then each frame turn the game's camera by <see cref="Head" /> and tell the host the
///     views the frame was drawn with (<see cref="SetView" />). The host makes the device through the OpenXR runtime,
///     splits each frame into the world and the UI, and shows the world as a picture far away in the direction it was
///     drawn and the UI in front of the player; the runtime keeps both in place as the head moves.
/// </summary>
/// <remarks>
///     Rotations are OpenXR's: x right, y up, the view along -z. The renderer's camera (<c>g_PhyreScene +0xfa04</c>)
///     has the same axes, so a head turn applies to it as it is (the Spira VR mod); the game's own camera matrix
///     (<c>g_CameraMatrix</c>) has y down and looks along +z.
/// </remarks>
public static unsafe class Xr {
    /// <summary>The session's state.</summary>
    public enum State {
        /// <summary>Nobody asked.</summary>
        Off = 0,

        /// <summary>Asked; the device isn't made yet.</summary>
        Requested = 1,

        /// <summary>The headset shows the game.</summary>
        Running = 2,

        /// <summary>The session runs, but the headset shows something else (the runtime's menu, the headset is off).</summary>
        Idle = 3,

        /// <summary>No OpenXR runtime, no headset, or a build without VR: the game stays on the desktop.</summary>
        Unavailable = 4,

        /// <summary>The runtime ended VR (the player quit it).</summary>
        Ended = 5,
    }

    static bool Has => Host.Api is not null && Host.Api->Size >= (uint)sizeof(NativeApi);

    /// <summary>Whether this ffx-rust has the VR functions (an older one hasn't: every call does nothing).</summary>
    public static bool Available => Has;

    /// <summary>
    ///     Asks for VR with the UI <paramref name="uiDistance" /> metres in front of the player. Call it in the mod's
    ///     <c>Load</c>: false once the game made its device (too late for this run), and without
    ///     <see cref="Available" />.
    /// </summary>
    public static bool Request(float uiDistance = 2f) => Has && Host.Api->XrRequest(uiDistance) == 0;

    /// <summary>The session's state.</summary>
    public static State Status => Has ? (State)Host.Api->XrStatus() : State.Off;

    /// <summary>Whether the headset shows the game now.</summary>
    public static bool Running => Status == State.Running;

    /// <summary>
    ///     The head's rotation relative to the player's forward, predicted for when the next frame is shown (identity
    ///     without a session).
    /// </summary>
    public static Quaternion Head {
        get {
            if (!Has) return Quaternion.Identity;
            float* q = stackalloc float[4];
            Host.Api->XrHead(q);
            return new Quaternion(q[0], q[1], q[2], q[3]);
        }
    }

    /// <summary>The headset's extent, both eyes together; not <see cref="Fov.IsValid" /> before the session.</summary>
    public static Fov Eyes {
        get {
            if (!Has) return default;
            float* t = stackalloc float[4];
            Host.Api->XrEyes(t);
            return new Fov(t[0], t[1], t[2], t[3]);
        }
    }

    /// <summary>
    ///     The views of the frame being drawn: <paramref name="game" />, the extent the game places its UI and markers
    ///     in (its own field of view); <paramref name="render" />, the extent the world was drawn with (the game's,
    ///     widened); <paramref name="head" />, the head's rotation the camera was turned by. <paramref name="flat" />
    ///     shows the whole frame on the UI's quad (a pre-rendered room, a movie, head look off).
    /// </summary>
    public static void SetView(Fov game, Fov render, Quaternion head, bool flat) {
        if (!Has) return;
        float* v = stackalloc float[12];
        v[0] = game.Left; v[1] = game.Right; v[2] = game.Up; v[3] = game.Down;
        v[4] = render.Left; v[5] = render.Right; v[6] = render.Up; v[7] = render.Down;
        v[8] = head.X; v[9] = head.Y; v[10] = head.Z; v[11] = head.W;
        Host.Api->XrSetView(v, flat ? 1 : 0);
    }

    /// <summary>The player's forward becomes where the head looks now (its heading; up stays up).</summary>
    public static void Recenter() {
        if (Has) Host.Api->XrRecenter();
    }
}
