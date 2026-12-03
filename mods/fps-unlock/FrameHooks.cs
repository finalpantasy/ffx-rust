// SPDX-License-Identifier: MIT

using System.Diagnostics;

using FfxRust.Modding;

namespace Yuta.FfxMods.FpsUnlock;

/// <summary>
///     The hooks on FFX.exe's functions (ffx-rust's ports of them) that carry out the <see cref="FrameDirector"/>'s
///     decisions. Every hook runs on the game thread except <see cref="h_present_flip"/> (the render thread).
/// </summary>
/// <remarks>
///     <para>The frame, from the outside in (docs/fps-unlock.md, "The loop"):</para>
///     <list type="bullet">
///         <item><c>Game_Main</c>'s limiter: ffx-rust's frame interval (<see cref="Frame.SetInterval"/>).</item>
///         <item><c>updateFFX</c> (<c>0x00822840</c>, once per drawn frame): decides the frame; a Repeat frame skips it.</item>
///         <item><c>Sg_MainLoop</c> (<c>0x00820ae0</c>, once per game update): puts the true camera back.</item>
///         <item><c>Sg_FrameSync</c> (<c>0x00821e80</c>): sets the updates (<c>g_VoiceHold</c>) and each update's ticks (exec frames); not run at all on a Redraw frame.</item>
///         <item>The holds (Redraw frames): <c>TkUpdateScanControler</c>, <c>Sg_ControlMain</c>, <c>MsCameraProcess</c>, <c>Sg_CameraSetPlayer</c>, <c>Ch_CalcMiddle</c>, <c>yiAnimMain</c>, <c>graphicVideoUpdate</c>, <c>Sg_DrawFilter</c>, the cloth (<c>Ch_DrawClothClear</c>, <c>JobSchedule_Ch_Cloth_PerCharacter</c>).</item>
///         <item>The effects (<see cref="EffectRecorder"/>): <c>MsEffectProcess</c>, <c>op_loop_ffx_after</c> and, for their calls from <c>Sg_MainLoop</c>, <c>op_gs1_transfer</c>, <c>yiCallFieldParticle</c>, <c>pppPartLoop</c>, <c>op_ot_draw</c>. On a tick their draws (<c>VfxGeometry_Register</c>, <c>graphicVFXSyncPath</c>, <c>PhyreScene_addVFXDrawEvent</c>) are recorded; on a Redraw frame the calls are held and the draws replayed.</item>
///         <item><c>graphicCameraSetWorldMatrix</c> (<c>0x00639860</c>, from <c>Cam_Apply</c> in the draw's <c>MsScreenProcess</c>): records the tick's camera and swaps in the interpolated one.</item>
///         <item>The characters (<see cref="CharacterHistory"/>): recorded after <c>Ch_CalcMiddle</c>; <c>Ch_DrawMain</c> draws them between ticks (bones written into the renderer instances, the world matrices corrected in <c>graphicCharacterInstanceSetWorldMatrix(ByMdlID)</c>).</item>
///         <item>The cloth (<see cref="ClothHistory"/>): recorded at the end of a game update with a tick; <c>graphicCharacterInstanceSetClothVertexBuffers</c> (<c>0x0063b740</c>, before the upload) gets the blended vertices and the matrix of the character as drawn.</item>
///         <item>The present's vsync: ffx-rust's (<see cref="Frame.SetVsync"/>); <c>Renderer_PresentFlip</c> (render thread) counts the presents.</item>
///     </list>
///     <para>
///         The mod's own calls into the game (the effects' replay, the camera on a Repeat frame, the map objects, a cut's
///         world matrices) go through <see cref="Game.Call"/>, so they pass this mod's own hooks too; each hook lets them
///         through (<c>_replaying</c>, <c>_settingCamera</c>, <c>_placingObjects</c>, outside <c>Ch_DrawMain</c>). Any
///         exception in a hook switches the mod to pass-through for the rest of the session, logged once.
///     </para>
/// </remarks>
internal sealed unsafe partial class FrameHooks {
    // Hooked.
    private const uint UpdateFfx = 0x00822840, UpdateScan = 0x00889a80, MainLoop = 0x00820ae0, FrameSync = 0x00821e80;
    private const uint ControlMain = 0x0082d070, EffectProcess = 0x00787e00, CameraProcess = 0x007be110, CameraSetPlayer = 0x0083f2e0;
    private const uint CalcMiddle = 0x00833390, YiAnimMain = 0x00908320, VideoUpdate = 0x00645df0, OpLoopAfter = 0x007ff680;
    private const uint DrawFilter = 0x0082c0c0, MainCalcRate = 0x008206c0, EventJump = 0x0088d3d0, SetWorldMatrix = 0x00639860;
    private const uint PresentFlip = 0x00593760, VfxRegister = 0x006a52f0, VfxSyncPath = 0x00645840, VfxDrawEvent = 0x00656940;
    private const uint ClothSchedule = 0x00a44b40, ClothClear = 0x00830b90, DrawMain = 0x0082ed50;
    private const uint ChrSetWorld = 0x0063c3e0, ChrSetWorldByModel = 0x0063c430, ClothUpload = 0x0063b740;
    private const uint CameraResetMove = 0x007bed60, CameraCheckChange = 0x007c0790;
    // Hooked for their calls from Sg_MainLoop's effect loop only: their other callers keep the game's function.
    private const uint Gs1Transfer = 0x007eb580, FieldParticle = 0x009083e0, PartLoop = 0x00762240, OtDraw = 0x007ec470;
    // The scene's clock (SceneClock): what FFXApplication_animate and PhyreScene_animate hand the app's real-time step.
    private const uint UpdateGlobalTime = 0x0042fa00, TextureAnimate = 0x00672000, LightFlash = 0x006ab630, RadialBlur = 0x006c3d40, ChrFogFade = 0x006e3f40;
    // The map's moving objects (ObjectHistory).
    private const uint ObjectTranslation = 0x006426c0, ObjectRotation = 0x006426a0;
    // Counted for the smooth trace only (FrameHooks.SmoothTrace.cs): what the field code sets per tick without the mod's interpolation.
    private const uint MorphWeight = 0x006ac900, MaterialUv = 0x006436e0;
    // Called.
    private const uint CanSpeedUp = 0x0081fd30, SetMuteSound = 0x00821c60, IsMapExcluded = 0x006f6fa0, IsMagicExcluded = 0x006f6ff0;
    private const uint BattleStatus = 0x007816f0, SphereGrid = 0x00641060, SegmentBuffer = 0x0063fdb0;

    private readonly ModContext _log;
    private readonly Func<FrameSettings> _settings;
    private readonly FrameDirector _director = new();
    private readonly PcMenuInputEdges _pcMenuInputEdges = new();
    private readonly ScaleGuard _guard;
    private readonly CameraHistory _camera = new();
    private readonly EffectRecorder _effects = new();
    private readonly CharacterHistory _chars = new();
    private readonly DrawCounters _drawCounters = new(Ffx.DrawCountersSize);
    private readonly ClothHistory _cloth = new();
    private readonly ObjectHistory _objects = new();
    public readonly FrameStats Stats = new();

    // The current frame (game thread). Vanilla outside updateFFX, so calls from elsewhere pass through.
    private FrameDecision _frame = new(FrameKind.Vanilla, TickPlan.None, 1, 1, false);
    private bool _inFrame;
    private int _loop;
    private bool _syncFrame;
    private bool _loopTicked;
    private bool _pushedThisLoop;
    private bool _worldSeen, _worldActive = true;
    private bool _muted;
    private bool _wasEnabled;
    private sbyte _execSaved = 1;

    // The camera swapped in (game thread).
    private bool _applied, _settingCamera;
    private Matrix4x4 _trueCam, _trueScr;

    // The presentation (ffx-rust's controls), as last set.
    private double? _intervalSet = double.NaN;
    private int _vsyncSet = -2;

    private readonly byte[] _fades = new byte[Ffx.FadeStateSize];
    private readonly Stopwatch _clock = Stopwatch.StartNew();
    private double _nextMonitorCheck;
    private readonly bool _logStats = Environment.GetEnvironmentVariable("YUTA_FPS_UNLOCK_STATS") is { Length: > 0 } v && v != "0";
    /// <summary>Whether the hooks sample <see cref="Stats"/> themselves (every 5 s, for the log): the counter then shows those rates.</summary>
    public bool LogsStats => _logStats;
    private double _nextStats;

    private int _failed;

    // Game memory for what the mod hands the game by address (Game.Alloc, on the first frame): a world matrix, a draw
    // event, the map objects' angles and position.
    private uint _world, _event, _objectArgs;

    // Live values (written on the game thread).
    public volatile int MonitorHz;
    public volatile string? ExcludedReason;
    public volatile float LastAlpha;
    public volatile float LastScale = 1;
    public volatile int LastTicks;
    /// <summary>The tick rate of the last frame (30 in the world, 60 in the main menu).</summary>
    public volatile float LastRate = 30;
    /// <summary>The most ticks the frame's time budget allows now (<see cref="TickBudget"/>).</summary>
    public volatile int BudgetTicks;
    /// <summary>The measured cost of one tick, milliseconds.</summary>
    public volatile float TickMs;
    private double _droppedCarry;
    public volatile string Status = "starting";
    public bool Failed => Volatile.Read(ref _failed) != 0;
    /// <summary>The start-up ramp (<see cref="ScaleGuard"/>).</summary>
    public ScaleGuard Guard => _guard;

    // Effects (EffectRecorder): replaying, the geometries the render data table holds now, those copied this update.
    private bool _replaying;
    private int _gameThread = -1;
    private int _updateSerial, _liveSerial = -1;
    private readonly HashSet<nint> _live = [], _copied = [];

    // Characters (CharacterHistory): the world-space correction per instance list during Ch_DrawMain, the bone arrays written.
    private bool _inDrawMain;
    private int _charMap = -1;
    private readonly Dictionary<nint, Matrix4x4> _rootDelta = [];
    // The bones the mod wrote into each instance between ticks (what the array held when it was last left).
    private readonly Dictionary<nint, Matrix4x4[]> _bonesWritten = [];
    private readonly HashSet<nint> _bonesSeen = [];
    private Matrix4x4[] _boneScratch = new Matrix4x4[256];
    // The cloth (ClothHistory): each character's matrix as drawn (Ch_DrawMain), what the mod wrote into each cloth mesh,
    // whether this update recorded the characters (then the cloth is recorded at its end), whether the upload is armed.
    private readonly Dictionary<nint, Matrix4x4> _drawnRoot = [];
    private readonly Dictionary<nint, (Matrix4x4 World, Vector4[] Vertices)> _clothWritten = [];
    private readonly HashSet<nint> _clothSeen = [];
    private Vector4[] _clothScratch = new Vector4[1024];
    private bool _clothRecord, _clothArmed, _clothBlend, _clothBones;
    // A camera cut: the game set its camera at once in this update (MsCameraResetMove); the world matrices Ch_DrawMain
    // handed the renderer corrected this update (to send the true ones again when the camera turns out to have cut).
    private bool _cameraSnapped, _inEventJump;
    private readonly WorldMatrixLog _worldCalls = new();
    private readonly List<WorldMatrixLog.Entry> _worldReplay = [];

    // The scene's clock (game thread): the game time of the app frame BeginFrame decided (its AppFrames), whether the
    // scene's animations get it, and GlobalTime kept in double precision.
    private bool _sceneOn;
    private int _sceneFrame;
    private double _sceneStep;
    private readonly GlobalTimeClock _globalTime = new();

