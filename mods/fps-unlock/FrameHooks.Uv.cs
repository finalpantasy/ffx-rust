// SPDX-License-Identifier: MIT

using FfxRust.Modding;

namespace Yuta.FfxMods.FpsUnlock;

/// <summary>
///     The field's scrolling surfaces (water, lava, waterfalls, sky). A key frame track sets a material's UV offset with
///     <c>graphicSetMaterialUV(object, &amp;x, &amp;y)</c> (<c>0x006436e0</c>) once per tick, so between ticks the surface
///     stood still. The game's own calls are noted per object (the last three values); a frame drawn between ticks puts the
///     value between the last two into the morph manager's slots for an object whose last two steps were equal (a scroll)
///     (<see cref="UvSlide"/>). A step that differs (a flip-book frame, a track that ended or turned) is not slid: the
///     tick's own value stays. The same pair is the morph weight of the swaying meshes (trees, grass, banners): a weight
///     whose last step is not a jump (<see cref="UvSlide.Glides"/>) is slid in the three weight tables whatever its curve
///     (<c>frames.interpolate.morphs</c>; <c>YUTA_FPS_UNLOCK_NO_MORPH=1</c> turns it off for a comparison).
/// </summary>
/// <remarks>
///     The mod does not call the game's setter: <c>MorphManager_setWeights_006abfc0</c> writes the pair into the four tables
///     of <c>g_MorphManager</c> (<c>0x00ccca90</c>) for every entry whose object's <c>+0x58</c> is the id, the position,
///     vertex colour and UV morph weights too, and some of those slots hold values another setter wrote. The mod writes the same slots itself, keeps the bits
///     each held before, and the next update starts by putting exactly those bits back (a slot that no longer holds the
///     mod's value is left alone). The game's own state is then what it was without the mod at every update.
/// </remarks>
internal sealed unsafe partial class FrameHooks {
    private const uint MorphManagerGlobal = 0x00ccca90;

    private readonly Dictionary<uint, UvSlide.Track> _uvTracks = [];
    private readonly Dictionary<uint, (uint Obj, uint Old, uint New)> _uvSaved = [];
    private int _uvTick;
    private bool _uvMulti;
    private float _uvDrawn;
    private int _uvMap = -1;
    private readonly bool _uvOff = Environment.GetEnvironmentVariable("YUTA_FPS_UNLOCK_NO_UV") == "1";
    private readonly bool _morphOff = Environment.GetEnvironmentVariable("YUTA_FPS_UNLOCK_NO_MORPH") == "1";

    /// <summary><c>graphicSetMaterialUV</c>: counted for the smooth trace, and the game's own calls noted as the object's value.</summary>
    private void h_material_uv(ref Call call) {
        if (!Failed && OnGameThread) {
            try {
                if (_smooth is not null) h_smooth_uv_count(ref call);
                uint obj = call.Arg(0), px = call.Arg(1), py = call.Arg(2);
                if (_inFrame && _frame.Kind == FrameKind.Tick && px != 0 && py != 0) {
                    float x = Game.Read<float>(px), y = Game.Read<float>(py);
                    _uvTracks.TryGetValue(obj, out UvSlide.Track t);
                    UvSlide.Note(ref t, x, y, _uvTick, _uvMulti);
                    _uvTracks[obj] = t;
                }
            }
            catch (Exception ex) {
                Fail("graphicSetMaterialUV", ex);
            }
        }
        call.Next();
    }

    /// <summary>Before the game's update: the slots the mod wrote between ticks last frame get the bits they held.</summary>
    private void RestoreUv() {
        int map = Ffx.Map;
        if (map != _uvMap) {
            // A new map: the objects and instances of the last one are gone.
            _uvMap = map;
            _uvTracks.Clear();
            _uvSaved.Clear();
            return;
        }
        PutUvBack();
    }

    /// <summary>The slots written between ticks get their own bits back (once; the failed state and the next update both call it).</summary>
    private void PutUvBack() {
        if (_uvSaved.Count == 0) return;
        try {
            UvSlots(0, 0, 0, restore: true, scrolls: true);
        }
        finally {
            _uvSaved.Clear();
        }
    }

    /// <summary>The failed state: the slots are put back, and nothing is tracked any more.</summary>
    private void ReleaseUv() {
        try {
            PutUvBack();
        }
        finally {
            _uvTracks.Clear();
            _uvSaved.Clear();
        }
    }

