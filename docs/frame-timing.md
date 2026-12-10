# Frame timing: what is fixed-step, what is per-frame

RE of the original `FFX.exe` (2026-12-10), scoped to what `yuta.fps-unlock` (docs/fps-unlock.md,
on by default) leaves at 30 Hz, plus the opt-in movie pacing (`improve.movie_pacing`, row F3 of
docs/improvements.md). No second frame-rate unlock was built: the shipped mod already does it.

## The original's loop

| What | Where | Behavior |
|---|---|---|
| Limiter | `Game_Main` `0x0062ee50`, loop `0x0062f2a0..0x0062f3c8` | `t = Phyre_PTimerWin32_GetTime() - g_AppStartTime (0x00c90278)`; interval = `g_FrameVsyncs (0x00c30e88)` x 1/59.94 s (`0x00b412d8`); `over = (t - g_FrameLimiterLast (0x00cc9d00)) - interval`, capped at one interval. `over >= 0`: `g_FrameLimiterLast = t - over` (the overshoot is kept, so no drift), then `App_Frame` (`0x0062e340`). Else `Sleep(trunc(-over x 1000))` (`call [Sleep]` `0x0062f3bb`, truncated to whole ms). |
| Vsyncs a frame | `PWindowWin32Base_SetFlipVSyncInterval` `0x00625090` (clamps 1..2, default 2) via `graphicSetFlipVsnc` `0x006430e0` | 2 vsyncs = 33.4 ms = the 30 Hz tick |
| Update | `FFXApplication_animate` `0x0042f520` -> `updateFFX` `0x00822840` | `do { input; Sg_MainLoop } while (g_VoiceHold)`: one `Sg_MainLoop` per tick |
| Tick count | `Sg_FrameSync` `0x00821e80`, carries `g_FrameSyncCarry 0x012fb7f8` and `g_FrameSyncTickCarry 0x012fb7fc` (f32 seconds) | `due = (carry + dt) x 60` (`dt` capped 0.3 s). `due < 2` or `Sg_CanSpeedUp` (`0x0081fd30`) false: one tick, carries 0. Else `ticks = ftol((tickCarry + dt) x 30)`, the fraction goes back into the carries. So the world is 30 ticks a second, and only the speed-up booster (dt scaled by `SpdCtrl_ScaleElapsedTime` `0x006f7340`) runs several ticks in a frame (render skipped through `g_GraphicSkipFrame`). A frame faster than 30 Hz is still one tick: 60 fps without the mod is 2x speed. |
| Sync clock | `Sg_FrameSync`, `g_SyncOn 0x012fb8a0`, `graphicGetTimeInMicroseconds` `0x00641420` | Voice-synced scenes: ticks step while the microsecond clock is behind the sync data; the loop spins (`10000`-count busy loop) while it is 0.1 ms or more ahead. The only real-time-locked logic. |
| Present | `Renderer_PresentFlip` `0x00593760` | sync interval 1 when the renderer byte `+0x131c` is not 0 |
| Timer imports | `QueryPerformanceCounter/Frequency`, `timeGetTime`, `timeBeginPeriod` (strings in the exe); `Sleep` call sites `0x0040b9c4`, `0x0042fe29`, `0x00430036`, `0x0062f3bb`, `0x006f2a46`, `0x006f2d12`, `0x006f2d26` | the limiter is the only frame-paced `Sleep` |

ffx-rust's `Game_Main` port (`crt_start.rs`, `clock::limiter`) keeps the same rule and takes an
interval from a mod (`Clock::set_frame_interval`, `set_vsync`). On the virtual clock the limiter's
sleep moves the clock to the frame's time exactly, so replays are independent of host speed.

## Fixed-step versus per-frame

Fixed-step (30 Hz, counts ticks): `WaitFrames` and the poll natives, motions (`SG_UpdateMotion`),
moves and turns (`Atel_MoveUpdate`), the camera (`MsCameraProcess`), battle (`MsBattleProcess`),
the field (`Yn_FieldProc_0091a8c0`), message windows, effects' update half, the `Sg_AnimValF`
eases. Per-frame, one per `Sg_MainLoop`: `Ch_CalcMiddle`, the field animation (`Yi`), the v-blank
counters (+2), `Sg_MainCalcRate`. Real time: FMOD, the loader thread, loading (world update halts
in `Sg_IsSceneLoading` `0x0081fcd0`), voice-synced scenes, input word (built once per drawn frame,
hold repeat 0.2333 s then 0.1 s), movies, the Iggy (Flash) menus.