    // The map's moving objects (ObjectHistory): the objects the mod placed between ticks this frame (put back before the
    // next update), the map they belong to.
    private readonly HashSet<int> _objectsPlaced = [];
    private readonly List<int> _objectsMoving = [];
    // What PlaceObjects saw before it placed an object: the meshes' world matrices (words), to put back as they were.
    private readonly Dictionary<int, ObjectSnap> _objectSnaps = [];
    private readonly HashSet<nint> _snapSeen = [];
    private bool _snapShared;
    private nint[] _snapWorlds = new nint[64];
    private uint[] _snapWords = new uint[64 * 12];
    private int _snapMeshes;
    private int _objectMap = -1;
    private bool _placingObjects;
    // A test switch: YUTA_FPS_UNLOCK_TRACE=<file> writes a line per drawn frame (docs/fps-unlock.md, "Testing").
    private StreamWriter? _trace = OpenTrace();
    // A test switch: YUTA_FPS_UNLOCK_RESTORE=setters forces the game's setters in the restore (the old path), =check does the copy and
    // the setters from the same placed matrices and compares them; YUTA_FPS_UNLOCK_RESTORE_TRACE=<file> writes every restored object's world words.
    private readonly RestoreProof? _proof = RestoreProof.FromEnvironment();

    public FrameHooks(ModContext log, Func<FrameSettings> settings) {
        _log = log;
        _settings = settings;
        _guard = new ScaleGuard(settings().TimeScale);
    }

    /// <summary>Adds every hook (in <c>Mod.Load</c>). False and a log line for each that has no function to hook.</summary>
    public bool Install(ModContext ctx) {
        bool ok = true;
        void Hook(bool done, string name) {
            if (done) return;
            ok = false;
            _log.Error($"cannot hook {name}");
        }
        Hook(ctx.Hook(UpdateFfx, h_update_ffx), "updateFFX");
        Hook(ctx.Hook(UpdateScan, h_update_scan), "TkUpdateScanControler");
        Hook(ctx.Hook(Gs1Transfer, MainLoop, h_gs1_transfer), "op_gs1_transfer");
        Hook(ctx.Hook(FieldParticle, MainLoop, h_field_particle), "yiCallFieldParticle");
        Hook(ctx.Hook(PartLoop, MainLoop, h_part_loop), "pppPartLoop");
        Hook(ctx.Hook(OtDraw, MainLoop, h_ot_draw), "op_ot_draw");
        Hook(ctx.Hook(MainLoop, h_main_loop), "Sg_MainLoop");
        Hook(ctx.Hook(FrameSync, h_frame_sync), "Sg_FrameSync");
        Hook(ctx.Hook(0x006ef320, h_pc_menu_input_poll), "SaveData_PollRepeatInput");
        Hook(ctx.Hook(0x00630cf0, h_pc_menu_input_press), "inputIsPressButton (save/load scope)");
        Hook(ctx.Hook(ControlMain, h_control_main), "Sg_ControlMain");
        Hook(ctx.Hook(EffectProcess, h_effect_process), "MsEffectProcess");
        Hook(ctx.Hook(CameraProcess, h_camera_process), "MsCameraProcess");
        Hook(ctx.Hook(CameraSetPlayer, h_camera_set_player), "Sg_CameraSetPlayer");
        Hook(ctx.Hook(CalcMiddle, h_calc_middle), "Ch_CalcMiddle");
        Hook(ctx.Hook(YiAnimMain, h_yi_anim), "yiAnimMain");
        Hook(ctx.Hook(VideoUpdate, h_video_update), "graphicVideoUpdate");
        Hook(ctx.Hook(OpLoopAfter, h_op_loop_after), "op_loop_ffx_after");
        Hook(ctx.Hook(DrawFilter, h_draw_filter), "Sg_DrawFilter");
        Hook(ctx.Hook(MainCalcRate, h_calc_rate), "Sg_MainCalcRate");
        Hook(ctx.Hook(EventJump, h_event_jump), "TkUpdateEventJump");
        Hook(ctx.Hook(SetWorldMatrix, h_set_world_matrix), "graphicCameraSetWorldMatrix");
        Hook(ctx.Hook(PresentFlip, h_present_flip), "Renderer_PresentFlip");
        Hook(ctx.Hook(VfxRegister, h_vfx_register), "VfxGeometry_Register");
        Hook(ctx.Hook(VfxSyncPath, h_vfx_sync_path), "graphicVFXSyncPath");
        Hook(ctx.Hook(VfxDrawEvent, h_vfx_draw_event), "PhyreScene_addVFXDrawEvent");
        Hook(ctx.Hook(ClothSchedule, h_cloth_schedule), "JobSchedule_Ch_Cloth_PerCharacter");
        Hook(ctx.Hook(ClothClear, h_cloth_clear), "Ch_DrawClothClear");
        Hook(ctx.Hook(DrawMain, h_draw_main), "Ch_DrawMain");
        Hook(ctx.Hook(ChrSetWorld, h_chr_set_world), "graphicCharacterInstanceSetWorldMatrix");
        Hook(ctx.Hook(ChrSetWorldByModel, h_chr_set_world_by_model), "graphicCharacterInstanceSetWorldMatrixByMdlID");
        Hook(ctx.Hook(ClothUpload, h_cloth_upload), "graphicCharacterInstanceSetClothVertexBuffers");
        Hook(ctx.Hook(CameraResetMove, h_camera_reset_move), "MsCameraResetMove");
        Hook(ctx.Hook(CameraCheckChange, h_camera_check_change), "MsSetCheckChange");
        Hook(ctx.Hook(UpdateGlobalTime, h_update_global_time), "FFXApplication_updateGlobalTime");
        Hook(ctx.Hook(TextureAnimate, h_texture_animate), "TextureAnimation_Animate");
        Hook(ctx.Hook(LightFlash, h_light_flash), "CharacterLighting_updateFlash");
        Hook(ctx.Hook(RadialBlur, h_radial_blur), "BlurEffect_update");
        Hook(ctx.Hook(ChrFogFade, h_chr_fog_fade), "FogEffectManager_updateChrFogFade");
        Hook(ctx.Hook(ObjectTranslation, h_object_translation), "graphicObjectSetTranslation");
        Hook(ctx.Hook(ObjectRotation, h_object_rotation), "graphicObjectSetRotation");
        Hook(ctx.Hook(MaterialUv, h_material_uv), "graphicSetMaterialUV");
        if (_smooth is not null) Hook(ctx.Hook(MorphWeight, h_smooth_morph), "MorphManager_setMorphWeight (smooth trace)");
        return ok;
    }

    private void Fail(string where, Exception ex) {
        // The run ends: the SDK takes it when the hook returns.
        if (ex is GameStoppedException) return;
        Fail(where, ex.ToString());
    }

    private void Fail(string where, string why) {
        if (Interlocked.Exchange(ref _failed, 1) != 0) return;
        if (OnGameThread) _pcMenuInputEdges.Reset();
        _log.Error($"{where} failed; the mod passes everything through to the game from now on: {why}");
        Status = $"stopped: {where} failed (see the log)";
        try {
            Frame.SetInterval(null);
            Frame.SetVsync(null);
            if (_applied) RestoreCamera();
        }
        catch {
            // Nothing more to do.
        }
    }

    private bool Redraw => _inFrame && _frame.Kind == FrameKind.Redraw;

    private bool OnGameThread => Environment.CurrentManagedThreadId == _gameThread;

    // ------------------------------------------------------------------ the frame

    private void h_update_ffx(ref Call call) {
        float dt = call.ArgF(0);
        if (Failed) {
            // Once: the map objects the mod placed between ticks get the game's own poses back.
            if (_objectsPlaced.Count > 0) {
                try {
                    RestoreObjects();
                }
                catch {
                    _objectsPlaced.Clear();
                    ClearSnaps();
                }
            }
            // The morph manager's slots the mod wrote get their own bits back, and the tracks go.
            try {
                ReleaseUv();
            }
            catch {
                _uvSaved.Clear();
                _uvTracks.Clear();
            }
            call.Next();
            return;
        }
        _gameThread = Environment.CurrentManagedThreadId;
        FrameSettings s = _settings();
        try {
            BeginFrame(dt, s);
        }
        catch (Exception ex) {
            Fail("the frame decision", ex);
            _inFrame = false;
            call.Next();
            return;
        }
        Stats.Add(Counter.Frames);
        if (_frame.Kind == FrameKind.Repeat) {
            Stats.Add(Counter.RepeatFrames);
            try {
                if (s.Interpolate && s.InterpolateRepeats && _frame.Alpha < 1 && !Ffx.MovieOn && !Ffx.WaitFramesByTime) MoveCameraWithoutUpdate(_frame.Alpha);
            }
            catch (Exception ex) {
                Fail("the camera on a repeated frame", ex);
            }
            if (_smooth is not null) SmoothFrame();
            _inFrame = false;
            call.Eax = 0;
            return;
        }
        if (_frame.Kind == FrameKind.Redraw) Stats.Add(Counter.RedrawFrames);
        else if (_frame.Kind == FrameKind.Tick) Stats.Add(Counter.TickFrames);
        _loop = 0;
        _syncFrame = false;
        _worldSeen = false;
        try {
            RestoreObjects();
            RestoreUv();
        }
        catch (Exception ex) {
            Fail("the map objects (put back)", ex);
        }
        if (_frame.Kind == FrameKind.Tick) _uvTick++;
        _uvMulti = _frame.Kind == FrameKind.Tick && _frame.Plan.Ticks > 1;
        _inFrame = true;
        if (_smoothSide is not null) SmoothTables("start");
        long start = Stopwatch.GetTimestamp();
        try {
            call.Next();
        }
        finally {
            try {
                if (_smoothSide is not null && !Failed) SmoothTables("end");
                if (!Failed) PlaceObjects(s);
                if (!Failed) PlaceUv(s);
            }
            catch (Exception ex) {
                Fail("the map objects between ticks", ex);
            }
            if (_trace is not null) TraceFrame();
            if (_smooth is not null) SmoothFrame();
            _inFrame = false;
            if (_frame.Kind != FrameKind.Vanilla) {
                Ffx.ExecFrames = _execSaved;
                _worldActive = _worldSeen;
            }
            // The time budget learns a tick's cost from the world's frames (a menu, a pause or a load runs no world tick).
            if (_frame.Kind == FrameKind.Tick && _worldSeen && !_syncFrame && !Failed) {
                _director.Observe(Stopwatch.GetElapsedTime(start).TotalSeconds, _frame.Plan.Ticks, s);
            }
        }
    }

