// SPDX-License-Identifier: MIT

using System.Diagnostics;
using System.Globalization;
using System.Threading;
using FfxRust.Modding;

namespace Yuta.FfxMods.FpsUnlock;

/// <summary>
///     FPS unlock (mod <c>yuta.fps-unlock</c>): draws the game at the monitor's refresh rate, a fixed rate or uncapped
///     while the world keeps its 30 ticks a second, draws the camera, the characters and the map's moving objects
///     between ticks, and scales game time (slow motion, fast-forward) without drawing more frames
///     (docs/fps-unlock.md). Its settings are <c>settings.toml</c> (from <c>settings.default.toml</c>), read at the
///     start and live from the mod window (F8, <see cref="ModContext.SettingsChanged" />); <see cref="FrameSettings" />
///     holds the same defaults.
/// </summary>
/// <remarks>
///     Every drawn frame (<see cref="ModContext.Frame" />, the render thread) it reads its hotkeys (Alt+F9 vsync,
///     Ctrl+F9 and Shift+F9 the fast and slow scales, Ctrl+Shift+F9 ×1, Ctrl+PgUp/PgDn the scale's steps), saves what
///     they changed half a second after the last change (a fast-forward scale only once the game ran at it for a few
///     seconds, <see cref="ScaleGuard" />), and draws its fps counter in the top-right corner (<c>overlay</c>).
/// </remarks>
public sealed class FpsUnlock : Mod {
    private FrameHooks? _hooks;
    private ModContext _ctx = null!;
    private FrameSettings _settings = new();
    private readonly Stopwatch _clock = Stopwatch.StartNew();
    private double _saveAt = double.NaN;
    /// <summary>What settings.toml holds now (as far as this mod wrote or read it).</summary>
    private Dictionary<string, string> _saved = [];
    private double _savedScale = 1;
    private bool _scaleShort;
    private bool _counterShown;
    private CounterKey _counterKey;
    private OverlayLine[]? _counterLines;
    private double _nextLive;

    private FrameSettings Settings => Volatile.Read(ref _settings);

    public override void Load(ModContext ctx) {
        _ctx = ctx;
        List<string> problems = [];
        foreach (string p in ctx.Settings.Problems) problems.Add(p);
        FrameSettings settings = FrameSettings.FromValues(ctx.Settings.Get, problems).Clamped();
        foreach (string p in problems) ctx.Warn($"{ModSettings.File}: {p}");
        Volatile.Write(ref _settings, settings);
        _saved = settings.ToValues().ToDictionary(kv => kv.Key, kv => kv.Value);
        _savedScale = settings.TimeScale;
        _hooks = new FrameHooks(ctx, () => Settings);
        if (!_hooks.Install(ctx)) ctx.Error("not every hook went in; the frame timing may be wrong. Turn the mod off in mods.toml (disabled = [\"yuta.fps-unlock\"]).");
        ctx.SettingsChanged += OnSettingsChanged;
        ctx.Frame += OnFrame;
        ctx.Log($"{(settings.Enabled ? "on" : "off")}, target {settings.Target}{(settings.Target == FpsTarget.Fixed ? $" {settings.FixedFps}" : "")}, vsync {settings.Vsync}, "
            + $"time scale ×{settings.TimeScale}, frames between ticks {settings.DrawOnly}, interpolation {(settings.Interpolate ? "on" : "off")} ({ctx.Settings.Path})");
    }

    /// <summary>The mod window changed settings: they apply at once; ffx-rust saves them.</summary>
    private void OnSettingsChanged(SettingsChange change) {
        FrameSettings next = FrameSettings.FromValues(_ctx.Settings.Get).Clamped();
        Volatile.Write(ref _settings, next);
        // the window writes what it changed into settings.toml itself
        foreach ((string key, string value) in next.ToValues()) {
            if (change.Has(key)) _saved[key] = value;
        }
        if (change.Has("frames.speed.time_scale")) {
            _savedScale = next.TimeScale;
            _scaleShort = false;
        }
    }

    /// <summary>Swaps in settings the hotkeys changed; the mod window shows them, the file gets them half a second after the last change.</summary>
    private void Set(FrameSettings next) {
        next = next.Clamped();
        FrameSettings before = Settings;
        Volatile.Write(ref _settings, next);
        Dictionary<string, string> old = before.ToValues().ToDictionary(kv => kv.Key, kv => kv.Value);
        List<KeyValuePair<string, string>> shown = [];
        foreach ((string key, string value) in next.ToValues()) {
            if (old[key] != value) shown.Add(new(key, value));
        }
        _ctx.Settings.Show(shown);
        _saveAt = _clock.Elapsed.TotalSeconds + 0.5;
    }