    /// <summary>After the game's update of a frame drawn between ticks: each scrolling object gets its value at the frame's alpha.</summary>
    private void PlaceUv(FrameSettings s) {
        _uvDrawn = 0;
        if (_uvOff) {
            // The test switch: the tick's own values stay, and the trace still sums them.
            foreach (UvSlide.Track t in _uvTracks.Values) if (t.Stamp == _uvTick) _uvDrawn += t.X2 + 3 * t.Y2;
            return;
        }
        bool place = (s.InterpolateObjects || s.InterpolateMorphs) && _inFrame && _frame.Kind is FrameKind.Tick or FrameKind.Redraw && !Ffx.MovieOn && !Ffx.WaitFramesByTime;
        // A frame that ran several ticks draws the last tick's value: its alpha spans more than the last step.
        float a = (float)Math.Clamp(_frame.Alpha, 0, 1);
        place &= a < 1 && !_uvMulti;
        bool morphs = s.InterpolateMorphs && !_morphOff;
        foreach ((uint obj, UvSlide.Track t) in _uvTracks) {
            if (t.Stamp != _uvTick) continue;
            // A steady scroll slides everything the pair reaches; a weight that glides (a sway, a lerp) slides the three
            // weight tables only, so a UV scroll that steps (a flip-book) keeps the tick's value.
            bool scroll = place && s.InterpolateObjects && UvSlide.Slides(t);
            bool glide = place && morphs && UvSlide.WeightGlides(t);
            if (scroll || glide) {
                (float x, float y) = UvSlide.At(t, a);
                // An object the manager has no slot for (Zanarkand's: none at all) draws nothing of the game's calls.
                if (UvSlots(obj, x, y, restore: false, scroll) > 0) {
                    _uvDrawn += x + 3 * y;
                    Stats.Add(Counter.ObjectsInterpolated);
                }
                else _uvDrawn += t.X2 + 3 * t.Y2;
            }
            else _uvDrawn += t.X2 + 3 * t.Y2;
        }
    }

    /// <summary>
    ///     Walks the four tables of <c>g_MorphManager</c> (three of 8-byte {object, weight} entries at <c>+0</c>, <c>+8</c>,
    ///     <c>+0x10</c>, one of 16-byte {object, x, y, ...} at <c>+0x18</c>; count in the low 31 bits, data pointer 4 bytes on).
    ///     Writing: the slots of the entries whose object's <c>+0x58</c> is <paramref name="id"/> take <paramref name="x"/> (the
    ///     16-byte entries <paramref name="y"/> too, when <paramref name="scrolls"/>; else only the three weight tables), as
    ///     <c>0x006abfc0</c> does, and their bits are kept; returns how many slots were written (0 when the manager has no entry for the object). Restoring: the kept
    ///     bits go back where the slot still holds what the mod wrote.
    /// </summary>
    private int UvSlots(uint id, float x, float y, bool restore, bool scrolls) {
        uint mm = Game.Read<uint>(MorphManagerGlobal);
        int slots = 0;
        if (mm == 0) return slots;
        for (uint table = 0; table < (scrolls ? 4u : 3u); table++) {
            uint head = mm + table * 8, stride = table == 3 ? 16u : 8u;
            uint count = Game.Read<uint>(head) & 0x7fffffff;
            if (count > 1_000_000) continue;
            for (uint i = 0; i < count; i++) {
                uint entry = Game.Read<uint>(head + 4) + stride * i;
                uint obj = Game.Read<uint>(entry);
                if (obj == 0) continue;
                if (!restore && Game.Read<uint>(obj + 0x58) != id) continue;
                UvSlot(entry + 4, obj, x, restore);
                slots++;
                if (table == 3) {
                    UvSlot(entry + 8, obj, y, restore);
                    slots++;
                }
            }
        }
        return slots;
    }

    private void UvSlot(uint addr, uint obj, float v, bool restore) {
        if (restore) {
            if (_uvSaved.TryGetValue(addr, out var saved) && saved.Obj == obj && Game.Read<uint>(addr) == saved.New) Game.Write(addr, saved.Old);
            return;
        }
        uint old = Game.Read<uint>(addr), bits = BitConverter.SingleToUInt32Bits(v);
        _uvSaved[addr] = _uvSaved.TryGetValue(addr, out var kept) && kept.Obj == obj ? (obj, kept.Old, bits) : (obj, old, bits);
        Game.Write(addr, bits);
    }
}