    /// <summary>Reads the game, asks the director, and sets up what the frame needs before the game's update runs.</summary>
    private void BeginFrame(float dt, FrameSettings s) {
        if (_world == 0) {
            _world = Game.Alloc(64, 16);
            _event = Game.Alloc(16, 16);
            _objectArgs = Game.Alloc(32, 16);
        }
        double now = _clock.Elapsed.TotalSeconds;
        if (now >= _nextMonitorCheck) {
            _nextMonitorCheck = now + 1;
            MonitorHz = Frame.RefreshRate;
        }
        if (_logStats && Stats.Sample(now, 5.0) && now >= _nextStats) {
            _nextStats = now + 5;
            _log.Log(FormattableString.Invariant(
                $"{Stats.Rate(Counter.Presents):0.0} fps, {Stats.Rate(Counter.Frames):0.0} frames/s ({Stats.Rate(Counter.TickFrames):0.0} with ticks, {Stats.Rate(Counter.RedrawFrames):0.0} redrawn, {Stats.Rate(Counter.RepeatFrames):0.0} repeated), {Stats.Rate(Counter.WorldTicks):0.0} ticks/s, ×{LastScale:0.##}, monitor {MonitorHz} Hz; between ticks: {Stats.Rate(Counter.CharactersInterpolated):0}/s characters, {Stats.Rate(Counter.ClothInterpolated):0}/s cloth meshes, {Stats.Rate(Counter.ObjectsInterpolated):0}/s objects, {Stats.Rate(Counter.EffectReplays):0}/s effects replayed; camera cuts {_camera.Cuts}; {Status}"));
        }
        if (s.Enabled != _wasEnabled) {
            _wasEnabled = s.Enabled;
            _camera.Clear();
            _effects.Clear();
            // Updates without ticks while the mod was off: a pair recorded before it would look consecutive.
            _objects.ClearSamples();
            Ffx.ClearCarries();
            _log.Log(s.Enabled ? "on" : "off");
        }
        ApplyPresentation(s);

        int vsyncs = Ffx.FrameVsyncs;
        bool movie = Ffx.MovieOn || Ffx.WaitFramesByTime;
        // At start-up the scale ramps up from ×1 (a saved fast-forward must not hit the first world frame at once); the
        // game's checks are not called while it runs at ×1.
        double scale = _guard.Effective(s.TimeScale);
        string? excluded = null;
        if (s.Enabled && Math.Abs(scale - 1) > 1e-9) excluded = Excluded(s);
        ExcludedReason = excluded;
        FrameInput input = new(dt, vsyncs, _worldActive, movie, excluded is not null, s.Enabled ? Ffx.Booster : 1, scale);
        _frame = _director.Next(input, s);
        // The scene's animations run after updateFFX in this app frame (FFXApplication_animate), Repeat frames included.
        _sceneOn = s.Enabled && s.SceneTime && _frame.Kind != FrameKind.Vanilla;
        _sceneFrame = Ffx.AppFrames;
        _sceneStep = _frame.GameStep;
        if (_frame.Kind is FrameKind.Tick or FrameKind.Redraw && _worldActive && !movie) _guard.WorldFrame(dt, excluded is null ? scale : 1);
        _execSaved = Ffx.ExecFrames;
        if (_execSaved < 1) _execSaved = 1;
        LastAlpha = (float)_frame.Alpha;
        LastScale = (float)_frame.Scale;
        LastTicks = _frame.Plan.Ticks;
        LastRate = (float)_director.Accumulator.Rate;
        BudgetTicks = _director.MaxTicks(s);
        TickMs = (float)(_director.Budget.SecondsPerTick * 1000);
        Stats.Add(Counter.PlannedTicks, _frame.Plan.Ticks);
        _droppedCarry += _frame.Dropped;
        if (_droppedCarry >= 1) {
            long whole = (long)Math.Floor(_droppedCarry);
            Stats.Add(Counter.DroppedTicks, whole);
            _droppedCarry -= whole;
        }
        if (_frame.Kind == FrameKind.Vanilla && _applied) RestoreCamera();
        if (_frame.Kind == FrameKind.Vanilla) {
            _camera.Clear();
            _effects.Clear();
            _drawCounters.Clear();
        }
        ApplyMute(_frame.Kind != FrameKind.Vanilla && _frame.Mute);
        Status = _frame.Kind == FrameKind.Vanilla ? "off: the game's own timing" : "running";
        _pcMenuInputEdges.Observe(Ffx.U32(0x00ce72e8), Ffx.U32(0x0133c930) != 0,
            s.Enabled && _frame.Kind != FrameKind.Vanilla, _frame.Kind == FrameKind.Repeat,
            Ffx.U32(0x00ccb170), Ffx.U32(0x00ccb174));
    }

    private void h_pc_menu_input_poll(ref Call call) {
        if (!OnGameThread) {
            call.Next();
            return;
        }
        bool enabled = !Failed && _settings().Enabled;
        bool scoped = _pcMenuInputEdges.BeginPoll(Ffx.U32(0x00ce72e8), Ffx.U32(0x0133c930) != 0, enabled);
        try {
            call.Next();
        }
        finally {
            if (scoped) _pcMenuInputEdges.EndPoll(Ffx.U32(0x00ce72e8), Ffx.U32(0x0133c930) != 0,
                !Failed && _settings().Enabled);
        }
    }

    private void h_pc_menu_input_press(ref Call call) {
        call.Next();
        if (!OnGameThread || !_pcMenuInputEdges.InPoll || call.Caller != 0x006ef320 || call.Words < 1) return;
        // The cdecl wrapper's first stack word is its mask. Preserve the
        // complete original result unless a saved edge changes false to true.
        bool native = (call.Eax & 0xff) != 0;
        bool result = _pcMenuInputEdges.Press(Ffx.U32(0x00ce72e8), Ffx.U32(0x0133c930) != 0,
            !Failed && _settings().Enabled, call.Arg(0), native);
        if (!native && result) call.Eax = 1;
    }

    /// <summary>Why the time scale stays ×1 now, or null. Calls into the game (<c>Sg_CanSpeedUp</c> and the booster's checks), so only when the scale is not 1.</summary>
    private static string? Excluded(FrameSettings s) {
        bool booster = false;
        if (s.RespectBoosterLimits && Ffx.BoosterReady) {
            booster = (Game.Call(IsMapExcluded, Conv.Cdecl, (uint)Ffx.Map) & 0xff) != 0
                || ((int)Game.Call(BattleStatus, Conv.Cdecl) == 1 && (Game.Call(IsMagicExcluded, Conv.Cdecl) & 0xff) != 0)
                || Game.Call(SphereGrid, Conv.Cdecl) != 0
                || Ffx.SaveBusy;
        }
        return TimeScaleRules.Excluded(Ffx.SyncOn, Ffx.WaitFramesByTime, Ffx.MovieFading, Game.Call(CanSpeedUp, Conv.Cdecl) != 0, booster);
    }

    /// <summary>The frame interval and the vsync, through ffx-rust's controls (only when they change).</summary>
    private void ApplyPresentation(FrameSettings s) {
        double? interval = s.Enabled ? FramePacing.Interval(s.Target, s.FixedFps, MonitorHz) : null;
        if (!Nullable.Equals(interval, _intervalSet) || (_intervalSet is double d && double.IsNaN(d))) {
            if (Frame.SetInterval(interval)) _intervalSet = interval;
        }
        int vsync = !s.Enabled ? -1 : s.Vsync switch { VsyncMode.On => 1, VsyncMode.Off => 0, _ => -1 };
        if (vsync != _vsyncSet && Frame.SetVsync(vsync < 0 ? null : vsync == 1)) _vsyncSet = vsync;
    }

    private void ApplyMute(bool mute) {
        if (mute == _muted) return;
        // The booster mutes on its own; leave the sound off while it runs.
        if (mute || !Ffx.BoosterOn) Game.Call(SetMuteSound, Conv.Cdecl, mute ? 1u : 0u);
        _muted = mute;
    }

    private void h_main_loop(ref Call call) {
        if (Failed) {
            call.Next();
            return;
        }
        bool redraw = Redraw;
        int calm = 0;
        Span<byte> counters = stackalloc byte[Ffx.DrawCountersSize];
        try {
            if (_applied) RestoreCamera();
            _pushedThisLoop = false;
            _loopTicked = false;
            _clothRecord = false;
            _cameraSnapped = false;
            _updateSerial++;
            _worldCalls.BeginUpdate(_updateSerial);
            if (redraw) {
                calm = Ffx.CalmFrames;
                // The draw's own counters (the title's water, the dream noise): drawn as at the last tick, then put back.
                Ffx.ReadDrawCounters(counters);
                _drawCounters.BeginRedraw(counters);
                Ffx.WriteDrawCounters(counters);
            }
            else if (_inFrame && _frame.Kind == FrameKind.Tick) {
                // A game update with ticks records the effects' draws afresh: a call it does not reach replays nothing.
                _effects.Clear();
                Ffx.ReadDrawCounters(counters);
                _drawCounters.BeginTick(counters);
            }
        }
        catch (Exception ex) {
            Fail("Sg_MainLoop", ex);
        }
        Stats.Add(Counter.Updates);
        call.Next();
        if (redraw && !Failed) {
            Ffx.CalmFrames = calm;
            _drawCounters.EndRedraw(counters);
            Ffx.WriteDrawCounters(counters);
        }
        if (!Failed) {
            try {
                // The game's last calls in this update are its objects' poses at this tick.
                FrameSettings os = _settings();
                _objects.EndUpdate(_inFrame && _frame.Kind == FrameKind.Tick && _loopTicked && os.InterpolateObjects,
                    os.CharacterCutDistance, os.CharacterCutDegrees);
            }
            catch (Exception ex) {
                Fail("the map objects' history", ex);
            }
        }
        if (_clothRecord && !Failed) {
            // Sg_MainLoop waited for the cloth jobs Ch_DrawMain queued: the tick's cloth is final.
            _clothRecord = false;
            try {
                RecordCloth();
            }
            catch (Exception ex) {
                Fail("the cloth's history", ex);
            }
        }
    }

    private void h_frame_sync(ref Call call) {
        if (Failed || !_inFrame || _frame.Kind is FrameKind.Vanilla or FrameKind.Repeat) {
            call.Next();
            return;
        }
        try {
            if (_frame.Kind == FrameKind.Redraw) {
                // Nothing of Sg_FrameSync runs: no pad scan, no v-blank count, no sync clock, no effect read poll.
                Ffx.ExecFrames = 0;
                _loopTicked = false;
                call.Eax = 0;
                return;
            }
            if (Ffx.VoiceHold == 0) {
                // The frame's first update: let the game run its own step (the sync clock starts and steps there), then
                // replace its updates with the plan unless a voice-synced scene paces them.
                bool syncBefore = Ffx.SyncOn;
                call.Next();
                if (syncBefore || Ffx.SyncOn) {
                    _syncFrame = true;
                    Ffx.ExecFrames = 1;
                }
                else {
                    Ffx.ClearCarries();
                    Ffx.VoiceHold = Math.Max(1, _frame.Plan.Loops);
                    Ffx.ExecFrames = (sbyte)Math.Max(1, _frame.Plan.ExecFor(0));
                }
                _loop = 1;
                _loopTicked = true;
                return;
            }
            call.Next();
            Ffx.ExecFrames = (sbyte)(_syncFrame ? 1 : Math.Max(1, _frame.Plan.ExecFor(_loop)));
            _loop++;
            _loopTicked = true;
        }
        catch (Exception ex) {
            Fail("Sg_FrameSync", ex);
            Ffx.ExecFrames = _execSaved;
            call.Eax = 0;
        }
    }

    // ------------------------------------------------------------------ the holds (Redraw frames)

    /// <summary>Holds the function on a Redraw frame (it returns 0 without running), else runs it.</summary>
    private void Held(ref Call call, bool hold = true) {
        if (hold && Redraw && !Failed) call.Eax = 0;
        else call.Next();
    }

    private void h_update_scan(ref Call call) => Held(ref call);

    private void h_control_main(ref Call call) => Held(ref call);

    private void h_camera_process(ref Call call) => Held(ref call);

    private void h_camera_set_player(ref Call call) => Held(ref call);

    private void h_video_update(ref Call call) => Held(ref call);

    private void h_yi_anim(ref Call call) => Held(ref call, _settings().HoldFieldAnimation);

    /// <summary><c>JobSchedule_Ch_Cloth_PerCharacter</c>: <c>Ch_DrawMain</c> queues each cloth character's step (envelope, <c>Sg_ClothStep</c>, anchors) once per game update.</summary>
    private void h_cloth_schedule(ref Call call) => Held(ref call, _settings().HoldCloth);

    /// <summary><c>Ch_DrawClothClear</c>: clears a cloth character's vertex records before its step refills them.</summary>
    private void h_cloth_clear(ref Call call) => Held(ref call, _settings().HoldCloth);

    // ------------------------------------------------------------------ the effects (Redraw frames: held, their draws replayed)

