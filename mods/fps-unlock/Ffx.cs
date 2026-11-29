// SPDX-License-Identifier: MIT

using FfxRust.Modding;

namespace Yuta.FfxMods.FpsUnlock;

/// <summary>
///     FFX.exe's globals the mod reads and writes, by their game addresses (ffx-rust keeps the game's memory at its
///     own base: <see cref="Game.Ptr{T}"/>). Names from ffx-rust's <c>symbols/ffx.sym</c> and docs/fps-unlock.md.
///     Pointers stored in game memory are 32-bit game addresses; the mod keeps them as <c>nint</c> keys.
/// </summary>
/// <remarks>Game thread only.</remarks>
internal static unsafe class Ffx {
    /// <summary>A <typeparamref name="T"/> at game address <paramref name="addr"/>.</summary>
    public static T* At<T>(nint addr) where T : unmanaged => Game.Ptr<T>((uint)addr);

    /// <summary>The 32-bit pointer stored at <paramref name="addr"/>.</summary>
    public static nint Ptr(nint addr) => (nint)Game.Read<uint>((uint)addr);

    public static uint U32(nint addr) => Game.Read<uint>((uint)addr);
    public static int I32(nint addr) => Game.Read<int>((uint)addr);
    public static byte U8(nint addr) => Game.Read<byte>((uint)addr);

    /// <summary><c>g_FrameVsyncs</c> (<c>0x00c30e88</c>): vsyncs per frame, 2 in the world, 1 in the main menu.</summary>
    public static int FrameVsyncs => I32(0x00c30e88);

    /// <summary><c>g_VoiceHold</c> (<c>0x012fb808</c>): game updates still to run this frame; <c>updateFFX</c> repeats <c>Sg_MainLoop</c> while it is not 0.</summary>
    public static ref int VoiceHold => ref *At<int>(0x012fb808);

    /// <summary><c>Sg_FrameSync</c>'s two carries (<c>0x012fb7f8</c>, <c>0x012fb7fc</c>, <c>f32</c> seconds).</summary>
    public static void ClearCarries() {
        *At<float>(0x012fb7f8) = 0;
        *At<float>(0x012fb7fc) = 0;
    }

    /// <summary><c>g_SyncOn</c> (<c>0x012fb8a0</c>): a voice-synced cut scene; <c>Sg_FrameSync</c> paces ticks by the sync clock.</summary>
    public static bool SyncOn => I32(0x012fb8a0) == 1;

    /// <summary><c>g_WaitFramesByTime</c> (<c>0x0112a008</c>): a movie plays and waits count its frames.</summary>
    public static bool WaitFramesByTime => I32(0x0112a008) != 0;

    /// <summary><c>g_MovieFading</c> (<c>0x01340824</c>; <c>Sg_MainLoop</c>'s scene request).</summary>
    public static bool MovieFading => I32(0x01340824) != 0;

    /// <summary>The movie byte (<c>0x012fb8fb</c>): the frame draws a movie picture instead of the world.</summary>
    public static bool MovieOn => U8(0x012fb8fb) != 0;

    /// <summary>The part-matrix byte (<c>0x012fb8f9</c>): the draw takes its camera from the effects' part matrix.</summary>
    public static bool PartMatrix => U8(0x012fb8f9) != 0;

    /// <summary>The exec frames (<c>0x00c496d4</c>, signed byte): ticks per <c>Sg_MainLoop</c>, what <c>Sg_GetCurExecFrames</c> returns (unless its debug bytes <c>0x013007b1</c>..<c>b3</c> are set).</summary>
    public static ref sbyte ExecFrames => ref *At<sbyte>(0x00c496d4);

    /// <summary><c>g_CurrentMapNo</c> (<c>0x012fbc40</c>).</summary>
    public static int Map => I32(0x012fbc40);

    /// <summary><c>g_SaveMachineBusy</c> (<c>0x00ce7310</c>): a load is under way.</summary>
    public static bool SaveBusy => I32(0x00ce7310) != 0;

    /// <summary>
    ///     The PC booster's factor this frame: <c>g_SpdCtrlScales[level]</c> (<c>0x00c38e1c</c>, level
    ///     <c>0x00ce82b4</c>) while <c>g_SpdCtrl_b8</c> (<c>0x00ce82b8</c>, it scaled at its last call) is set, else 1.
    /// </summary>
    public static double Booster {
        get {
            if (I32(0x00ce82b8) == 0) return 1;
            int level = I32(0x00ce82b4);
            if (level is <= 0 or > 2) return 1;
            float f = At<float>(0x00c38e1c)[level];
            return f is > 0 and <= 16 ? f : 1;
        }
    }

    /// <summary><c>g_SpdCtrl_Ready</c> (<c>0x00ce82bc</c>, byte): <c>SpdCtrl_Init</c> ran; the booster asks its exclusions only then.</summary>
    public static bool BoosterReady => U8(0x00ce82bc) != 0;

