// SPDX-License-Identifier: MIT

namespace Yuta.FfxMods.FpsUnlock;

/// <summary>
///     The decisions of the UV slide, apart from the game: what an object's last three tick values say about its motion.
///     (<c>FrameHooks.Uv.cs</c> reads the game and writes the values.)
/// </summary>
internal static class UvSlide {
    /// <summary>The last three values the game set for an object (index 2 the latest), and the tick (frame) of the latest.</summary>
    internal struct Track {
        public float X0, Y0, X1, Y1, X2, Y2;
        public int Stamp;
    }

    /// <summary>
    ///     The game set <paramref name="x"/>, <paramref name="y"/> in the frame numbered <paramref name="tick"/>. A second call in
    ///     the same single-tick frame replaces the value (the history stays); in a frame that ran several ticks
    ///     (<paramref name="multi"/>) every call is a step of its own. A gap of more than one frame since the last call
    ///     leaves no history (the three values are this one). Ticks count from 1: stamp 0 is an object not seen yet.
    /// </summary>
    public static void Note(ref Track t, float x, float y, int tick, bool multi) {
        bool same = t.Stamp == tick;
        if (same && !multi) {
            t.X2 = x;
            t.Y2 = y;
        }
        else {
            bool consecutive = t.Stamp != 0 && (same || t.Stamp == tick - 1);
            t.X0 = consecutive ? t.X1 : x;
            t.Y0 = consecutive ? t.Y1 : y;
            t.X1 = consecutive ? t.X2 : x;
            t.Y1 = consecutive ? t.Y2 : y;
            t.X2 = x;
            t.Y2 = y;
            t.Stamp = tick;
        }
    }

    /// <summary>
    ///     A steady scroll on one axis: the last two steps equal (within a hundredth of the step, or 1e-5) and under 8 (a larger
    ///     step is a wrap or a jump). A rest (both steps 0) counts as steady; <see cref="Moves"/> tells it from a scroll.
    /// </summary>
    public static bool Scrolling(float v0, float v1, float v2) {
        float d0 = v1 - v0, d1 = v2 - v1;
        if (d1 == 0 && d0 == 0) return true;
        return Math.Abs(d1 - d0) <= 1e-5f + 0.01f * Math.Abs(d1) && Math.Abs(d1) < 8;
    }

    /// <summary>The value changed in the last step: a surface at rest has nothing to slide, and the game's setter is not called for it.</summary>
    public static bool Moves(in Track t) => t.X2 != t.X1 || t.Y2 != t.Y1;

    /// <summary>The object slides between ticks: it moved, and both axes scrolled steadily.</summary>
    public static bool Slides(in Track t) => Moves(t) && Scrolling(t.X0, t.X1, t.X2) && Scrolling(t.Y0, t.Y1, t.Y2);

    /// <summary>
    ///     A morph weight glides between ticks: its last step moved and is not a jump. Key frame tracks hand the weight on
    ///     from a lerp, a Hermite curve (a sway: steps that grow, shrink and turn) or a key's end point (a hold, then a
    ///     jump); only the jump is drawn as the game draws it. A step is a jump when it is over four times the step
    ///     before plus <see cref="GlideSlack"/> (a weight is 0..1: a hold that moves 0.05 or less glides), or not finite.
    /// </summary>
    public static bool Glides(float v0, float v1, float v2) {
        float d0 = v1 - v0, d1 = v2 - v1;
        if (d1 == 0 || !float.IsFinite(d0) || !float.IsFinite(d1)) return false;
        return Math.Abs(d1) <= 4 * Math.Abs(d0) + GlideSlack;
    }

    /// <summary>The largest step out of a hold that still glides (weight units).</summary>
    public const float GlideSlack = 0.05f;

    /// <summary>The object's morph weights (the x of its pair) glide: see <see cref="Glides"/>.</summary>
    public static bool WeightGlides(in Track t) => Glides(t.X0, t.X1, t.X2);

    /// <summary>The value between the last two at the frame's <paramref name="alpha"/>.</summary>
    public static (float X, float Y) At(in Track t, float alpha) => (t.X1 + (t.X2 - t.X1) * alpha, t.Y1 + (t.Y2 - t.Y1) * alpha);
}