    private void h_effect_process(ref Call call) {
        int half = (int)call.Arg(0);
        // The update half is held on every Redraw frame, as before; only its draws (if any) are replayed.
        EffectSlot slot = half == 0 ? EffectSlot.Update : EffectSlot.EffectsAfter;
        EffectsMode mode = half == 0 && _settings().Effects == EffectsMode.Run ? EffectsMode.Replay : _settings().Effects;
        Effect(ref call, slot, mode);
    }

    /// <summary>The start of each pass of the draw's effect loop: the effects' per-pass counters, the pads they read, the random latches.</summary>
    private void h_op_loop_after(ref Call call) {
        EffectsMode mode = _settings().Effects;
        if (EffectNow(mode) != EffectAction.Run) {
            call.Eax = 0;
            return;
        }
        if (Recording(mode)) _effects.BeginDrawPass();
        call.Next();
    }

    private void h_gs1_transfer(ref Call call) => Effect(ref call, EffectSlot.Gs1Transfer, _settings().Effects);

    private void h_field_particle(ref Call call) => Effect(ref call, EffectSlot.FieldParticles, _settings().Effects);

    private void h_part_loop(ref Call call) => Effect(ref call, EffectSlot.PartLoop, _settings().Effects);

    private void h_ot_draw(ref Call call) => Effect(ref call, EffectSlot.OtDraw, _settings().Effects);

    /// <summary>What an effect call does now (<see cref="EffectGate"/>): always Run outside a Tick or Redraw frame of the mod.</summary>
    private EffectAction EffectNow(EffectsMode mode) {
        if (Failed || !_inFrame || _frame.Kind is FrameKind.Vanilla or FrameKind.Repeat) return EffectAction.Run;
        return EffectGate.Decide(mode, _frame.Kind == FrameKind.Redraw);
    }

    /// <summary>Whether this call's draws are recorded: a frame with ticks, with replay on.</summary>
    private bool Recording(EffectsMode mode) => mode == EffectsMode.Replay && !Failed && _inFrame && _frame.Kind == FrameKind.Tick;

    /// <summary>Runs, holds or replays one of the draw loop's effect calls.</summary>
    private void Effect(ref Call call, EffectSlot slot, EffectsMode mode) {
        switch (EffectNow(mode)) {
            case EffectAction.Hold:
                call.Eax = 0;
                return;
            case EffectAction.Replay:
                ReplayEffects(slot);
                call.Eax = 0;
                return;
        }
        if (!Recording(mode)) {
            call.Next();
            return;
        }
        _effects.Begin(slot);
        try {
            call.Next();
        }
        finally {
            _effects.End();
        }
    }

    /// <summary>Whether a draw handed to the renderer now belongs to the effect call being recorded (game thread only: the job workers draw too).</summary>
    private bool Records => _effects.Recording is not null && !_replaying && !Failed && OnGameThread;

    /// <summary>
    ///     <c>VfxGeometry_Register</c> (<c>VFXDynamicGeometry</c> vtable <c>+8</c>, thiscall): updates the geometry's render
    ///     data for the renderer and puts it on the scene's VFX list for this frame. Every effect draw goes through it.
    /// </summary>
    private void h_vfx_register(ref Call call) {
        if (Records) _effects.Add(new EffectDraw(EffectDrawKind.Register, (nint)call.Arg(0), (int)call.Arg(1), Ffx.VfxCurrentType));
        call.Next();
    }

    private void h_vfx_sync_path(ref Call call) {
        if (Records) _effects.Add(new EffectDraw(EffectDrawKind.SyncPath));
        call.Next();
    }

    private void h_vfx_draw_event(ref Call call) {
        nint scene = (nint)call.Arg(0), ev = (nint)call.Arg(1);
        if (Records && ev != 0) {
            int* e = Ffx.At<int>(ev);
            _effects.Add(new EffectDraw(EffectDrawKind.DrawEvent, scene, E0: e[0], E1: e[1], E2: e[2], E3: e[3]));
        }
        call.Next();
    }

    /// <summary>
    ///     Hands the renderer again what <paramref name="slot"/>'s call handed it at the last tick: each geometry still in
    ///     the render data table, its vertex arrays copied into this frame's dynamic-geometry buffer, put on the VFX list
    ///     with the same flags; the paths and draw events in between, in order.
    /// </summary>
    private void ReplayEffects(EffectSlot slot) {
        IReadOnlyList<EffectDraw> draws = _effects.Entries(slot);
        if (draws.Count == 0 || Ffx.GraphicSkipFrame) return;
        try {
            if (_liveSerial != _updateSerial) {
                _liveSerial = _updateSerial;
                LiveGeometries();
                _copied.Clear();
            }
            _replaying = true;
            byte type = Ffx.VfxCurrentType;
            try {
                foreach (EffectDraw d in draws) {
                    switch (d.Kind) {
                        case EffectDrawKind.Register:
                            if (!_live.Contains(d.Target)) {
                                Stats.Add(Counter.EffectsGone);
                                break;
                            }
                            if (_copied.Add(d.Target)) CopyVertices(d.Target);
                            Ffx.VfxCurrentType = d.VfxType;
                            Game.Call(VfxRegister, Conv.Thiscall, (uint)d.Target, (uint)d.Flags);
                            Stats.Add(Counter.EffectReplays);
                            break;
                        case EffectDrawKind.SyncPath:
                            Game.Call(VfxSyncPath, Conv.Cdecl);
                            break;
                        case EffectDrawKind.DrawEvent:
                            if (d.Target == 0 || d.Target != Ffx.PhyreScene) break;
                            int* e = Game.Ptr<int>(_event);
                            e[0] = d.E0;
                            e[1] = d.E1;
                            e[2] = d.E2;
                            e[3] = d.E3;
                            Game.Call(VfxDrawEvent, Conv.Thiscall, (uint)d.Target, _event);
                            break;
                    }
                }
            }
            finally {
                Ffx.VfxCurrentType = type;
                _replaying = false;
            }
        }
        catch (Exception ex) {
            Fail("the effects' replay", ex);
        }
    }

    /// <summary>The geometries the VFX render data table holds now (its <c>std::map</c> walked in order, as <c>ClearVFXDrawData</c> does).</summary>
    private void LiveGeometries() {
        _live.Clear();
        nint table = Ffx.VfxRenderDataTable;
        if (table == 0) return;
        nint head = Ffx.Ptr(table);
        if (head == 0) return;
        nint node = Ffx.Ptr(head);
        for (int guard = 0; node != head && node != 0 && guard < 1 << 20; guard++) {
            if (Ffx.U8(node + 0xd) != 0) break;
            nint geometry = Ffx.Ptr(node + 0x18);
            if (geometry != 0) _live.Add(geometry);
            nint right = Ffx.Ptr(node + 8);
            if (right == 0) break;
            if (Ffx.U8(right + 0xd) == 0) {
                node = right;
                for (nint left = Ffx.Ptr(node); Ffx.U8(left + 0xd) == 0; left = Ffx.Ptr(node)) node = left;
            }
            else {
                nint parent = Ffx.Ptr(node + 4);
                while (Ffx.U8(parent + 0xd) == 0 && node == Ffx.Ptr(parent + 8)) {
                    node = parent;
                    parent = Ffx.Ptr(node + 4);
                }
                node = parent;
            }
        }
    }

    /// <summary>
    ///     The geometry's vertex arrays of the frame before, copied into this frame's dynamic-geometry buffer: the buffers
    ///     flip every drawn frame and the flip clears each segment's entry for the new buffer (<c>ClearVFXDrawData</c>), so a
    ///     geometry no effect wrote this frame has nothing to draw. Each segment with data in the previous buffer and none
    ///     in the current one gets a block (<c>graphicDynGeoMemManagerGetBufferForSegment</c>, which also records it as the
    ///     current one) and its five arrays copied.
    /// </summary>
    private static void CopyVertices(nint geometry) {
        nint rd = Ffx.Ptr(geometry + 0x24);
        if (rd == 0 || !Ffx.TryDynGeoBuffers(out int cur, out int count)) return;
        int segments = Ffx.I32(rd + 0x90);
        nint table = Ffx.Ptr(rd + 0x94);
        if (segments <= 0 || segments > 4096 || table == 0) return;
        int prev = DynGeoSegment.Previous(cur, count);
        int firstArray = DynGeoSegment.Arrays[0].Offset;
        for (int i = 0; i < segments; i++) {
            nint seg = table + i * DynGeoSegment.Size;
            if (Ffx.Ptr(seg + DynGeoSegment.At(firstArray, cur)) != 0 || Ffx.Ptr(seg + DynGeoSegment.At(firstArray, prev)) == 0) continue;
            int vertices = Ffx.I32(seg + DynGeoSegment.At(DynGeoSegment.VertexCount, prev));
            int indices = Ffx.I32(seg + DynGeoSegment.At(DynGeoSegment.IndexCount, prev));
            if (vertices is <= 0 or > DynGeoSegment.MaxCount || indices is < 0 or > DynGeoSegment.MaxCount) continue;
            // Out of buffer memory: the game prints it and draws nothing more this frame; so does the replay.
            if (Game.Call(SegmentBuffer, Conv.Cdecl, (uint)rd, (uint)i, (uint)vertices, (uint)indices) == 0) return;
            foreach ((int Offset, int Bytes, bool PerIndex) array in DynGeoSegment.Arrays) {
                nint from = Ffx.Ptr(seg + DynGeoSegment.At(array.Offset, prev)), to = Ffx.Ptr(seg + DynGeoSegment.At(array.Offset, cur));
                long bytes = DynGeoSegment.Bytes(array, vertices, indices);
                if (from != 0 && to != 0 && bytes > 0) Buffer.MemoryCopy(Ffx.At<byte>(from), Ffx.At<byte>(to), bytes, bytes);
            }
        }
    }

    /// <summary>
    ///     <c>Ch_CalcMiddle</c>: the characters' bones (<c>Ch_CalcMiddle_Batch</c> on the job workers, which hand them to
    ///     the renderer instances through <c>graphicCharacterInstanceSetSkeletonMatrices</c>) and their motion events.
    ///     Held on a Redraw frame. After a tick it is where each character's matrix and bones are final: they go into the
    ///     history (<see cref="CharacterHistory"/>).
    /// </summary>
    private void h_calc_middle(ref Call call) {
        FrameSettings s = _settings();
        if (Redraw && !Failed && s.HoldCharacters) {
            call.Eax = 0;
            return;
        }
        // Nothing is written into the bone arrays here: Ch_CalcMain queued the ordinary characters' bone jobs
        // (Ch_CalcMiddle_Batch pass 0) without waiting, and they may be writing those arrays now; Ch_CalcMiddle
        // waits for them first thing. After it returns every job is done (RecordCharacters).
        bool record = !Failed && _inFrame && _frame.Kind == FrameKind.Tick && _loopTicked;
        call.Next();
        if (record && !Failed) {
            try {
                _clothRecord = RecordCharacters(s) && s.InterpolateCloth && s.HoldCloth;
            }
            catch (Exception ex) {
                Fail("the characters' history", ex);
            }
        }
    }

    // ------------------------------------------------------------------ the characters (between ticks)

