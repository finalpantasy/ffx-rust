// SPDX-License-Identifier: MIT

using FfxRust.Modding;

namespace Yuta.FfxMods.FpsUnlock;

/// <summary>
///     The field's scrolling surfaces (water, lava, waterfalls, sky). A key frame track sets a material's UV offset with
///     <c>graphicSetMaterialUV(object, &amp;x, &amp;y)</c> (<c>0x006436e0</c>) once per tick, so between ticks the surface
///     stood still. The game's own calls are noted per object (the last three values); a frame drawn between ticks sets
///     the value between the last two, for an object whose last two steps were equal (a scroll). A step that
///     differs (a flip-book frame, a track that ended or turned) is not slid: the tick's own value stays.
/// </summary>
internal sealed unsafe partial class FrameHooks {
    private struct UvTrack {
        public float X0, Y0, X1, Y1, X2, Y2;
        public int Stamp;
        public bool Modified;
    }

    private readonly Dictionary<uint, UvTrack> _uvTracks = [];
    private readonly List<uint> _uvKeys = [];
    private uint _uvArgs;
    private int _uvTick;
    private float _uvDrawn;
    private bool _placingUv;
    private int _uvMap = -1;
    private readonly bool _uvOff = Environment.GetEnvironmentVariable("YUTA_FPS_UNLOCK_NO_UV") == "1";

    /// <summary><c>graphicSetMaterialUV</c>: counted for the smooth trace, and the game's own calls noted as the object's value.</summary>
    private void h_material_uv(ref Call call) {
        if (!_placingUv && !Failed && OnGameThread) {
            try {
                if (_smooth is not null) h_smooth_uv_count(ref call);
                uint obj = call.Arg(0), px = call.Arg(1), py = call.Arg(2);
                if (_inFrame && _frame.Kind == FrameKind.Tick && px != 0 && py != 0) {
                    float x = Game.Read<float>(px), y = Game.Read<float>(py);
                    _uvTracks.TryGetValue(obj, out UvTrack t);
                    if (t.Stamp == _uvTick) {
                        // A second call this tick: it replaces the value, the history stays.
                        t.X2 = x;
                        t.Y2 = y;
                    }
                    else {
                        bool consecutive = t.Stamp == _uvTick - 1;
                        t.X0 = consecutive ? t.X1 : x;
                        t.Y0 = consecutive ? t.Y1 : y;
                        t.X1 = consecutive ? t.X2 : x;
                        t.Y1 = consecutive ? t.Y2 : y;
                        t.X2 = x;
                        t.Y2 = y;
                        t.Stamp = _uvTick;
                    }
                    t.Modified = false;
                    _uvTracks[obj] = t;
                }
            }
            catch (Exception ex) {
                Fail("graphicSetMaterialUV", ex);
            }
        }
        call.Next();
    }

    /// <summary>Before the game's update: the objects set between ticks last frame get the tick's own value back.</summary>
    private void RestoreUv() {
        int map = Ffx.Map;
        if (map != _uvMap) {
            // A new map: the objects and instances of the last one are gone.
            _uvMap = map;
            _uvTracks.Clear();
            _uvKeys.Clear();
            return;
        }
        if (_uvArgs == 0) return;
        foreach (uint obj in _uvKeys) {
            if (!_uvTracks.TryGetValue(obj, out UvTrack t) || !t.Modified) continue;
            WriteUv(obj, t.X2, t.Y2);
            t.Modified = false;
            _uvTracks[obj] = t;
        }
        _uvKeys.Clear();
    }

    /// <summary>After the game's update of a frame drawn between ticks: each scrolling object gets its value at the frame's alpha.</summary>
    private void PlaceUv(FrameSettings s) {
        _uvDrawn = 0;
        if (_uvOff) {
            // The test switch: the tick's own values stay, and the trace still sums them.
            foreach (UvTrack t in _uvTracks.Values) if (t.Stamp == _uvTick) _uvDrawn += t.X2 + 3 * t.Y2;
            return;
        }
        if (!s.InterpolateObjects || !_inFrame || _frame.Kind is not (FrameKind.Tick or FrameKind.Redraw) || Ffx.MovieOn || Ffx.WaitFramesByTime) return;
        if (_uvArgs == 0) _uvArgs = Game.Alloc(16, 16);
        float a = (float)Math.Clamp(_frame.Alpha, 0, 1);
        foreach (uint obj in _uvTracks.Keys.ToArray()) {
            UvTrack t = _uvTracks[obj];
            if (t.Stamp != _uvTick) continue;
            if (a < 1 && Scrolling(t.X0, t.X1, t.X2) && Scrolling(t.Y0, t.Y1, t.Y2)) {
                float x = t.X1 + (t.X2 - t.X1) * a, y = t.Y1 + (t.Y2 - t.Y1) * a;
                WriteUv(obj, x, y);
                t.Modified = true;
                _uvTracks[obj] = t;
                _uvKeys.Add(obj);
                _uvDrawn += x + 3 * y;
                Stats.Add(Counter.ObjectsInterpolated);
            }
            else _uvDrawn += t.X2 + 3 * t.Y2;
        }
    }

    /// <summary>A scroll: the last two steps equal (within a hundredth of the step, or 1e-5), and not a rest.</summary>
    private static bool Scrolling(float v0, float v1, float v2) {
        float d0 = v1 - v0, d1 = v2 - v1;
        if (d1 == 0 && d0 == 0) return true;
        return Math.Abs(d1 - d0) <= 1e-5f + 0.01f * Math.Abs(d1) && Math.Abs(d1) < 8;
    }

    private void WriteUv(uint obj, float x, float y) {
        if (_uvArgs == 0) _uvArgs = Game.Alloc(16, 16);
        float* a = Game.Ptr<float>(_uvArgs);
        a[0] = x;
        a[1] = y;
        _placingUv = true;
        try {
            Game.Call(MaterialUv, Conv.Cdecl, obj, _uvArgs, _uvArgs + 4);
        }
        finally {
            _placingUv = false;
        }
    }
}
