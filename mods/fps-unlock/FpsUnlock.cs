// SPDX-License-Identifier: MIT

using FfxRust.Modding;

namespace Yuta.FfxMods.FpsUnlock;

/// <summary>
///     FPS unlock (mod <c>yuta.fps-unlock</c>): draws the game at the monitor's refresh rate, a fixed rate or uncapped
///     while the world keeps its 30 ticks a second, draws the camera, the characters and the map's moving objects
///     between ticks, and scales game time (slow motion, fast-forward) without drawing more frames
///     (docs/fps-unlock.md). Its settings are <c>settings.toml</c> (from <c>settings.default.toml</c>), read at the
///     start; <see cref="FrameSettings"/> holds the same defaults.
/// </summary>
/// <remarks>
///     The Fahrenheit version's F8 window, its corner counter and its hotkeys (Alt+F9 vsync, Ctrl+F9 and Shift+F9 the
///     time scale) wait for an overlay for mods in ffx-rust; until then the settings file is the way in.
/// </remarks>
public sealed class FpsUnlock : Mod {
    private FrameHooks? _hooks;

    public override void Load(ModContext ctx) {
        List<string> problems = [];
        foreach (string p in ctx.Settings.Problems) problems.Add(p);
        FrameSettings settings = FrameSettings.FromValues(ctx.Settings.Get, problems).Clamped();
        foreach (string p in problems) ctx.Warn($"{ModSettings.File}: {p}");
        _hooks = new FrameHooks(ctx, () => settings);
        if (!_hooks.Install(ctx)) ctx.Error("not every hook went in; the frame timing may be wrong. Turn the mod off in mods.toml (disabled = [\"yuta.fps-unlock\"]).");
        ctx.Log($"{(settings.Enabled ? "on" : "off")}, target {settings.Target}{(settings.Target == FpsTarget.Fixed ? $" {settings.FixedFps}" : "")}, vsync {settings.Vsync}, "
            + $"time scale ×{settings.TimeScale}, frames between ticks {settings.DrawOnly}, interpolation {(settings.Interpolate ? "on" : "off")} ({ctx.Settings.Path})");
    }
}