    /// <summary>
    ///     Each character's matrix and its instances' bones after a tick, into the history; a new map starts it again.
    ///     True when a tick update was begun (the cloth is then recorded at the update's end).
    /// </summary>
    private bool RecordCharacters(FrameSettings s) {
        int map = Ffx.Map;
        if (map != _charMap || !s.InterpolateCharacters) {
            _charMap = map;
            _chars.Clear();
            _bonesWritten.Clear();
            _cloth.Clear();
            _clothWritten.Clear();
            if (!s.InterpolateCharacters) return false;
        }
        _chars.BeginTick();
        int n = Ffx.ChrCount;
        nint chars = Ffx.ChrArray;
        if (chars == 0 || n is <= 0 or > 4096) return true;
        for (int i = 0; i < n; i++) {
            nint c = chars + i * Ffx.ChrSize;
            if (Ffx.U8(c + Ffx.ChrActive) == 0) continue;
            nint list = Ffx.Ptr(c + Ffx.ChrInstances);
            _chars.PushRoot(c, ChrIdentity(c, list), *Ffx.At<Matrix4x4>(c + Ffx.ChrMatrix), s.CharacterCutDistance, s.CharacterCutDegrees);
            if (!s.InterpolateBones) continue;
            PushBones(list);
            PushBones(Ffx.Ptr(c + Ffx.ChrShadowInstances));
        }
        _chars.Prune();
        return true;
    }

    private static ulong ChrIdentity(nint c, nint list) => CharacterHistory.Identity(Game.Read<ushort>((uint)(c + Ffx.ChrId)), (uint)list);

    /// <summary>
    ///     The renderer instances of a character's instance list (<c>+0x830</c> or <c>+0x838</c>: count <c>[list] &amp;
    ///     0x7fffffff</c>, instances at <c>[list + 4]</c>) and each one's bone matrices: <c>[instance + 0xc]</c>, 64 bytes each,
    ///     <c>[[instance] + 0x18] &amp; 0x7fffffff</c> of them, as <c>graphicCharacterInstanceSetSkeletonMatrices</c> fills them.
    /// </summary>
    private static int Instances(nint list, Span<nint> into) {
        if (list == 0) return 0;
        uint n = Ffx.U32(list) & 0x7fffffff;
        nint arr = Ffx.Ptr(list + 4);
        if (arr == 0 || n == 0 || n > into.Length) return 0;
        for (int k = 0; k < n; k++) into[k] = Ffx.Ptr(arr + 4 * k);
        return (int)n;
    }

    /// <summary>An instance's bone array: its game address and count.</summary>
    private static bool Bones(nint inst, out nint bones, out int count) {
        bones = 0;
        count = 0;
        if (inst == 0) return false;
        nint mesh = Ffx.Ptr(inst);
        bones = Ffx.Ptr(inst + 0xc);
        if (mesh == 0 || bones == 0) return false;
        count = Ffx.I32(mesh + 0x18) & 0x7fffffff;
        return count is > 0 and <= 1024;
    }

    private static Span<Matrix4x4> BoneSpan(nint bones, int count) => new(Ffx.At<Matrix4x4>(bones), count);

    /// <summary>
    ///     Records the instances' bones after a tick. An array that still holds exactly what the mod wrote between
    ///     ticks was not updated by the game this tick (the character is paused, hidden or still): its last true bones
    ///     are recorded again, not the interpolated ones.
    /// </summary>
    private void PushBones(nint list) {
        Span<nint> inst = stackalloc nint[64];
        int n = Instances(list, inst);
        for (int k = 0; k < n; k++) {
            if (!Bones(inst[k], out nint bones, out int count)) continue;
            ulong id = CharacterHistory.Identity((uint)bones, (uint)count);
            Span<Matrix4x4> now = BoneSpan(bones, count);
            if (_bonesWritten.Remove(inst[k], out Matrix4x4[]? written) && written.Length == count && now.SequenceEqual(written)) {
                if (_boneScratch.Length < count) _boneScratch = new Matrix4x4[count];
                Span<Matrix4x4> latest = _boneScratch.AsSpan(0, count);
                if (_chars.TryLatestBones(inst[k], id, latest)) {
                    latest.CopyTo(now);
                    _chars.PushBones(inst[k], id, latest);
                    continue;
                }
            }
            _chars.PushBones(inst[k], id, now);
        }
    }

    /// <summary>
    ///     <c>Ch_DrawMain</c>: draws every character, from its matrix (<c>+0x1d0</c>, through
    ///     <c>graphicCharacterInstanceSetWorldMatrix</c>) and its instances' bones. Each character the history can draw
    ///     between ticks gets the correction from its true matrix to the interpolated one (applied to the world matrices
    ///     the draw hands the renderer, <see cref="h_chr_set_world"/>), and its instances the interpolated bones. The
    ///     character's own matrix stays true: the cloth, the shadows, the cull and the game's logic read it.
    /// </summary>
    private void h_draw_main(ref Call call) {
        if (Failed) {
            call.Next();
            return;
        }
        FrameSettings s = _settings();
        // Between ticks only: a frame drawn at the tick itself (alpha 1, the game's own 30 fps) passes through.
        bool on = _inFrame && _frame.Kind is FrameKind.Tick or FrameKind.Redraw && _frame.Alpha < 1 && s.InterpolateCharacters;
        try {
            _rootDelta.Clear();
            _drawnRoot.Clear();
            if (on) Corrections(_frame.Alpha);
            WriteBones(_frame.Alpha, interpolate: on && s.InterpolateBones);
            // The cloth is drawn from FFXApplication_render's upload, after this update (h_cloth_upload).
            _clothBlend = on && s.InterpolateCloth && s.HoldCloth;
            _clothBones = s.InterpolateBones;
            _clothArmed = OnGameThread && (_clothBlend || _clothWritten.Count > 0);
        }
        catch (Exception ex) {
            Fail("the characters between ticks", ex);
            _rootDelta.Clear();
            _drawnRoot.Clear();
            call.Next();
            return;
        }
        _inDrawMain = _rootDelta.Count > 0;
        try {
            call.Next();
        }
        finally {
            _inDrawMain = false;
        }
    }

    /// <summary>For each character drawn between ticks: true matrix⁻¹ × interpolated matrix, for both its instance lists.</summary>
    private void Corrections(double alpha) {
        int n = Ffx.ChrCount;
        nint chars = Ffx.ChrArray;
        if (chars == 0 || n is <= 0 or > 4096) return;
        for (int i = 0; i < n; i++) {
            nint c = chars + i * Ffx.ChrSize;
            if (Ffx.U8(c + Ffx.ChrActive) == 0) continue;
            nint list = Ffx.Ptr(c + Ffx.ChrInstances);
            ulong id = ChrIdentity(c, list);
            Matrix4x4 truth = *Ffx.At<Matrix4x4>(c + Ffx.ChrMatrix);
            // Something moved it since the tick (a magic file's swap): draw it as it is.
            if (!_chars.TryLatestRoot(c, id, out Matrix4x4 latest) || CameraInterpolator.RelativeChange(latest, truth) > 1e-5) continue;
            if (!_chars.TryRoot(c, id, alpha, out Matrix4x4 drawn) || !Matrix4x4.Invert(truth, out Matrix4x4 inverse)) continue;
            Matrix4x4 delta = inverse * drawn;
            _drawnRoot[c] = drawn;
            if (list != 0) _rootDelta[list] = delta;
            nint shadow = Ffx.Ptr(c + Ffx.ChrShadowInstances);
            if (shadow != 0) _rootDelta[shadow] = delta;
            Stats.Add(Counter.CharactersInterpolated);
        }
    }

    /// <summary>
    ///     Writes every character instance's bones: interpolated where the history allows (and the character is not a
    ///     warp), else the tick's own where the mod wrote them before. Only instances a character holds now are touched.
    /// </summary>
    private void WriteBones(double alpha, bool interpolate) {
        if (!interpolate && _bonesWritten.Count == 0) return;
        _bonesSeen.Clear();
        int n = Ffx.ChrCount;
        nint chars = Ffx.ChrArray;
        Span<nint> inst = stackalloc nint[64];
        if (chars != 0 && n is > 0 and <= 4096) {
            for (int i = 0; i < n; i++) {
                nint c = chars + i * Ffx.ChrSize;
                if (Ffx.U8(c + Ffx.ChrActive) == 0) continue;
                nint list = Ffx.Ptr(c + Ffx.ChrInstances);
                bool lerp = interpolate && !_chars.RootCut(c) && _chars.TryRoot(c, ChrIdentity(c, list), alpha, out _);
                for (int l = 0; l < 2; l++) {
                    int count = Instances(l == 0 ? list : Ffx.Ptr(c + Ffx.ChrShadowInstances), inst);
                    for (int k = 0; k < count; k++) {
                        if (_bonesSeen.Add(inst[k])) WriteInstanceBones(inst[k], alpha, lerp);
                    }
                }
            }
        }
        // Instances no character holds any more: forget them (their memory may be gone).
        if (_bonesWritten.Count > _bonesSeen.Count) {
            foreach (nint k in new List<nint>(_bonesWritten.Keys)) {
                if (!_bonesSeen.Contains(k)) _bonesWritten.Remove(k);
            }
        }
    }

    private void WriteInstanceBones(nint inst, double alpha, bool lerp) {
        if (!Bones(inst, out nint bones, out int count)) return;
        ulong id = CharacterHistory.Identity((uint)bones, (uint)count);
        if (_boneScratch.Length < count) _boneScratch = new Matrix4x4[count];
        Span<Matrix4x4> scratch = _boneScratch.AsSpan(0, count);
        if (lerp && _chars.TryBones(inst, id, alpha, scratch)) {
            scratch.CopyTo(BoneSpan(bones, count));
            if (!_bonesWritten.TryGetValue(inst, out Matrix4x4[]? written) || written.Length != count) _bonesWritten[inst] = written = new Matrix4x4[count];
            scratch.CopyTo(written);
        }
        else if (_bonesWritten.Remove(inst) && _chars.TryLatestBones(inst, id, scratch)) {
            // Not interpolated now (a warp, the setting off): the tick's own bones again.
            scratch.CopyTo(BoneSpan(bones, count));
        }
    }

    /// <summary><c>graphicCharacterInstanceSetWorldMatrix(list, matrix)</c>: in <c>Ch_DrawMain</c>, a character drawn between ticks gets its correction.</summary>
    private void h_chr_set_world(ref Call call) {
        nint list = (nint)call.Arg(0), matrix = (nint)call.Arg(1);
        nint m = Corrected(list, matrix);
        if (m != matrix) {
            LogWorld(list, matrix, -1);
            call.Arg(1) = (uint)m;
        }
        call.Next();
    }

    /// <summary><c>graphicCharacterInstanceSetWorldMatrixByMdlID(list, matrix, model)</c>: the same for one model of the character.</summary>
    private void h_chr_set_world_by_model(ref Call call) {
        nint list = (nint)call.Arg(0), matrix = (nint)call.Arg(1);
        nint m = Corrected(list, matrix);
        if (m != matrix) {
            LogWorld(list, matrix, (int)call.Arg(2));
            call.Arg(1) = (uint)m;
        }
        call.Next();
    }

    /// <summary>
    ///     The world matrix to hand the renderer: <c>Ch_DrawMain</c>'s is (base element ×) scale × the character's matrix
    ///     (<c>FFXVu0MulMatrix(out, a, b)</c> is <c>b × a</c>), so the correction goes on the right. A copy: the draw passes
    ///     the same matrix on to the next call.
    /// </summary>
    private nint Corrected(nint list, nint matrix) {
        if (!_inDrawMain || matrix == 0 || Failed || !OnGameThread
            || !_rootDelta.TryGetValue(list, out Matrix4x4 delta)) return matrix;
        *Game.Ptr<Matrix4x4>(_world) = *Ffx.At<Matrix4x4>(matrix) * delta;
        return (nint)_world;
    }

    // ------------------------------------------------------------------ camera cuts

