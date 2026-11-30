// SPDX-License-Identifier: MIT

using FfxRust.Modding;

namespace Yuta.FfxMods.SpiraVr;

/// <summary>The views' arithmetic: how wide the world is drawn, and the camera turned by the head.</summary>
public static class ViewMath {
    /// <summary>The widest a drawn view gets (a tangent: about 143 degrees across).</summary>
    public const float MaxTangent = 3f;

    /// <summary>
    ///     The extent the world is drawn with: the headset's (both eyes) plus <paramref name="margin" /> (0.15 is 15 %
    ///     more), centred, never narrower than the game's own, at most <see cref="MaxTangent" />. Without a headset
    ///     extent yet, the game's.
    /// </summary>
    public static Fov Widen(Fov game, Fov eyes, float margin) {
        if (!eyes.IsValid || !game.IsValid) return game;
        float scale = 1 + Math.Clamp(margin, 0, 2);
        float h = MathF.Max(eyes.Right, -eyes.Left) * scale;
        float v = MathF.Max(eyes.Up, -eyes.Down) * scale;
        h = Math.Clamp(MathF.Max(h, MathF.Max(game.Right, -game.Left)), 0.1f, MaxTangent);
        v = Math.Clamp(MathF.Max(v, MathF.Max(game.Up, -game.Down)), 0.1f, MaxTangent);
        return new Fov(-h, h, v, -v);
    }

    /// <summary>The vertical field of view (radians) of a centred extent.</summary>
    public static float FovY(Fov f) => 2 * MathF.Atan(f.Up);

    /// <summary>The aspect ratio (width / height) of an extent.</summary>
    public static float Aspect(Fov f) => f.Width / f.Height;

    /// <summary>
    ///     Turns the renderer's camera by <paramref name="head" /> (OpenXR's axes, which the scene camera shares: x
    ///     right, y up, z back). <paramref name="m" /> is the scene's camera world matrix (<c>g_PhyreScene +0xfa04</c>,
    ///     12 floats as <c>PMatrix4_toWorldMatrix3x4</c> packs a 4×4 whose rows are the camera's x, y and z axes and its
    ///     eye in the world: y in floats 0-2, z in 4-6, the eye in 8-10, x in 3, 7 and 11). The eye stays.
    /// </summary>
    public static void TurnCamera(Span<float> m, Quaternion head) {
        if (m.Length < 12) throw new ArgumentException("12 floats", nameof(m));
        Vector3 x = new(m[3], m[7], m[11]), y = new(m[0], m[1], m[2]), z = new(m[4], m[5], m[6]);
        // a row-vector matrix (System.Numerics): its rows are the turned axes in the camera's own
        Matrix4x4 r = Matrix4x4.CreateFromQuaternion(Quaternion.Normalize(head));
        Vector3 nx = x * r.M11 + y * r.M12 + z * r.M13;
        Vector3 ny = x * r.M21 + y * r.M22 + z * r.M23;
        Vector3 nz = x * r.M31 + y * r.M32 + z * r.M33;
        m[3] = nx.X; m[7] = nx.Y; m[11] = nx.Z;
        m[0] = ny.X; m[1] = ny.Y; m[2] = ny.Z;
        m[4] = nz.X; m[5] = nz.Y; m[6] = nz.Z;
    }

    /// <summary>The camera's view direction (its -z axis) in the world, from the packed matrix.</summary>
    public static Vector3 Forward(ReadOnlySpan<float> m) => -new Vector3(m[4], m[5], m[6]);
}