    private void OnFrame() {
        Hotkeys();
        SaveWhenDue();
        if (_hooks is { LogsStats: false }) _hooks.Stats.Sample(_clock.Elapsed.TotalSeconds);
        DrawCounter(Settings);
        // the window's live numbers twice a second: a part of the window that changes is drawn again
        if (ModOverlay.WindowOpen && _clock.Elapsed.TotalSeconds >= _nextLive) {
            _nextLive = _clock.Elapsed.TotalSeconds + 0.5;
            DrawLive(Settings);
        }
    }

    private void Hotkeys() {
        FrameSettings s = Settings;
        if (Keys.Pressed(Key.F9, KeyMods.Ctrl | KeyMods.Shift)) Set(s with { TimeScale = 1 });
        else if (Keys.Pressed(Key.F9, KeyMods.Ctrl)) Set(s with { TimeScale = TimeScaleSteps.Toggle(s.TimeScale, s.FastScale) });
        else if (Keys.Pressed(Key.F9, KeyMods.Shift)) Set(s with { TimeScale = TimeScaleSteps.Toggle(s.TimeScale, s.SlowScale) });
        else if (Keys.Pressed(Key.F9, KeyMods.Alt)) Set(s with { Vsync = s.Vsync == VsyncMode.On ? VsyncMode.Off : VsyncMode.On });
        if (Keys.Pressed(Key.PageUp, KeyMods.Ctrl, repeat: true)) Set(Settings with { TimeScale = TimeScaleSteps.Up(Settings.TimeScale) });
        if (Keys.Pressed(Key.PageDown, KeyMods.Ctrl, repeat: true)) Set(Settings with { TimeScale = TimeScaleSteps.Down(Settings.TimeScale) });
    }

    private void SaveWhenDue() {
        // A scale saved lower than asked (not yet checked) is saved again once the game has run at it.
        if (double.IsNaN(_saveAt) && _scaleShort && _hooks is not null && _hooks.Guard.Persisted(Settings.TimeScale) > _savedScale) _saveAt = 0;
        if (double.IsNaN(_saveAt) || _clock.Elapsed.TotalSeconds < _saveAt) return;
        _saveAt = double.NaN;
        Save(Settings);
    }

    /// <summary>
    ///     Writes the settings the hotkeys changed into settings.toml. A fast-forward scale goes in only once the game has
    ///     run at it for a few seconds (<see cref="ScaleGuard.Persisted" />): one that crashes the game is never saved, so
    ///     it cannot crash the next start-up.
    /// </summary>
    private void Save(FrameSettings s) {
        double scale = _hooks?.Guard.Persisted(s.TimeScale) ?? s.TimeScale;
        _savedScale = scale;
        _scaleShort = scale < s.TimeScale;
        s = s with { TimeScale = scale };
        List<KeyValuePair<string, string>> changed = [];
        foreach ((string key, string value) in s.ToValues()) {
            if (_saved.TryGetValue(key, out string? old) && old == value) continue;
            changed.Add(new(key, FrameSettings.TomlLiteral(key, value)));
        }
        if (changed.Count == 0) return;
        try {
            _ctx.Settings.Write(changed);
            foreach ((string key, string value) in s.ToValues()) _saved[key] = value;
        }
        catch (Exception e) when (e is IOException or UnauthorizedAccessException) {
            _ctx.Error($"cannot save the settings into {_ctx.Settings.Path}: {e.Message}");
        }
    }

    /// <summary>The corner counter: what to look at while trying settings, without opening the window.</summary>
    private void DrawCounter(FrameSettings s) {
        FrameHooks? h = _hooks;
        if (!s.ShowOverlay || h is null) {
            if (_counterShown) _ctx.Overlay.Hide("counter");
            _counterShown = false;
            return;
        }
        FrameStats st = h.Stats;
        double? reached = s.Enabled && s.TimeScale <= h.Guard.Limit ? Reached(h) : null;
        // The texts change when a rate window closes or a setting does, not every drawn frame: the lines are built then.
        var key = new CounterKey(st.Rate(Counter.Presents), st.Rate(Counter.WorldTicks), s.Vsync, h.LastScale, s.Enabled, h.Guard.Limit, s.TimeScale, reached);
        if (_counterLines is null || key != _counterKey) {
            _counterKey = key;
            _counterLines = BuildCounter(key);
        }
        _ctx.Overlay.Show("counter", Corner.TopRight, _counterLines);
        _counterShown = true;
    }