    /// <summary>The booster's scale is on (it muted the sound itself).</summary>
    public static bool BoosterOn => I32(0x00ce82b8) != 0;

    /// <summary><c>g_CameraMatrix</c> (<c>0x02311440</c>): world to view, 4×4 <c>f32</c> rows.</summary>
    public const uint CameraMatrixAddress = 0x02311440;
    public static ref Matrix4x4 CameraMatrix => ref *At<Matrix4x4>((nint)CameraMatrixAddress);

    /// <summary><c>g_ScreenMatrix</c> (<c>0x02311480</c>): view to screen.</summary>
    public static ref Matrix4x4 ScreenMatrix => ref *At<Matrix4x4>(0x02311480);

    /// <summary>
    ///     <c>Sg_DrawFilter</c>'s state (<c>0x01300700</c>..<c>0x0130075f</c>): its flag word and the 5 fade slots at
    ///     <c>0x01300708</c> (mode byte, colour, i16 counter at <c>+4</c>), which it steps each time it draws them.
    /// </summary>
    public const uint FadeState = 0x01300700, FadeStateSize = 0x60;

    public static void SaveFades(Span<byte> into) => new ReadOnlySpan<byte>(At<byte>((nint)FadeState), (int)FadeStateSize).CopyTo(into);

    public static void RestoreFades(ReadOnlySpan<byte> from) => from[..(int)FadeStateSize].CopyTo(new Span<byte>(At<byte>((nint)FadeState), (int)FadeStateSize));

    /// <summary>The Eternal Calm copyright's frame count (<c>0x012fb7c0</c>), stepped once per <c>Sg_MainLoop</c>.</summary>
    public static ref int CalmFrames => ref *At<int>(0x012fb7c0);

    /// <summary>The bytes <see cref="ReadDrawCounters"/> takes.</summary>
    public const int DrawCountersSize = 4;

    /// <summary>
    ///     The counters the draw steps per call (<see cref="DrawCounters"/>): the title water's frame and count (bytes
    ///     <c>0x00ccba09</c>, <c>0x00ccba0a</c>) and <c>graphicDrawDream</c>'s cycle (<c>0x00ccb46c</c>, 16 bits).
    /// </summary>
    public static void ReadDrawCounters(Span<byte> into) {
        into[0] = U8(0x00ccba09);
        into[1] = U8(0x00ccba0a);
        new ReadOnlySpan<byte>(At<byte>(0x00ccb46c), 2).CopyTo(into[2..]);
    }

    public static void WriteDrawCounters(ReadOnlySpan<byte> from) {
        *At<byte>(0x00ccba09) = from[0];
        *At<byte>(0x00ccba0a) = from[1];
        from[2..DrawCountersSize].CopyTo(new Span<byte>(At<byte>(0x00ccb46c), 2));
    }

    // ---- Effects (EffectReplay; docs/fps-unlock.md, "Effects between ticks"). ----

    /// <summary><c>g_PhyreScene</c> (<c>0x00ccb9d8</c>): the scene whose VFX lists and draw events the effects fill.</summary>
    public static nint PhyreScene => Ptr(0x00ccb9d8);

    /// <summary><c>g_VfxCurrentType</c> (<c>0x00c322aa</c>, byte): <c>graphicVFXSetCurrentVFXType</c>'s type, which the draw loop sets around the field particles.</summary>
    public static ref byte VfxCurrentType => ref *At<byte>(0x00c322aa);

    /// <summary>
    ///     <c>g_VFXRenderDataTable</c> (<c>0x00ccca6c</c>): the <c>ClassVFXRenderDataTable</c>, whose first word is the head
    ///     of an MSVC <c>std::map</c> from instance key to <c>VFXDynamicGeometry</c> (node: <c>+0</c> left, <c>+4</c> parent,
    ///     <c>+8</c> right, byte <c>+0xd</c> nil, <c>+0x18</c> the geometry), as <c>ClassVFXRenderDataTable_ClearVFXDrawData</c>
    ///     walks it.
    /// </summary>
    public static nint VfxRenderDataTable => Ptr(0x00ccca6c);

    /// <summary>
    ///     The dynamic-geometry memory (<c>g_DynGeoFillBuffer</c>, <c>0x00cdedf0</c>): a manager whose first word is the
    ///     current pool, which holds <c>+4</c> the current buffer and <c>+8</c> the buffer count (2). The buffer flips once per
    ///     drawn frame (<c>graphicDynGeoMemManagerSwapBuffer</c> from <c>FFXApplication::afterGraphicSync</c>).
    /// </summary>
    public static bool TryDynGeoBuffers(out int current, out int count) {
        current = count = -1;
        nint manager = Ptr(0x00cdedf0);
        if (manager == 0) return false;
        nint pool = Ptr(manager);
        if (pool == 0) return false;
        current = I32(pool + 4);
        count = I32(pool + 8);
        return current >= 0 && count >= 2 && current < count;
    }

