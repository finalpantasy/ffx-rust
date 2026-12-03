// SPDX-License-Identifier: MIT

using FfxRust.Modding;
using System.Globalization;
using System.IO;
using System.Text;

namespace Yuta.FfxMods.FpsUnlock;

/// <summary>
///     A test switch: <c>YUTA_FPS_UNLOCK_SMOOTH_TRACE=&lt;file&gt;</c> writes a line per drawn frame with what the renderer
///     was handed: the camera and screen matrices, and for up to <see cref="MaxCharacters"/> active characters the drawn
///     root matrix and a sum over the first instance's bone matrices. <c>tools/smooth-count.py</c> counts, per value, the
///     frames on which it repeated the frame before (stepping) and the frames on which it advanced (docs/fps-unlock.md,
///     "Smoothness at 144 fps").
/// </summary>
internal sealed unsafe partial class FrameHooks {
    private const int MaxCharacters = 8;
    private StreamWriter? _smooth = OpenSmooth();
    private long _smoothFrames;
    private int _morphCalls, _uvCalls;

    /// <summary>How many drawn frames the side file covers: 6000, or <c>YUTA_FPS_UNLOCK_SMOOTH_FRAMES</c>.</summary>
    private static readonly long SmoothSideFrames =
        long.TryParse(Environment.GetEnvironmentVariable("YUTA_FPS_UNLOCK_SMOOTH_FRAMES"), out long n) && n > 0 ? n : 6000;
    private StreamWriter? _smoothSide = OpenSide();

    private static StreamWriter? OpenSide() {
        string? path = Environment.GetEnvironmentVariable("YUTA_FPS_UNLOCK_SMOOTH_TRACE");
        if (string.IsNullOrEmpty(path)) return null;
        try {
            var w = new StreamWriter(path + ".side.tsv", append: false) { AutoFlush = true };
            w.WriteLine("seq	kind	call	target	a	b");
            return w;
        }
        catch {
            return null;
        }
    }

    /// <summary><c>MorphManager_setMorphWeight(inst, w)</c>, counted (and its first calls written, as set) for the smooth trace.</summary>
    private void h_smooth_morph(ref Call call) {
        if (OnGameThread) SmoothMorph(call.Arg(0), call.ArgF(1), call.ArgF(1));
        call.Next();
    }

    private void SmoothMorph(uint inst, float written, float raw) {
        if (!OnGameThread) return;
        _morphCalls++;
        if (_smoothSide is not null && _smoothFrames < SmoothSideFrames) _smoothSide.WriteLine(FormattableString.Invariant($"{_smoothFrames}	{_frame.Kind}	morph	{inst:x}	{written:0.00000}	{raw:0.00000}"));
    }

    /// <summary><c>graphicSetMaterialUV(object, &amp;x, &amp;y)</c>, counted (and its first calls written) for the smooth trace.</summary>
    private void h_smooth_uv_count(ref Call call) {
        if (OnGameThread) {
            _uvCalls++;
            if (_smoothSide is not null && _smoothFrames < SmoothSideFrames) {
                uint px = call.Arg(1), py = call.Arg(2);
                float x = px == 0 ? 0 : Game.Read<float>(px), y = py == 0 ? 0 : Game.Read<float>(py);
                _smoothSide.WriteLine(FormattableString.Invariant($"{_smoothFrames}	{_frame.Kind}	uv	{call.Arg(0):x}	{x:0.00000}	{y:0.00000}"));
            }
        }
    }

    /// <summary>
    ///     The morph manager's slots as the game left them (<c>phase</c> "start": after the mod put its own writes back, before the
    ///     game's update; "end": after the update, before the mod's placing): a hash of every weight and UV slot's bits and their
    ///     count, written to the side file on tick frames. The game's own state is the same in two runs when these lines are.
    /// </summary>
    private void SmoothTables(string phase) {
        if (_smoothSide is null || _smoothFrames >= SmoothSideFrames || !OnGameThread || !_inFrame || _frame.Kind != FrameKind.Tick) return;
        uint mm = Game.Read<uint>(MorphManagerGlobal);
        if (mm == 0) return;
        ulong h = 0xcbf29ce484222325;
        int slots = 0;
        for (uint table = 0; table < 4; table++) {
            uint head = mm + table * 8, stride = table == 3 ? 16u : 8u;
            uint count = Game.Read<uint>(head) & 0x7fffffff;
            if (count > 1_000_000) continue;
            for (uint i = 0; i < count; i++) {
                uint entry = Game.Read<uint>(head + 4) + stride * i;
                if (Game.Read<uint>(entry) == 0) continue;
                for (uint k = 4; k < stride && k < 12; k += 4) {
                    h = (h ^ Game.Read<uint>(entry + k)) * 0x100000001b3;
                    h ^= h >> 29;
                    slots++;
                }
            }
        }
        _smoothSide.WriteLine(FormattableString.Invariant($"{_smoothFrames}	{_frame.Kind}	tab	{phase}	{h:x16}	{slots}"));
    }

    private static StreamWriter? OpenSmooth() {
        string? path = Environment.GetEnvironmentVariable("YUTA_FPS_UNLOCK_SMOOTH_TRACE");
        if (string.IsNullOrEmpty(path)) return null;
        try {
            var w = new StreamWriter(path, append: false) { AutoFlush = true };
            w.WriteLine("seq	ms	kind	alpha	ticks	map	part	movie	cam_hash	cam_x	cam_y	cam_z	cam_yaw	cam_pitch	scr_hash	morph	uv	uv_drawn	chrcount	[id	rx	ry	rz	ryaw	bones_t	bones_r]*");
            return w;
        }
        catch {
            return null;
        }
    }