    /// <summary>
    ///     <c>MsCameraResetMove(camera, flags)</c> (<c>0x007bed60</c>): stops a camera side's move and, unless
    ///     <c>flags</c> bit 3, puts it at its target now. The scripts' cut natives (<c>CamFocusCut</c> 0x6034,
    ///     <c>CamMoveFinish</c> 0x6016), <c>MsAtelResetMoveCameraID</c> and the magic files' <c>opu_camera</c> call it: the
    ///     game's own "this is a new shot". Noted for the update's camera sample (<see cref="CameraHistory.Push"/>).
    /// </summary>
    private void h_camera_reset_move(ref Call call) {
        if (_inFrame && !Failed && (call.Arg(1) & 8) == 0) _cameraSnapped = true;
        call.Next();
    }

    /// <summary>
    ///     <c>MsSetCheckChange(camera, side, step, mode)</c> (<c>0x007c0790</c>): where every camera request setter puts a
    ///     side, its roll or its depth at its target now when no move runs. Called from the event scripts
    ///     (<c>TkUpdateEventJump</c>) it is a script setting its shot; elsewhere it runs every tick and says nothing.
    /// </summary>
    private void h_camera_check_change(ref Call call) {
        if (_inEventJump && _inFrame && !Failed) _cameraSnapped = true;
        call.Next();
    }

    /// <summary>
    ///     The camera cut at this tick (a new shot, by the thresholds or the game's instant set): every character and its
    ///     cloth is drawn as the tick left it, like a warp, until the next tick. <c>Ch_DrawMain</c> ran before the camera
    ///     (<c>MsScreenProcess</c>) in this update, so what it handed the renderer between ticks is put back: the true
    ///     world matrices sent again, the tick's bones written back. The cloth's upload comes after the update and finds
    ///     no character to blend.
    /// </summary>
    private void CutCharacters() {
        _chars.CutAll();
        // The map's objects are placed after the update (PlaceObjects): none between ticks from this tick on.
        _objects.CutAll();
        _cloth.CutAll(_chars.Serial);
        _rootDelta.Clear();
        _drawnRoot.Clear();
        if (_worldCalls.Count > 0 && OnGameThread && _worldCalls.Take(_updateSerial, ListIntact, _worldReplay) > 0) {
            foreach (WorldMatrixLog.Entry e in _worldReplay) {
                *Game.Ptr<Matrix4x4>(_world) = e.Truth;
                if (e.Model < 0) Game.Call(ChrSetWorld, Conv.Cdecl, (uint)e.List, _world);
                else Game.Call(ChrSetWorldByModel, Conv.Cdecl, (uint)e.List, _world, (uint)e.Model);
            }
            _worldReplay.Clear();
        }
        WriteBones(_frame.Alpha, interpolate: false);
    }

    /// <summary>Logs a world matrix the mod corrected in <c>Ch_DrawMain</c>, with the list as it is now.</summary>
    private void LogWorld(nint list, nint matrix, int model) {
        if (list == 0 || matrix == 0) return;
        _worldCalls.Add(_updateSerial, new WorldMatrixLog.Entry(list, *Ffx.At<Matrix4x4>(matrix), model, Ffx.U32(list) & 0x7fffffff, Ffx.Ptr(list + 4)));
    }

    /// <summary>
    ///     Whether a logged list may be written again: still the instance list (<c>+0x830</c> or <c>+0x838</c>) of an active
    ///     character, with the count and instance array it was logged with and no null instance. Anything else is left as
    ///     the game has it.
    /// </summary>
    private static bool ListIntact(WorldMatrixLog.Entry e) {
        if (!IsCharacterList(e.List)) return false;
        nint arr = Ffx.Ptr(e.List + 4);
        // WorldMatrixLog.Intact's own checks, read in place (a lambda over arr made a closure and a delegate per list per frame).
        uint n = Ffx.U32(e.List) & 0x7fffffff;
        if (arr == 0 || n == 0 || n > 64 || n != e.Count || arr != e.Instances) return false;
        for (int i = 0; i < n; i++) {
            if (Ffx.Ptr(arr + 4 * i) == 0) return false;
        }
        return true;
    }

    private static bool IsCharacterList(nint list) {
        int n = Ffx.ChrCount;
        nint chars = Ffx.ChrArray;
        if (list == 0 || chars == 0 || n is <= 0 or > 4096) return false;
        for (int i = 0; i < n; i++) {
            nint c = chars + i * Ffx.ChrSize;
            if (Ffx.U8(c + Ffx.ChrActive) == 0) continue;
            if (Ffx.Ptr(c + Ffx.ChrInstances) == list || Ffx.Ptr(c + Ffx.ChrShadowInstances) == list) return true;
        }
        return false;
    }

    // ------------------------------------------------------------------ the cloth (between ticks)

    /// <summary>
    ///     A character's cloth meshes: its render cloth (<c>chr + 0x834</c>) in its set-up state (<c>+0xc</c> 2, as
    ///     <c>Ch_UpdateClothMatrix</c> leaves it), <c>+0x14</c> lists from <c>+0x30</c>, each a <c>u32</c> count and mesh
    ///     pointers.
    /// </summary>
    private static int ClothMeshes(nint chr, Span<nint> into) {
        // As Ch_UpdateClothMatrix and Sg_ClothPlaceAnchors: a render cloth and the cloth set up (flags bit 21).
        if ((Ffx.U32(chr + Ffx.ChrFlags) & Ffx.ChrClothReady) == 0) return 0;
        nint rc = Ffx.Ptr(chr + Ffx.ChrCloth);
        if (rc == 0 || (rc & 3) != 0 || Ffx.I32(rc + 0xc) != 2) return 0;
        uint lists = Ffx.U32(rc + 0x14);
        if (lists > 128) return 0;
        int n = 0;
        for (int i = 0; i < lists; i++) {
            nint list = Ffx.Ptr(rc + 0x30 + 4 * i);
            if (list == 0) continue;
            if ((list & 3) != 0) return 0;
            uint count = Ffx.U32(list);
            if (count > 256) return 0;
            for (int k = 0; k < count && n < into.Length; k++) {
                nint mesh = Ffx.Ptr(list + 4 + 4 * k);
                if ((mesh & 3) != 0) return 0;
                if (mesh != 0) into[n++] = mesh;
            }
        }
        return n;
    }

    /// <summary>A cloth mesh's drawn vertices: <c>+0x44</c> of them at <c>[+0x4c]</c>, 16 bytes each (<c>Sg_ClothPlaceAnchors</c>' output).</summary>
    private static bool ClothVertices(nint mesh, out nint vertices, out int count) {
        count = Ffx.I32(mesh + 0x44);
        vertices = Ffx.Ptr(mesh + 0x4c);
        // The vertex buffers come from the cloth heap, 16-aligned (graphicCharacterInstanceGetClothVertexBuffers).
        return vertices != 0 && (vertices & 0xf) == 0 && count is > 0 and <= 65536;
    }

    private Span<Vector4> ClothScratch(int count) {
        if (_clothScratch.Length < count) _clothScratch = new Vector4[count];
        return _clothScratch.AsSpan(0, count);
    }

    /// <summary>
    ///     The end of a game update with a tick: each cloth mesh's vertices and local matrix into the history. A mesh the
    ///     game did not write this update (it still holds what the mod wrote: the character hidden or its cloth not stepped)
    ///     gets its last true sample back and records that again, not the blend.
    /// </summary>
    private void RecordCloth() {
        int serial = _chars.Serial;
        int n = Ffx.ChrCount;
        nint chars = Ffx.ChrArray;
        if (chars == 0 || n is <= 0 or > 4096) return;
        Span<nint> meshes = stackalloc nint[256];
        for (int i = 0; i < n; i++) {
            nint c = chars + i * Ffx.ChrSize;
            if (Ffx.U8(c + Ffx.ChrActive) == 0) continue;
            int m = ClothMeshes(c, meshes);
            if (m == 0) continue;
            Matrix4x4 root = *Ffx.At<Matrix4x4>(c + Ffx.ChrMatrix);
            for (int k = 0; k < m; k++) {
                nint mesh = meshes[k];
                if (!ClothVertices(mesh, out nint v, out int count)) continue;
                ulong id = CharacterHistory.Identity((uint)v, (uint)count);
                Span<Vector4> live = new(Ffx.At<Vector4>(v), count);
                Matrix4x4* world = Ffx.At<Matrix4x4>(mesh);
                Span<Vector4> latest = ClothScratch(count);
                Matrix4x4 local;
                if (_clothWritten.Remove(mesh, out (Matrix4x4 World, Vector4[] Vertices) written)
                    && _cloth.TryLatest(mesh, id, out Matrix4x4 latestLocal, latest)) {
                    if (written.Vertices.Length == count && live.SequenceEqual(written.Vertices)) latest.CopyTo(live);
                    if (*world == written.World) {
                        local = latestLocal;
                        *world = ClothHistory.World(local, root);
                    }
                    else if (!ClothHistory.Local(*world, root, out local)) continue;
                }
                else if (!ClothHistory.Local(*world, root, out local)) continue;
                _cloth.Push(mesh, id, serial, local, live);
            }
        }
        _cloth.Prune(serial);
    }

    /// <summary>
    ///     <c>graphicCharacterInstanceSetClothVertexBuffers</c> (<c>0x0063b740</c>, <c>FFXApplication_render</c>, main
    ///     thread, after the update): hands each cloth mesh's matrix and vertices to the renderer. Before it runs, each
    ///     cloth mesh of a character drawn between ticks gets the blend of its last two ticks, placed with the character as
    ///     drawn.
    /// </summary>
    private void h_cloth_upload(ref Call call) {
        if (_clothArmed && !Failed && OnGameThread) {
            _clothArmed = false;
            try {
                WriteCloth(_frame.Alpha, _clothBlend, _clothBones);
            }
            catch (Exception ex) {
                Fail("the cloth between ticks", ex);
            }
        }
        call.Next();
    }

    /// <summary>
    ///     Writes every cloth mesh of a character drawn between ticks: blended where the history has its last two ticks
    ///     and the bones are interpolated too, else the tick's cloth carried along with the character; a mesh the mod wrote
    ///     before and does not blend now gets its tick's own vertices back.
    /// </summary>
    private void WriteCloth(double alpha, bool blend, bool bones) {
        if (!blend && _clothWritten.Count == 0) return;
        _clothSeen.Clear();
        int serial = _chars.Serial;
        int n = Ffx.ChrCount;
        nint chars = Ffx.ChrArray;
        Span<nint> meshes = stackalloc nint[256];
        if (chars != 0 && n is > 0 and <= 4096) {
            for (int i = 0; i < n; i++) {
                nint c = chars + i * Ffx.ChrSize;
                if (Ffx.U8(c + Ffx.ChrActive) == 0) continue;
                int m = ClothMeshes(c, meshes);
                if (m == 0) continue;
                Matrix4x4 drawn = default;
                bool lerp = blend && _drawnRoot.TryGetValue(c, out drawn);
                Matrix4x4 root = *Ffx.At<Matrix4x4>(c + Ffx.ChrMatrix);
                for (int k = 0; k < m; k++) {
                    nint mesh = meshes[k];
                    if (!_clothSeen.Add(mesh) || !ClothVertices(mesh, out nint v, out int count)) continue;
                    ulong id = CharacterHistory.Identity((uint)v, (uint)count);
                    WriteMesh(mesh, id, new Span<Vector4>(Ffx.At<Vector4>(v), count), serial, alpha, lerp, bones, root, drawn);
                }
            }
        }
        // Meshes no character holds any more: forget them (their memory may be gone).
        if (_clothWritten.Count > _clothSeen.Count) {
            foreach (nint k in new List<nint>(_clothWritten.Keys)) {
                if (!_clothSeen.Contains(k)) _clothWritten.Remove(k);
            }
        }
    }