    /// <summary><c>g_GraphicSkipFrame</c> (<c>0x012fb7d0</c>): the VFX calls do nothing while it is set.</summary>
    public static bool GraphicSkipFrame => I32(0x012fb7d0) != 0;

    // ---- Map objects (ObjectHistory). ----

    /// <summary>
    ///     The node of map object <paramref name="id"/> in the scene's object tree (head at scene <c>+0x1198</c>, root at
    ///     head <c>+0xc</c>, children at node <c>+0</c>/<c>+4</c>, key <c>+0xc</c>, <c>+0x10</c> its mesh list: <c>+0</c> count,
    ///     <c>+8</c> the mesh array), as <c>PhyreScene_setObjectTranslation</c>/<c>Rotation</c> find it (<c>ObjectTree_Find</c>);
    ///     its identity (the node and its mesh list) or 0 when the tree is not up (<c>+0x10d4</c>) or has no such id.
    /// </summary>
    public static ulong ObjectIdentity(int id) {
        nint scene = PhyreScene;
        if (scene == 0 || I32(scene + 0x10d4) == 0) return 0;
        nint head = scene + 0x1198;
        nint node = Ptr(head + 0xc);
        uint key = (uint)id;
        for (int depth = 0; node != head && node != 0 && depth < 64; depth++) {
            uint k = U32(node + 0xc);
            if (k == key) return (ulong)(uint)node << 32 | U32(node + 0x10);
            node = Ptr(node + (key < k ? 0 : 4));
        }
        return 0;
    }

    /// <summary>
    ///     Words 8 to 10 (the translation <c>(-x, -y, z)</c> the game writes) and words 0 and 2 (a turn about y shows there)
    ///     of the first mesh's 3x4 world matrix (<c>*(mesh +4)</c>) of map object <paramref name="id"/>, as the renderer
    ///     reads it (the test trace).
    /// </summary>
    public static bool ObjectMeshTranslation(int id, out Vector3 t, out Vector2 r) {
        t = default;
        r = default;
        ulong identity = ObjectIdentity(id);
        nint list = (nint)(uint)identity;
        if (identity == 0 || list == 0) return false;
        uint count = U32(list);
        nint meshes = Ptr(list + 8);
        if (count == 0 || count > 4096 || meshes == 0) return false;
        nint mesh = Ptr(meshes);
        nint matrix = mesh == 0 ? 0 : Ptr(mesh + 4);
        if (matrix == 0) return false;
        float* m = At<float>(matrix);
        t = new Vector3(m[8], m[9], m[10]);
        r = new Vector2(m[0], m[2]);
        return true;
    }

    // ---- Characters (CharacterInterpolator). ----

    /// <summary><c>g_ChrCount</c> (<c>0x023c44e0</c>) and the character array (<c>0x023c44e4</c>, <see cref="ChrSize"/> bytes each).</summary>
    public static int ChrCount => I32(0x023c44e0);
    public static nint ChrArray => Ptr(0x023c44e4);
    public const int ChrSize = 0x880;
    /// <summary>A character's fields: <c>u16</c> id, active byte, hide byte, its matrix (local to world), the renderer instance lists, its render cloth (<see cref="ClothHistory"/>).</summary>
    public const int ChrId = 0x0, ChrActive = 0x2, ChrHide = 0x180, ChrMatrix = 0x1d0, ChrInstances = 0x830, ChrCloth = 0x834, ChrShadowInstances = 0x838;
    /// <summary>A character's flags (<c>+0x194</c>); bit 21: its cloth is set up (<c>Ch_UpdateClothMatrix</c>, <c>Sg_ClothPlaceAnchors</c> need it).</summary>
    public const int ChrFlags = 0x194;
    public const uint ChrClothReady = 1u << 21;

    // ---- The scene's clock (SceneClock; docs/fps-unlock.md, "The scene's clock"). ----

    /// <summary>The application frames so far: <c>PApplication::frame</c> (<c>0x00627940</c>) adds 1 before it animates.</summary>
    public static int AppFrames => I32(0x012fb8c4);

    /// <summary><c>g_PauseOn</c> (<c>0x01340828</c>): the game is paused (<c>Sg_MainLoop</c> runs the pause instead of the world).</summary>
    public static bool PauseOn => I32(0x01340828) != 0;

    /// <summary>FFXApplication: the step (f32, the frame's real time), the shaders' <c>GlobalTime</c> copy the renderer reads, and <c>GlobalTime</c> itself.</summary>
    public const int AppStep = 0x24, AppSceneTime = 0x120, AppGlobalTime = 0x3b0;

    /// <summary>The radial blur (<c>BlurEffect</c>): its running byte and its time (f32, +0.098 per <c>BlurEffect_update</c>).</summary>
    public const int BlurRunning = 0xc, BlurTime = 0x84;
}