    private static ulong Fnv(ReadOnlySpan<float> v) {
        ulong h = 0xcbf29ce484222325;
        foreach (float f in v) {
            h = (h ^ (uint)BitConverter.SingleToInt32Bits(f)) * 0x100000001b3;
            h ^= h >> 29;
        }
        return h;
    }

    private void SmoothFrame() {
        try {
            SmoothLine();
        }
        catch (Exception ex) {
            _log.Warn($"the smooth trace stopped: {ex.Message}");
            try { _smooth?.Dispose(); } catch { }
            _smooth = null;
        }
    }

    /// <summary>
    ///     What the game's morph update is about to read, on every drawn frame (after the mod's placing): the sum of the weights
    ///     (<c>slots</c> line, <c>a</c>) and of the UV scrolls' x and y (<c>b</c>, as x + 3 y). A surface the manager has no entry
    ///     for shows nothing of the game's <c>graphicSetMaterialUV</c> calls.
    /// </summary>
    private void SmoothSlots() {
        if (_smoothSide is null || _smoothFrames >= SmoothSideFrames) return;
        uint mm = Game.Read<uint>(MorphManagerGlobal);
        double weights = 0, scrolls = 0;
        int entries = 0;
        if (mm != 0) {
            for (uint table = 0; table < 4; table++) {
                uint head = mm + table * 8, stride = table == 3 ? 16u : 8u;
                uint count = Game.Read<uint>(head) & 0x7fffffff;
                if (count > 1_000_000) continue;
                for (uint i = 0; i < count; i++) {
                    uint entry = Game.Read<uint>(head + 4) + stride * i;
                    if (Game.Read<uint>(entry) == 0) continue;
                    entries++;
                    if (table == 3) scrolls += Game.Read<float>(entry + 4) + 3.0 * Game.Read<float>(entry + 8);
                    else weights += Game.Read<float>(entry + 4);
                }
            }
        }
        _smoothSide.WriteLine(FormattableString.Invariant($"{_smoothFrames}	{_frame.Kind}	slots	{entries}	{weights:0.000000}	{scrolls:0.000000}"));
    }

    private void SmoothLine() {
        SmoothSlots();
        var sb = new StringBuilder();
        CultureInfo c = CultureInfo.InvariantCulture;
        System.Numerics.Matrix4x4 cam = Ffx.CameraMatrix;
        System.Numerics.Matrix4x4 scr = Ffx.ScreenMatrix;
        ReadOnlySpan<float> sf = new(&scr, 16);
        int n = Ffx.ChrCount;
        const double Deg = 180 / Math.PI;
        double camYaw = Math.Atan2(cam.M13, cam.M11) * Deg, camPitch = Math.Atan2(cam.M23, cam.M22) * Deg;
        sb.Append(c, $"{_smoothFrames++}	{_clock.Elapsed.TotalMilliseconds:0.000}	{_frame.Kind}	{_frame.Alpha:0.0000}	{_frame.Plan.Ticks}	{Ffx.Map}	{(Ffx.PartMatrix ? 1 : 0)}	{(Ffx.MovieOn ? 1 : 0)}");
        sb.Append(c, $"	{Fnv(new ReadOnlySpan<float>(&cam, 16)):x16}	{cam.M41:0.0000}	{cam.M42:0.0000}	{cam.M43:0.0000}	{camYaw:0.0000}	{camPitch:0.0000}	{Fnv(sf):x16}	{_morphCalls}	{_uvCalls}	{_uvDrawn:0.00000}	{n}");
        _morphCalls = _uvCalls = 0;
        nint chars = Ffx.ChrArray;
        int logged = 0;
        if (chars != 0 && n is > 0 and <= 4096) {
            Span<nint> inst = stackalloc nint[64];
            for (int i = 0; i < n && logged < MaxCharacters; i++) {
                nint ch = chars + i * Ffx.ChrSize;
                if (Ffx.U8(ch + Ffx.ChrActive) == 0) continue;
                System.Numerics.Matrix4x4 root = _drawnRoot.TryGetValue(ch, out System.Numerics.Matrix4x4 d) ? d : *Ffx.At<System.Numerics.Matrix4x4>(ch + Ffx.ChrMatrix);
                double yaw = Math.Atan2(root.M13, root.M11) * Deg;
                double bt = 0, br = 0;
                int count = Instances(Ffx.Ptr(ch + Ffx.ChrInstances), inst);
                if (count > 0 && Bones(inst[0], out nint bones, out int bc)) {
                    Span<System.Numerics.Matrix4x4> b = BoneSpan(bones, bc);
                    for (int k = 0; k < bc; k++) {
                        bt += b[k].M41 + 2 * b[k].M42 + 3 * b[k].M43;
                        br += b[k].M11 + 2 * b[k].M12 + 3 * b[k].M13 + 4 * b[k].M21 + 5 * b[k].M22 + 6 * b[k].M23 + 7 * b[k].M31 + 8 * b[k].M32 + 9 * b[k].M33;
                    }
                }
                sb.Append(c, $"	{Game.Read<ushort>((uint)(ch + Ffx.ChrId))}	{root.M41:0.0000}	{root.M42:0.0000}	{root.M43:0.0000}	{yaw:0.0000}	{bt:0.0000}	{br:0.0000}");
                logged++;
            }
        }
        _smooth!.WriteLine(sb.ToString());
    }
}