    private void WriteMesh(nint mesh, ulong id, Span<Vector4> live, int serial, double alpha, bool lerp, bool bones, in Matrix4x4 root, in Matrix4x4 drawn) {
        int count = live.Length;
        Matrix4x4* world = Ffx.At<Matrix4x4>(mesh);
        Span<Vector4> scratch = ClothScratch(count);
        if (lerp) {
            Matrix4x4 local;
            if (bones && _cloth.TryBlend(mesh, id, serial, alpha, out local, scratch)) {
                scratch.CopyTo(live);
                Stats.Add(Counter.ClothInterpolated);
            }
            // One sample only (new, or its vertex buffer changed), or the bones drawn as they are: the tick's cloth goes
            // along with the character.
            else if (!ClothHistory.Local(*world, root, out local)) return;
            *world = ClothHistory.World(local, drawn);
            if (!_clothWritten.TryGetValue(mesh, out (Matrix4x4 World, Vector4[] Vertices) w) || w.Vertices.Length != count) w.Vertices = new Vector4[count];
            live.CopyTo(w.Vertices);
            w.World = *world;
            _clothWritten[mesh] = w;
        }
        else if (_clothWritten.Remove(mesh) && _cloth.TryLatest(mesh, id, out Matrix4x4 latest, scratch)) {
            // Not between ticks now (a warp, the setting off): the tick's own cloth again.
            scratch.CopyTo(live);
            *world = ClothHistory.World(latest, root);
        }
    }

    // ------------------------------------------------------------------ the map's moving objects (between ticks)

    /// <summary>
    ///     <c>graphicObjectSetTranslation(id, pos)</c> (<c>0x006426c0</c>): the field's animation (<c>yiRender_draw</c>, each
    ///     update) and the event scripts (<c>yiSetRotTransDObj</c>/<c>Group</c>) place a map object; its meshes' world
    ///     matrices get the translation. The game's own calls are noted as the object's pose (<see cref="ObjectHistory"/>);
    ///     the mod's own (<see cref="PlaceObjects"/>, <see cref="RestoreObjects"/>) pass straight through.
    /// </summary>
    private void h_object_translation(ref Call call) {
        int id = (int)call.Arg(0);
        nint pos = (nint)call.Arg(1);
        if (!_placingObjects && !Failed && pos != 0 && OnGameThread) {
            try {
                ulong identity = Ffx.ObjectIdentity(id);
                if (identity != 0) _objects.SawPosition(id, identity, *Ffx.At<Vector3>(pos));
            }
            catch (Exception ex) {
                Fail("graphicObjectSetTranslation", ex);
            }
        }
        call.Next();
    }

    /// <summary><c>graphicObjectSetRotation(id, angles, order)</c> (<c>0x006426a0</c>): as <see cref="h_object_translation"/>, for the turn.</summary>
    private void h_object_rotation(ref Call call) {
        int id = (int)call.Arg(0);
        nint angles = (nint)call.Arg(1);
        if (!_placingObjects && !Failed && angles != 0 && OnGameThread) {
            try {
                ulong identity = Ffx.ObjectIdentity(id);
                // The order is an i16 (PhyreScene_setObjectRotation reads its low half).
                if (identity != 0) _objects.SawAngles(id, identity, *Ffx.At<Vector3>(angles), (short)call.Arg(2));
            }
            catch (Exception ex) {
                Fail("graphicObjectSetRotation", ex);
            }
        }
        call.Next();
    }

    /// <summary>
    ///     Before the game's update of a frame: every object the mod placed between ticks gets the game's own last pose
    ///     back (only while the object tree still holds the same object), so an object the game stops moving does not stay
    ///     where the mod drew it. A new map forgets everything instead.
    /// </summary>
    private void RestoreObjects() {
        if (_proof is not { Timing: true } proof) {
            RestoreObjectsCore();
            return;
        }
        long t = Stopwatch.GetTimestamp();
        RestoreObjectsCore();
        proof.AddTime(false, Stopwatch.GetTimestamp() - t, _log);
    }

    private void RestoreObjectsCore() {
        int map = Ffx.Map;
        if (map != _objectMap) {
            _objectMap = map;
            _objects.Clear();
            _objectsPlaced.Clear();
            ClearSnaps();
            return;
        }
        if (_objectsPlaced.Count == 0) return;
        _proof?.NextRestore();
        _placingObjects = true;
        try {
            foreach (int id in _objectsPlaced) {
                if (!_objects.Truth(id, out ulong identity, out ObjectPose truth)) continue;
                if (Ffx.ObjectIdentity(id) != identity) {
                    _objects.Forget(id);
                    continue;
                }
                // The matrices as they were before the place, when the object is still the one that was placed; else the game's setters.
                if (_proof is not null) {
                    RestoreProved(id, identity, truth);
                    continue;
                }
                if (!(!_snapShared && _objectSnaps.TryGetValue(id, out ObjectSnap snap) && RestoreSnap(identity, snap, truth))) WriteObject(id, truth);
            }
        }
        finally {
            _placingObjects = false;
            _objectsPlaced.Clear();
            ClearSnaps();
        }
    }

    /// <summary>
    ///     After the game's update of a frame drawn between ticks (and before <c>FFXApplication_render</c> reads the
    ///     meshes' matrices): every object that moved in its last two ticks is placed between them at the frame's alpha.
    /// </summary>
    private void PlaceObjects(FrameSettings s) {
        if (_proof is not { Timing: true } proof) {
            PlaceObjectsCore(s);
            return;
        }
        long t = Stopwatch.GetTimestamp();
        PlaceObjectsCore(s);
        proof.AddTime(true, Stopwatch.GetTimestamp() - t, _log);
    }

    private void PlaceObjectsCore(FrameSettings s) {
        if (!s.InterpolateObjects) {
            // Switched off: the history starts again when it comes back on (the game's poses stay, for the restore).
            if (_objects.Objects > 0) _objects.ClearSamples();
            return;
        }
        if (!_inFrame || _frame.Kind is not (FrameKind.Tick or FrameKind.Redraw) || _frame.Alpha >= 1 || Ffx.Map != _objectMap
            || Ffx.MovieOn || Ffx.WaitFramesByTime) return;
        _objects.Moving(_objectsMoving);
        if (_objectsMoving.Count == 0) return;
        _placingObjects = true;
        try {
            foreach (int id in _objectsMoving) {
                ulong identity = Ffx.ObjectIdentity(id);
                if (identity == 0 || !_objects.TryAt(id, identity, _frame.Alpha, out ObjectPose pose)) continue;
                // Before the first place of a frame: what the game's last pose left in the meshes (the restore puts it back by copy).
                if (_proof?.Mode != RestoreProof.Setters && !_objectsPlaced.Contains(id) && _objects.Truth(id, out ulong truthIdentity, out ObjectPose truth)
                    && truthIdentity == identity && truth.HasAngles && truth.HasPosition) TakeSnap(id, identity, truth);
                WriteObject(id, pose);
                _objectsPlaced.Add(id);
                Stats.Add(Counter.ObjectsInterpolated);
            }
        }
        finally {
            _placingObjects = false;
        }
    }

    private readonly record struct ObjectSnap(ulong Identity, int Count, int Start, ObjectPose Truth);

    private void ClearSnaps() {
        _objectSnaps.Clear();
        _snapSeen.Clear();
        _snapShared = false;
        _snapMeshes = 0;
    }

    /// <summary>The mesh count and the world matrix pointer of every mesh of the object (as the setters read them), or false when the list is not sound.</summary>
    private static bool MeshList(ulong identity, out nint meshes, out int count) {
        nint list = (nint)(uint)identity;
        meshes = 0;
        count = 0;
        if (list == 0) return false;
        uint n = Ffx.U32(list);
        meshes = Ffx.Ptr(list + 8);
        if (n == 0 || n > 4096 || meshes == 0) return false;
        count = (int)n;
        return true;
    }

    private void TakeSnap(int id, ulong identity, in ObjectPose truth) {
        if (!MeshList(identity, out nint meshes, out int count)) return;
        int start = _snapMeshes;
        if (start + count > _snapWorlds.Length) {
            int size = Math.Max(_snapWorlds.Length * 2, start + count);
            Array.Resize(ref _snapWorlds, size);
            Array.Resize(ref _snapWords, size * 12);
        }
        for (int i = 0; i < count; i++) {
            nint mesh = Ffx.Ptr(meshes + 4 * i);
            nint world = mesh == 0 ? 0 : Ffx.Ptr(mesh + 4);
            if (world == 0) return;
            _snapWorlds[start + i] = world;
            new ReadOnlySpan<uint>(Ffx.At<uint>(world), 12).CopyTo(_snapWords.AsSpan((start + i) * 12, 12));
        }
        // A world matrix that two objects share: the second snapshot would hold the first one's place, so every object goes to the setters this frame.
        for (int i = 0; i < count; i++) {
            if (_snapSeen.Contains(_snapWorlds[start + i])) _snapShared = true;
        }
        for (int i = 0; i < count; i++) _snapSeen.Add(_snapWorlds[start + i]);
        _snapMeshes = start + count;
        _objectSnaps[id] = new ObjectSnap(identity, count, start, truth);
    }

    /// <summary>Puts the saved matrices back when the object still has the same meshes at the same matrices and the game's pose is the one they were saved under; false leaves everything to the setters.</summary>
    private bool RestoreSnap(ulong identity, in ObjectSnap snap, in ObjectPose truth) {
        if (snap.Identity != identity || snap.Truth != truth || !MeshList(identity, out nint meshes, out int count) || count != snap.Count) return false;
        for (int i = 0; i < count; i++) {
            nint mesh = Ffx.Ptr(meshes + 4 * i);
            if (mesh == 0 || Ffx.Ptr(mesh + 4) != _snapWorlds[snap.Start + i]) return false;
        }
        for (int i = 0; i < count; i++) {
            _snapWords.AsSpan((snap.Start + i) * 12, 12).CopyTo(new Span<uint>(Ffx.At<uint>(_snapWorlds[snap.Start + i]), 12));
        }
        return true;
    }

    /// <summary>The test restore (<see cref="RestoreProof"/>): the copy, the setters or both from the same start, then the world words as they are after.</summary>
    private void RestoreProved(int id, ulong identity, in ObjectPose truth) {
        RestoreProof proof = _proof!;
        bool canCopy = !_snapShared && _objectSnaps.TryGetValue(id, out _);
        _objectSnaps.TryGetValue(id, out ObjectSnap snap);
        string path;
        if (proof.Mode == RestoreProof.Setters || !canCopy) {
            WriteObject(id, truth);
            path = proof.Mode == RestoreProof.Setters ? "setters" : "fallback";
        }
        else if (proof.Mode == RestoreProof.Check) {
            uint[]? placed = ReadWorlds(identity);
            if (RestoreSnap(identity, snap, truth)) {
                uint[]? afterCopy = ReadWorlds(identity);
                WriteWorlds(identity, placed);
                WriteObject(id, truth);
                uint[]? afterSetters = ReadWorlds(identity);
                proof.Compare(_frame.Kind.ToString(), id, placed, afterCopy, afterSetters, snap.Count);
                // The game goes on from the copy's matrices, as it does without the check.
                WriteWorlds(identity, afterCopy);
                path = "check";
            }
            else {
                WriteObject(id, truth);
                path = "fallback";
            }
        }
        else if (RestoreSnap(identity, snap, truth)) {
            path = "copy";
        }
        else {
            WriteObject(id, truth);
            path = "fallback";
        }
        proof.Line(_clock.Elapsed.TotalMilliseconds, _frame.Kind.ToString(), Ffx.Map, id, path, truth, proof.Tracing ? ReadWorlds(identity) : null);
        proof.Report(_log);
    }