    /// <summary>What the corner counter shows: when none of it changed, the lines built last time are shown again.</summary>
    private readonly record struct CounterKey(double Fps, double Ticks, VsyncMode Vsync, float Scale, bool Enabled, double Limit, double TimeScale, double? Reached);

    private static OverlayLine[] BuildCounter(in CounterKey k) {
        string vsync = k.Vsync switch { VsyncMode.On => "on", VsyncMode.Off => "off", _ => "game" };
        CultureInfo c = CultureInfo.InvariantCulture;
        List<OverlayLine> lines = [
            new(string.Format(c, "{0:0} fps   {1:0.0} ticks/s", k.Fps, k.Ticks)),
            new(string.Format(c, "vsync {0} (Alt+F9)   ×{1:0.##}{2}", vsync, k.Scale, k.Enabled ? "" : "   mod off"), OverlayLine.Grey),
        ];
        if (k.Enabled && k.TimeScale > k.Limit) lines.Add(new(string.Format(c, "starting up: ×{0:0.#} of ×{1:0.##}", k.Limit, k.TimeScale), OverlayLine.Grey));
        else if (k.Reached is double r) lines.Add(new(string.Format(c, "reached ×{0:0.#} of ×{1:0.##} (CPU)", r, k.Scale), OverlayLine.Yellow));
        lines.Add(new("F8 settings", OverlayLine.Grey));
        return [.. lines];
    }

    /// <summary>The live numbers in the mod's part of the mod window (the Fahrenheit version's "Live" part).</summary>
    private void DrawLive(FrameSettings s) {
        FrameHooks? h = _hooks;
        if (h is null) return;
        FrameStats st = h.Stats;
        CultureInfo c = CultureInfo.InvariantCulture;
        string F(string format, params object?[] args) => string.Format(c, format, args);
        List<OverlayLine> lines = [
            new(F("Drawn: {0:0.0} fps (monitor {1} Hz)", st.Rate(Counter.Presents), h.MonitorHz)),
            new(F("World ticks: {0:0.0}/s (planned {1:0.0}/s; ×1 reads about 30)", st.Rate(Counter.WorldTicks), st.Rate(Counter.PlannedTicks))),
            new(F("Frames with ticks {0:0.0}/s, redrawn {1:0.0}/s, repeated {2:0.0}/s", st.Rate(Counter.TickFrames), st.Rate(Counter.RedrawFrames), st.Rate(Counter.RepeatFrames))),
            new(F("Scale now: ×{0:0.##}, ticks last frame {1}; a tick costs {2:0.00} ms, the frame's budget fits {3}", h.LastScale, h.LastTicks, h.TickMs, h.BudgetTicks)),
            new(F("Between ticks: characters {0:0}/s, cloth {1:0}/s, map objects {2:0}/s, effects replayed {3:0}/s",
                st.Rate(Counter.CharactersInterpolated), st.Rate(Counter.ClothInterpolated), st.Rate(Counter.ObjectsInterpolated), st.Rate(Counter.EffectReplays))),
            new(F("settings.toml keeps ×{0:0.##} (a faster scale after {1:0} s at it)", h.Guard.Persisted(s.TimeScale), ScaleGuard.CheckSeconds), OverlayLine.Grey),
            new("Hotkeys: Ctrl+F9 fast / ×1, Shift+F9 slow / ×1, Ctrl+Shift+F9 ×1, Ctrl+PgUp/PgDn step, Alt+F9 vsync on/off", OverlayLine.Grey),
        ];
        if (h.ExcludedReason is { } why) lines.Add(new(F("Time scale held at ×1: {0}", why), OverlayLine.Yellow));
        if (Reached(h) is double r) lines.Add(new(F("Reached ×{0:0.#} of ×{1:0.##}: the CPU cannot run more ticks within the budget (Advanced).", r, h.LastScale), OverlayLine.Yellow));
        if (h.Failed) lines.Add(new(h.Status, OverlayLine.Red));
        _ctx.Overlay.ShowInWindow([.. lines]);
    }

    /// <summary>The scale the game reached over the last second, when ticks were dropped and it is short of the asked one; else null.</summary>
    private static double? Reached(FrameHooks h) {
        FrameStats st = h.Stats;
        double asked = h.LastScale;
        double r = ReachedSpeed.Of(asked, st.Rate(Counter.PlannedTicks), st.Rate(Counter.DroppedTicks));
        return ReachedSpeed.Short(asked, r) ? r : null;
    }
}