## What the unlock leaves at 30 Hz (from docs/fps-unlock.md, "Limits" and "Frames and real time")

1. **Movies.** One decoded frame per update (`updateTexture`), 29.97 fps content on a 30.0 Hz tick:
   the picture steps with the update, the mod repeats rather than redraws (`graphicVideoUpdate`
   `0x00645df0`), and the sound is an FMOD stream with no A/V clock. Movies with a camera
   (`movie_have_camera` `0x0076efc0`: 0x20, 0x2e, 0x46, 0x48) count the movie's own frames in
   `g_WaitFramesByTime` waits. The booster and the time scale refuse them (`Sg_CanSpeedUp`).
2. **Iggy (Flash) PC menus**: their own 30 fps, per `Sg_MainLoop`. A menu is drawn at the screen rate
   but animates at 30 Hz; only the main menu was seen at 60 fps (docs/fps-unlock.md line 1100).
3. **Effects, 2D layers, blob shadows**: game speed, each shows its last tick's shape between ticks.
   Camera-facing particles can trail the interpolated camera by up to one tick.
4. **Characters drawn by other paths** (a magic file's situation pass, effect character draws), and
   map surfaces animated by flip-book UVs, jumping morph weights or anything but
   `graphicObjectSetTranslation/Rotation`.
5. **Hard cuts the game does not mark**, under the mod's thresholds (100 units, 45 degrees, 3x last
   step): drawn as one quick move (a slide at x0.1).
6. **Known side effect of the default**: with `frames.interpolate.objects` or `.morphs` on, the morph
   slots hold the between-tick value from a frame's end to the next update; the game's state at each
   update is identical (measured), the drawn sway differs by design.
7. **Fast-forward costs CPU** (every tick is simulated: about x12 to x15 in a heavy scene).
8. **Sync-clock scenes** keep real-time pace; their ticks come in bursts, so interpolation sees an
   uneven step.
9. **Collision and animation**: the world's collision, AI and animation run only on ticks, so
   nothing physical changes with the frame rate; the visible differences are the drawn-between-ticks
   ones above. No collision difference was found in the docs or in this RE.

## Movies (row F3)

The tick is 33.37 ms (2 x 1/59.94) and a movie frame 33.37 ms: tick and frame rate agree, so on a
60 Hz screen each frame is 2 refreshes. On 120 Hz it is 4, on 144 Hz 4.8: no even split exists; the
best is 4 or 5 refreshes in a repeating pattern with no drift, which `movie_pacing.rs` computes
(`refreshes_for_frame`, tested: counts differ by at most 1, total exact over 30,000 frames). With
the mod the movie frames are shown by the limiter's tick, whose jitter (the limiter `Sleep`
truncates to whole ms, then rechecks) lands a frame on a refresh early or late, so on 144 Hz the
4/5 pattern is not the one shown. Setting: `FFX_MOVIE_PACING=1` or `MoviePacing=1` in
`GameSetting.ini` (`movie_pacing::enabled`; env wins). Off by default.

**Plan, not done**: (a) in the present path, while a movie is playing, hold the new frame until
the refresh where `frame_at(audio_clock)` changes (audio clock: the FMOD stream position, via the
host's FMOD port), re-presenting the last picture on the others; (b) pace the update that feeds
`updateTexture` with the same schedule so the decoder's queue (30 frames) does not drift from the
sound; (c) check on a 144 Hz screen with `pacing start` flip intervals: expect 4/5 only. The
pure schedule and the setting are landed; the wiring needs the present path (async_backend) and
is not in this branch.

## Frame-time numbers

Not measured with the unlock on: a real-clock window run needs the .NET mod, a real swapchain and
the harness's `pacing start` (docs/host.md "Frame pacing"), which did not fit this task's budget.
The one recorded real-clock number is `fps-probe` without the mod (docs/host.md): 30.0
updates/s in a field and in a battle. The original limiter's own jitter source is the whole-ms
`Sleep` at `0x0062f3bb`; a sleep-then-spin replacement (not built, since the mod owns the limiter
interval) would remove it. Default path: this branch changes no code that runs with the setting
unset (a new module and a `pub mod` line only).