    /// <summary>All the world matrix words of every mesh of an object, 12 each in mesh order (null when the mesh list is not sound).</summary>
    private static uint[]? ReadWorlds(ulong identity) {
        if (!MeshList(identity, out nint meshes, out int count)) return null;
        uint[] words = new uint[count * 12];
        for (int i = 0; i < count; i++) {
            nint mesh = Ffx.Ptr(meshes + 4 * i);
            nint world = mesh == 0 ? 0 : Ffx.Ptr(mesh + 4);
            if (world == 0) return null;
            new ReadOnlySpan<uint>(Ffx.At<uint>(world), 12).CopyTo(words.AsSpan(i * 12, 12));
        }
        return words;
    }

    private static void WriteWorlds(ulong identity, uint[]? words) {
        if (words is null || !MeshList(identity, out nint meshes, out int count) || count * 12 != words.Length) return;
        for (int i = 0; i < count; i++) {
            nint mesh = Ffx.Ptr(meshes + 4 * i);
            nint world = mesh == 0 ? 0 : Ffx.Ptr(mesh + 4);
            if (world == 0) return;
            words.AsSpan(i * 12, 12).CopyTo(new Span<uint>(Ffx.At<uint>(world), 12));
        }
    }

    private static StreamWriter? OpenTrace() {
        string? path = Environment.GetEnvironmentVariable("YUTA_FPS_UNLOCK_TRACE");
        if (string.IsNullOrEmpty(path)) return null;
        try {
            // A test switch: every line is written at once, so a game ended at once keeps them all.
            var w = new StreamWriter(path, append: false) { AutoFlush = true };
            w.WriteLine("ms\tkind\talpha\tticks\tmap\tid\tx\ty\tz\tm0\tm2\tplaced\tgame_x\tgame_y\tgame_z\tgame_ax\tgame_ay\tgame_az");
            return w;
        }
        catch {
            return null;
        }
    }

    /// <summary>The test trace: after the game's update and the mod's placing, each map object the game set lately with its first mesh's translation as the renderer will read it.</summary>
    private void TraceFrame() {
        try {
            TraceLines();
        }
        catch (Exception ex) {
            // A test switch never stops the mod: the trace ends.
            _log.Warn($"the trace stopped: {ex.Message}");
            try { _trace?.Dispose(); } catch { }
            _trace = null;
        }
    }

    private void TraceLines() {
        double ms = _clock.Elapsed.TotalMilliseconds;
        string head = FormattableString.Invariant($"{ms:0.000}\t{_frame.Kind}\t{_frame.Alpha:0.0000}\t{_frame.Plan.Ticks}\t{Ffx.Map}");
        bool any = false;
        foreach (int id in _objects.Ids()) {
            if (!Ffx.ObjectMeshTranslation(id, out Vector3 t, out Vector2 r)) continue;
            _objects.Truth(id, out _, out ObjectPose g);
            _trace!.WriteLine(FormattableString.Invariant($"{head}\t{id}\t{t.X:0.0000}\t{t.Y:0.0000}\t{t.Z:0.0000}\t{r.X:0.00000}\t{r.Y:0.00000}\t{(_objectsPlaced.Contains(id) ? 1 : 0)}\t{g.Position.X:0.0000}\t{g.Position.Y:0.0000}\t{g.Position.Z:0.0000}\t{g.Angles.X:0.00000}\t{g.Angles.Y:0.00000}\t{g.Angles.Z:0.00000}"));
            any = true;
        }
        if (!any) _trace!.WriteLine($"{head}\t-1\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0\t0");
    }

    /// <summary>Places an object through the game's setters: the turn first (it keeps the translation), then the position.</summary>
    private void WriteObject(int id, in ObjectPose p) {
        float* args = Game.Ptr<float>(_objectArgs);
        if (p.HasAngles) {
            *(Vector3*)args = p.Angles;
            args[3] = 0;
            Game.Call(ObjectRotation, Conv.Cdecl, (uint)id, _objectArgs, (uint)(int)p.Order);
        }
        if (p.HasPosition) {
            *(Vector3*)(args + 4) = p.Position;
            args[7] = 1;
            Game.Call(ObjectTranslation, Conv.Cdecl, (uint)id, _objectArgs + 16);
        }
    }

    private void h_draw_filter(ref Call call) {
        if (!Redraw || Failed || !_settings().HoldFades) {
            call.Next();
            return;
        }
        // Draw the fades as they are, then put their counters back: they step once per tick, not per drawn frame.
        Ffx.SaveFades(_fades);
        call.Next();
        Ffx.RestoreFades(_fades);
    }

    // ------------------------------------------------------------------ counters

    private void h_calc_rate(ref Call call) {
        // Sg_MainLoop calls it only on the way to the world update (not in the menu, a pause or a load).
        _worldSeen = true;
        call.Next();
    }

    private void h_event_jump(ref Call call) {
        Stats.Add(Counter.WorldTicks);
        _inEventJump = true;
        try {
            call.Next();
        }
        finally {
            _inEventJump = false;
        }
    }

    /// <summary>The render thread's flips: the drawn frame rate.</summary>
    private void h_present_flip(ref Call call) {
        Stats.Add(Counter.Presents);
        call.Next();
    }

    // ------------------------------------------------------------------ the camera

    /// <summary>
    ///     <c>Cam_Apply</c> hands the renderer the camera that <c>MsScreenProcess</c> just computed into
    ///     <c>g_CameraMatrix</c>, during the draw of every game update. After a tick that is the tick's camera: it goes
    ///     into the history. Then the matrices are swapped for the interpolated ones, for the renderer and for the
    ///     rest of the draw (effects, the field's view), until the next update starts (<see cref="h_main_loop"/>).
    /// </summary>
    private void h_set_world_matrix(ref Call call) {
        uint matrix = call.Arg(0);
        if (Failed || _settingCamera || !_inFrame || _frame.Kind == FrameKind.Vanilla || matrix != Ffx.CameraMatrixAddress) {
            call.Next();
            return;
        }
        try {
            FrameSettings s = _settings();
            if (_loopTicked && !_pushedThisLoop) {
                _camera.Push(Ffx.CameraMatrix, Ffx.ScreenMatrix, s.CutDistance, s.CutDegrees, _cameraSnapped && s.ScriptCameraCuts);
                _pushedThisLoop = true;
                if (_camera.Cut) CutCharacters();
            }
            if (s.Interpolate && _frame.Alpha < 1 && !Ffx.MovieOn && !Ffx.WaitFramesByTime && !Ffx.PartMatrix
                && _camera.TryAt(_frame.Alpha, out Matrix4x4 cam, out Matrix4x4 scr)
                && Same(_camera, Ffx.CameraMatrix)) {
                if (!_applied) {
                    _trueCam = Ffx.CameraMatrix;
                    _trueScr = Ffx.ScreenMatrix;
                    _applied = true;
                }
                Ffx.CameraMatrix = cam;
                Ffx.ScreenMatrix = scr;
            }
        }
        catch (Exception ex) {
            Fail("the camera", ex);
        }
        call.Next();
    }

    /// <summary>Whether <paramref name="m"/> is the history's latest camera (and not a second screen's).</summary>
    private static bool Same(CameraHistory h, in Matrix4x4 m) => h.TryLatest(out Matrix4x4 latest) && CameraInterpolator.RelativeChange(latest, m) < 1e-4;

    /// <summary>A Repeat frame: no game update, so the renderer's camera is set here, from the history.</summary>
    private void MoveCameraWithoutUpdate(double alpha) {
        if (!_camera.TryAt(alpha, out Matrix4x4 cam, out Matrix4x4 scr)) return;
        if (!_applied) {
            _trueCam = Ffx.CameraMatrix;
            _trueScr = Ffx.ScreenMatrix;
            if (!Same(_camera, _trueCam)) return;
            _applied = true;
        }
        Ffx.CameraMatrix = cam;
        Ffx.ScreenMatrix = scr;
        PushToRenderer();
    }

    private void RestoreCamera() {
        Ffx.CameraMatrix = _trueCam;
        Ffx.ScreenMatrix = _trueScr;
        _applied = false;
        // The renderer gets the true camera again from the next draw's Cam_Apply; a Repeat frame set it directly.
        if (!_inFrame) PushToRenderer();
    }

    private void PushToRenderer() {
        _settingCamera = true;
        try {
            Game.Call(SetWorldMatrix, Conv.Cdecl, Ffx.CameraMatrixAddress);
        }
        finally {
            _settingCamera = false;
        }
    }

    // ------------------------------------------------------------------ the scene's clock

    /// <summary>
    ///     The game time the scene's animations get in this app frame (<see cref="SceneClock"/>), or false: the mod is off,
    ///     the setting is off, or the call is not the one after this frame's <c>updateFFX</c> on the game thread.
    /// </summary>
    private bool SceneStep(out double step) {
        step = 0;
        if (!_sceneOn || Failed || Ffx.AppFrames != _sceneFrame || !OnGameThread) return false;
        step = _sceneStep;
        return true;
    }

    /// <summary>
    ///     <c>PhyreScene_animate</c>'s world animations: the game time, 0 while the game is paused (the world stands still;
    ///     <c>updateGlobalTime</c> stops on its own).
    /// </summary>
    private bool WorldStep(out float dt) {
        dt = 0;
        if (!SceneStep(out double step)) return false;
        dt = Ffx.PauseOn ? 0 : (float)step;
        return true;
    }

    /// <summary>
    ///     The shaders' <c>GlobalTime</c>: the game's update runs with a probe step of 1 (so it decides, as before, whether
    ///     the time runs: not paused, the free camera not holding it), then the mod writes its own value, the last one plus
    ///     the frame's game time, kept in double precision (<see cref="GlobalTimeClock"/>).
    /// </summary>
    private void h_update_global_time(ref Call call) {
        nint app = (nint)call.Arg(0);
        if (app == 0 || !SceneStep(out double step)) {
            _globalTime.Forget();
            call.Next();
            return;
        }
        float* dt = Ffx.At<float>(app + Ffx.AppStep);
        float* time = Ffx.At<float>(app + Ffx.AppGlobalTime);
        float real = *dt, held = *time;
        *dt = 1;
        try {
            call.Next();
        }
        finally {
            *dt = real;
        }
        float now = _globalTime.Next(held, *time != held, step);
        *time = now;
        *Ffx.At<float>(app + Ffx.AppSceneTime) = now;
    }

    /// <summary>The PC's texture animations (<c>TextureAnimationManager</c>: each animation's timer and frame); stdcall(dt).</summary>
    private void h_texture_animate(ref Call call) {
        if (WorldStep(out float game)) call.SetArgF(0, game);
        call.Next();
    }

    /// <summary>The characters' light flash (<c>Sg_PLightSetColor</c> from a timer it adds the step to); thiscall(self, dt).</summary>
    private void h_light_flash(ref Call call) {
        if (WorldStep(out float game)) call.SetArgF(1, game);
        call.Next();
    }

    /// <summary>The character fog's fade in or out (a timer from 0 to 1 it adds the step to); thiscall(self, dt).</summary>
    private void h_chr_fog_fade(ref Call call) {
        if (WorldStep(out float game)) call.SetArgF(1, game);
        call.Next();
    }

    /// <summary>
    ///     The radial blur (<c>graphicActivateRadialBlur</c>): its time steps 0.098 per call, whatever the step, so it ran
    ///     faster with the frame rate. Its time is set so that the call leaves it 0.098 × the frame's ticks of game time on
    ///     (<see cref="SceneClock.RadialBlurBefore"/>).
    /// </summary>
    private void h_radial_blur(ref Call call) {
        nint self = (nint)call.Arg(0);
        if (self != 0 && Ffx.U8(self + Ffx.BlurRunning) != 0 && WorldStep(out float game)) {
            float* time = Ffx.At<float>(self + Ffx.BlurTime);
            *time = SceneClock.RadialBlurBefore(*time, game);
        }
        call.Next();
    }
}
