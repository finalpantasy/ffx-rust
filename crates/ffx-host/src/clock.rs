//! The virtual clock and the frame boundary (docs/host.md, "The clock"):
//! the rules the hook's harness applies with `FFX_HARNESS_FAST=1`,
//! `FFX_HARNESS_VIRTUAL_CLOCK=1` and lockstep (docs/harness.md, "Frames and
//! threads", "Load pacing", "Sound in lockstep"), here always on, so a run
//! advances the same way whatever the host's speed.
//!
//! - **The clock.** Game time is [`VIRTUAL_START`] plus the time skipped,
//!   never the host's: `Phyre_PTimerWin32_GetTime` (`0x0042fd80`) returns
//!   it, `QueryPerformanceCounter` counts it at 10 MHz, `GetTickCount`,
//!   `GetTickCount64` and `timeGetTime` in ms. Only two sleeps move it: the
//!   frame limiter's `Sleep` (`Game_Main`'s `call [Sleep]` at
//!   `0x0062f3bb`) steps to the next frame's time exactly, and the
//!   start-up loop's `SleepThreadInMillisecond(33)` (`0x0066b345`, the
//!   logos) by its milliseconds. Every other sleep sleeps for real
//!   (other threads go on) and leaves the clock alone.
//! - **The boundary.** `FFXApplication_animate` (`0x0042f520`, the update)
//!   is wrapped: its entry is frame boundary `n` (`n` updates done). There
//!   the replay script runs ([`crate::replay`]), the asset loader gets its
//!   turn, the PS2 vsync handler runs once per vsync of game time, and the
//!   `FmodManager` thread gets its tick; then the update runs.
//! - **The vsync thread** (`createVsyncEmuThread` `0x00679e60`) is not
//!   started: its handler runs at the boundary instead.
//! - **Reads** (`FileSys_SubmitRead` `0x0061c220`) run on the calling
//!   thread at once, as on the virtual clock in the hook.
//! - **The loader's turn** (`crate::clock::loader_wait`): the asset loader
//!   (`AsyncLoadManager_threadMain_00691360`) takes the render lock
//!   (`0x00c94ee4`) only in its turn, which the boundary gives while its
//!   request lists are not empty and waits out; the render thread's next
//!   take of the lock waits meanwhile. While an update runs the loader
//!   waits, unless the main thread waits for it there: inside
//!   `CdReadSync_0076c490`'s blocking read loop (the map loads, the game
//!   over's title load) or in a `Sleep`, and the loader has waited 100 ms
//!   in that update; then it stays free until the update ends. That is the
//!   hook's stall rule, which frees it there in the original (a native
//!   update stalls only while it waits); emulated work, however long,
//!   frees nothing. A guard
//!   ([`STALL`]) frees it after that much host time of one update, with a
//!   note, in case the main thread waits for it somewhere else.
//! - **FMOD's turn**: `FmodManager_tick` (`0x006fa700`) runs once per
//!   boundary, when the main thread gives the turn, and serves the
//!   synchronous commands the main thread waits for in between.
//! - **The opening logos** (`OpeningScreen.swf`) end at their first
//!   frame, as in fast mode: the flip clears `g_PhyreSceneOpeningPlaying`
//!   (`0x00ccb9c2`).
//! - **Input**: `Input_KeyHeld` (`0x00629d50`) is wrapped so the buttons
//!   the script holds read as their first keyboard binding.
//! - **The harness** ([`crate::harness`]): its jobs, trace and lockstep
//!   hold run at the boundary (after the replay script's turn), its
//!   `callnext` calls just before the update, and the render thread's flip
//!   waits there in lockstep; its wrappers (flip labels, file opens, the
//!   seed) register with these.

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use ffx_bridge::Mem as _;

use crate::exec::Exec;
use crate::table::{Args, Conv, Entry, Port, Ret, Table};

/// The clock's ports: on the executor.
type HostPort = fn(&mut Exec, &Args) -> Ret;

/// Where the virtual clock starts, in seconds: the hook's (2^20 s).
pub const VIRTUAL_START: f64 = 1_048_576.0;
/// One frame of the limiter at two vsyncs a frame.
pub const FRAME: f64 = 2.0 * 0.016_683_333_333_333_335;
/// An update that runs this long (host time) frees the loader inside it
/// even when the main thread is not seen waiting (a guard against a wait
/// the rule doesn't know: noted; the emulated game over takes about 50 s).
const STALL: Duration = Duration::from_secs(600);
/// How long the loader waits inside an update in which the main thread
/// waits for it (a read loop, a `Sleep`) before it goes on: the hook's
/// stall rule (`loader_turn.rs`, 100 ms). Freeing it at once let it load
/// in every read loop, short ones too, as far as host time allowed, so a
/// map load's length in updates varied from run to run and from the
/// original's (story tour part d, 2026-12-08).
const MAIN_WAIT_STALL: Duration = Duration::from_millis(100);
/// `CdReadSync_0076c490` (cdecl(mode)): any mode but 1 runs the read loop
/// that waits for the reads (`MovieCdReadTaskLoop_0076e660`).
const CD_READ_SYNC: u32 = 0x0076_c490;
/// [`STALL`], or `FFX_HOST_LOADER_STALL_MS` (a diagnostic: a long one
/// shows what waits on the loader inside a long update).
fn stall() -> Duration {
    static MS: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    MS.get_or_init(|| {
        std::env::var("FFX_HOST_LOADER_STALL_MS")
            .ok()
            .and_then(|v| v.parse().ok())
    })
    .map_or(STALL, Duration::from_millis)
}

/// How long a turn is waited for before the boundary gives up.
const PATIENCE: Duration = Duration::from_secs(120);
/// How long the boundary waits for the render thread to let the lock go.
const LOCK_PATIENCE: Duration = Duration::from_secs(20);

/// `createVsyncEmuThread`, `endVsyncEmuThread`, `VsyncEmu_Wake`.
const VSYNC_START: u32 = 0x0067_9e60;
const VSYNC_END: u32 = 0x0067_9f20;
const VSYNC_WAKE: u32 = 0x0067_9f80;
/// `Game_Main`'s limiter `call [Sleep]` returns here.
const LIMITER_RETURN: u32 = 0x0062_f3c1;
/// `PhyreScene_renderOpeningScreen`'s `call SleepThreadInMillisecond`
/// returns here.
const BOOT_SLEEP_RETURN: u32 = 0x0066_b34a;
/// `g_AppStartTime`, `g_FrameLimiterLast` (`f64`), the limiter's vsyncs a
/// frame (`u32`).
const APP_START_TIME: u32 = 0x00c9_0278;
const FRAME_LIMITER_LAST: u32 = 0x00cc_9d00;
const FRAME_VSYNCS: u32 = 0x00c3_0e88;
/// The renderer's vsync byte: `Renderer_PresentFlip` presents with sync
/// interval 1 when it is not 0.
const RENDERER_VSYNC: u32 = 0x131c;
/// `g_PhyreSceneOpeningPlaying`.
const OPENING_PLAYING: u32 = 0x00cc_b9c2;
/// The render lock and its owner word.
const RENDER_LOCK: u32 = 0x00c9_4ee4;
const RENDER_LOCK_OWNER: u32 = RENDER_LOCK + 0x10;
/// `g_AsyncLoadManager`.
const ASYNC_LOAD_MANAGER: u32 = 0x00cc_c88c;
/// `g_FmodCommandHandlers`: 70 cdecl `handler(FfxFmod*, u32 args[4])`.
const FMOD_HANDLERS: u32 = 0x00c3_a368;
/// The game's input object: `+0x9c` counts the (binding, pad bit) pairs
/// at `*(+0xa4)`.
const INPUT: u32 = 0x00cc_b170;

/// Host time spent in one kind of call: count, total and longest (ns).
#[derive(Debug, Default)]
struct Timing {
    count: AtomicU64,
    total: AtomicU64,
    max: AtomicU64,
}

impl Timing {
    fn add(&self, d: Duration) {
        let ns = u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
        self.count.fetch_add(1, Ordering::Relaxed);
        self.total.fetch_add(ns, Ordering::Relaxed);
        self.max.fetch_max(ns, Ordering::Relaxed);
    }

    fn take(&self) -> (u64, f64, f64) {
        let n = self.count.swap(0, Ordering::Relaxed);
        let total = self.total.swap(0, Ordering::Relaxed);
        let max = self.max.swap(0, Ordering::Relaxed);
        #[allow(clippy::cast_precision_loss)] // ns totals far below 2^52
        let avg = if n == 0 {
            0.0
        } else {
            total as f64 / n as f64 / 1e6
        };
        #[allow(clippy::cast_precision_loss)]
        let max = max as f64 / 1e6;
        (n, avg, max)
    }
}

/// What the clock and the boundary share across the game's threads.
#[derive(Debug, Default)]
pub struct Clock {
    /// Seconds skipped (`f64` bits).
    skipped: AtomicU64,
    /// Frame boundaries entered (updates begun).
    frame: AtomicU32,
    /// The main thread is at a boundary (between two updates).
    at_boundary: AtomicBool,
    /// Lockstep: from the main loop's first boundary on (before it, the
    /// start-up loop's loads run free, as before the replays' `lockstep
    /// on`).
    lockstep: AtomicBool,
    /// The main thread sleeps (inside an update).
    main_sleeping: AtomicBool,
    /// The main thread is inside `CdReadSync`'s read loop (depth).
    main_reading: AtomicU32,
    /// The last update a loader free was noted in (+1; 0 none).
    freed_noted: AtomicU32,
    /// When the running update started (host time), for [`STALL`].
    update_started: Mutex<Option<Instant>>,
    /// The vsync handler and the vsyncs run so far.
    vsync: AtomicU32,
    vsync_ticks: AtomicU64,
    /// The render and loader threads.
    render: AtomicU32,
    loader: AtomicU32,
    /// The loader's turn, and the render thread waiting for its end.
    turn: AtomicBool,
    render_waiting: AtomicBool,
    loader_turns: AtomicU32,
    loader_freed: AtomicU32,
    /// `g_FmodManager`, the FMOD turns asked and done.
    fmod: AtomicU32,
    fmod_on: AtomicBool,
    fmod_asked: AtomicU64,
    fmod_done: AtomicU64,
    /// FMOD turns the boundary gave up waiting for (the marks' `late`).
    fmod_late: AtomicU32,
    /// PS2 buttons the script holds.
    pub buttons: AtomicU32,
    /// Fast gate for the replay's raw keyboard state. Stays on after release
    /// until the script ends so a lost device can report the all-up state.
    pub replay_keys: AtomicBool,
    /// Flips run, and the update each shows (the main thread's frame when
    /// the render thread ran it).
    flips: AtomicU32,
    /// The application object `FFXApplication_animate` runs on.
    pub app: AtomicU32,
    /// The replay script (`--replay`).
    pub script: Mutex<Option<crate::replay::Script>>,
    /// The real clock ([`Clock::set_real`]): game time follows the
    /// host's from its start on, as in the original, times the speed
    /// ([`Clock::set_speed`]).
    real: AtomicBool,
    real_time: Mutex<RealTime>,
    /// The opening logos end on their first frame on the real clock too
    /// ([`Clock::set_skip_opening`]).
    skip_opening: AtomicBool,
    /// Host time inside the updates and inside the flips
    /// ([`Clock::timing`]).
    update_time: Timing,
    flip_time: Timing,
    pub(crate) pacing: crate::pacing::Pacing,
    /// Host time the main thread spends blocked in waits (events,
    /// semaphores, mutexes, critical sections) and in `Sleep`s, and the
    /// render thread in either ([`Clock::waited`]), since `timing_from`.
    main_wait: Timing,
    main_sleep: Timing,
    render_wait: Timing,
    timing_from: Mutex<Option<Instant>>,
    wake: Mutex<()>,
    changed: Condvar,
    /// The frame limiter's interval a mod set ([`Clock::set_frame_interval`];
    /// `f64` bits, used while `interval_set`).
    interval: AtomicU64,
    interval_set: AtomicBool,
    /// The present's vsync a mod set ([`Clock::set_vsync`]): 0 the game's,
    /// 1 on, 2 off.
    present_vsync: AtomicU8,
}

/// The real clock's time: the host's since `at`, times `speed`, after
/// `base` seconds of it (re-anchored at every change of the speed, so game
/// time never jumps).
#[derive(Debug, Clone, Copy)]
struct RealTime {
    at: Option<Instant>,
    base: f64,
    speed: f64,
}

impl Default for RealTime {
    fn default() -> Self {
        Self {
            at: None,
            base: 0.0,
            speed: 1.0,
        }
    }
}

impl RealTime {
    fn now(&self) -> f64 {
        self.base
            + self
                .at
                .map_or(0.0, |t| t.elapsed().as_secs_f64() * self.speed)
    }
}

/// The game speeds [`Clock::set_speed`] takes.
pub const SPEEDS: std::ops::RangeInclusive<f64> = 0.25..=8.0;

impl Clock {
    /// The game time now, in seconds: [`VIRTUAL_START`] plus the time
    /// skipped, plus on the real clock the host's time since it started
    /// (times the speed, [`Clock::set_speed`]).
    #[must_use]
    pub fn now(&self) -> f64 {
        let skipped = f64::from_bits(self.skipped.load(Ordering::Acquire));
        let real = if self.is_real() {
            self.real_time.lock().map_or(0.0, |r| r.now())
        } else {
            0.0
        };
        VIRTUAL_START + skipped + real
    }

    /// Runs the game on the real clock (before the boot; `ffx-rust`
    /// outside the harness's fast mode, `docs/host.md` "The clock"): game
    /// time is the host's, every `Sleep` sleeps for real, and the game's
    /// threads (vsync, FMOD, the loader) run free as in the original. No
    /// lockstep, no turns, the opening logos play (unless
    /// [`Clock::set_skip_opening`]).
    pub fn set_real(&self, real: bool) {
        if real && let Ok(mut r) = self.real_time.lock() {
            r.at.get_or_insert_with(Instant::now);
        }
        self.real.store(real, Ordering::Release);
    }

    /// The game's speed on the real clock, for debugging (`docs/host.md`
    /// "The clock", "Game speed"): game time runs `speed` times as fast as
    /// the host's from now on (clamped to [`SPEEDS`]; not a number: 1),
    /// and the frame limiter's sleep is shortened (or lengthened) as much,
    /// so the game's updates come `speed` times as often while the host
    /// keeps up. Any thread, any time; game time goes on from where it is.
    /// The virtual clock (the tests', the replays', lockstep) has no speed:
    /// it runs as fast as the host goes and ignores this.
    pub fn set_speed(&self, speed: f64) {
        let speed = if speed.is_nan() {
            1.0
        } else {
            speed.clamp(*SPEEDS.start(), *SPEEDS.end())
        };
        if let Ok(mut r) = self.real_time.lock() {
            let now = Instant::now();
            if let Some(at) = r.at {
                r.base += now.duration_since(at).as_secs_f64() * r.speed;
                r.at = Some(now);
            }
            r.speed = speed;
        }
    }

    /// The frame limiter's interval from now on, in seconds (`Game_Main`'s
    /// loop starts a frame when it has passed since the last; 0: no wait),
    /// instead of the game's vsyncs x 1/59.94 s; `None`: the game's again.
    /// The mods' presentation control (docs/mods.md, "The frame"). Any
    /// thread.
    pub fn set_frame_interval(&self, seconds: Option<f64>) {
        match seconds.filter(|s| s.is_finite() && *s >= 0.0) {
            Some(s) => {
                self.interval.store(s.to_bits(), Ordering::Release);
                self.interval_set.store(true, Ordering::Release);
            }
            None => self.interval_set.store(false, Ordering::Release),
        }
    }

    /// The interval [`Clock::set_frame_interval`] set, if any. On the
    /// virtual clock at least 1 ms: game time moves only in the limiter's
    /// sleep there, which an interval of 0 never reaches.
    #[must_use]
    pub fn frame_interval(&self) -> Option<f64> {
        let real = self.is_real();
        self.interval_set.load(Ordering::Acquire).then(|| {
            let i = f64::from_bits(self.interval.load(Ordering::Acquire));
            if real { i } else { i.max(0.001) }
        })
    }

    /// Every present from now on with vsync (`Some(true)`), without
    /// (`Some(false)`), or as the game's setting has it (`None`): the
    /// renderer's byte `+0x131c`, which `Renderer_PresentFlip` passes to
    /// `Present` as the sync interval, is set around each flip. The mods'
    /// presentation control. Any thread.
    pub fn set_vsync(&self, on: Option<bool>) {
        let v = match on {
            None => 0,
            Some(true) => 1,
            Some(false) => 2,
        };
        self.present_vsync.store(v, Ordering::Release);
    }

    /// The vsync [`Clock::set_vsync`] set, if any.
    #[must_use]
    pub fn vsync(&self) -> Option<bool> {
        match self.present_vsync.load(Ordering::Acquire) {
            1 => Some(true),
            2 => Some(false),
            _ => None,
        }
    }

    /// The game's speed on the real clock ([`Clock::set_speed`]; 1 unless
    /// set).
    #[must_use]
    pub fn speed(&self) -> f64 {
        self.real_time.lock().map_or(1.0, |r| r.speed)
    }

    /// The harness's `timing`: the updates and flips since the last ask,
    /// with the host time an update spent in `FFXApplication_animate` (the
    /// game's update, without the boundary and the limiter's wait) and a
    /// flip in `Renderer_PresentFlip` (the present), average and longest
    /// in ms; then starts over.
    ///
    /// Then the threads' split over the same wall time: the main thread's
    /// waits (`main_wait_ms`, per update: events, semaphores, mutexes,
    /// critical sections, e.g. for the render thread) and sleeps
    /// (`main_sleep_ms`: the limiter's among them), what is left busy
    /// (`main_busy_ms`); the render thread's waits and busy time per flip.
    /// The first `timing` only opens the window (no wall time yet: busy 0).
    #[must_use]
    pub fn timing(&self) -> String {
        let (un, ua, um) = self.update_time.take();
        let (fl, fa, fm) = self.flip_time.take();
        let wall = self
            .timing_from
            .lock()
            .ok()
            .and_then(|mut t| t.replace(Instant::now()))
            .map_or(0.0, |t| t.elapsed().as_secs_f64() * 1e3);
        let total = |t: &Timing| {
            let (n, avg, _) = t.take();
            #[allow(clippy::cast_precision_loss)] // counts far below 2^52
            let ms = avg * n as f64;
            ms
        };
        let (mw, ms, rw) = (
            total(&self.main_wait),
            total(&self.main_sleep),
            total(&self.render_wait),
        );
        #[allow(clippy::cast_precision_loss)]
        let per = |ms: f64, n: u64| if n == 0 { 0.0 } else { ms / n as f64 };
        format!(
            "updates {un} update_ms {ua:.3} max {um:.3} flips {fl} flip_ms {fa:.3} max {fm:.3} \
             wall_ms {wall:.0} main_wait_ms {:.3} main_sleep_ms {:.3} main_busy_ms {:.3} \
             render_wait_ms {:.3} render_busy_ms {:.3}",
            per(mw, un),
            per(ms, un),
            per((wall - mw - ms).max(0.0), un),
            per(rw, fl),
            per((wall - rw).max(0.0), fl),
        )
    }

    /// A game thread was blocked for `d` (a wait, or a `Sleep` when
    /// `sleep`): counted for the main and the render thread
    /// ([`Clock::timing`]).
    pub fn waited(&self, thread: u32, main: bool, sleep: bool, d: Duration) {
        if main {
            if sleep {
                self.main_sleep.add(d);
            } else {
                self.main_wait.add(d);
            }
        } else if thread == self.render.load(Ordering::Relaxed) {
            self.render_wait.add(d);
        }
    }

    /// Ends the start-up logos on their first frame on the real clock too,
    /// as the virtual clock always does (`crate::Options::skip_opening`).
    pub fn set_skip_opening(&self, skip: bool) {
        self.skip_opening.store(skip, Ordering::Relaxed);
    }

    /// Whether the clock is the real one ([`Clock::set_real`]).
    #[must_use]
    pub fn is_real(&self) -> bool {
        self.real.load(Ordering::Relaxed)
    }

    /// Moves the clock on by `seconds`.
    pub fn skip(&self, seconds: f64) {
        let mut bits = self.skipped.load(Ordering::Acquire);
        loop {
            let next = (f64::from_bits(bits) + seconds).to_bits();
            match self
                .skipped
                .compare_exchange(bits, next, Ordering::AcqRel, Ordering::Acquire)
            {
                Ok(_) => break,
                Err(b) => bits = b,
            }
        }
    }

    /// Sets the time skipped (the script's `pin`).
    pub fn set_skipped(&self, seconds: f64) {
        self.skipped.store(seconds.to_bits(), Ordering::Release);
        self.vsync_ticks
            .store(self.vsync_ticks_now(), Ordering::Release);
    }

    /// Frame boundaries entered so far.
    #[must_use]
    pub fn frame(&self) -> u32 {
        self.frame.load(Ordering::Acquire)
    }

    /// Flips the render thread ran.
    #[must_use]
    pub fn flips(&self) -> u32 {
        self.flips.load(Ordering::Acquire)
    }

    /// The render thread's game id (0 before its first flip).
    #[must_use]
    pub fn render_thread(&self) -> u32 {
        self.render.load(Ordering::Relaxed)
    }

    /// The loader's turns given, and the times an update freed it.
    #[must_use]
    pub fn loader_turns(&self) -> (u32, u32) {
        (
            self.loader_turns.load(Ordering::Acquire),
            self.loader_freed.load(Ordering::Acquire),
        )
    }

    /// The render and loader threads' ids (0 until seen).
    #[must_use]
    pub fn roles(&self) -> (u32, u32) {
        (
            self.render.load(Ordering::Acquire),
            self.loader.load(Ordering::Acquire),
        )
    }

    /// The boundary's and the turns' state, for the harness's `stacks`.
    #[must_use]
    pub fn state(&self) -> String {
        let b = |a: &AtomicBool| u8::from(a.load(Ordering::Acquire));
        let update_ms = self
            .update_started
            .lock()
            .ok()
            .and_then(|s| *s)
            .map_or(0, |s| s.elapsed().as_millis());
        format!(
            "frame {} boundary {} update_ms {update_ms} turn {} render_waiting {} main_sleeping {} main_reading {} loader_turns {} freed {}",
            self.frame(),
            b(&self.at_boundary),
            b(&self.turn),
            b(&self.render_waiting),
            b(&self.main_sleeping),
            self.main_reading.load(Ordering::Acquire),
            self.loader_turns.load(Ordering::Acquire),
            self.loader_freed.load(Ordering::Acquire),
        )
    }

    /// FMOD turns done.
    #[must_use]
    pub fn fmod_turns(&self) -> u64 {
        self.fmod_done.load(Ordering::Acquire)
    }

    /// FMOD's tick runs in turns (from the first boundary on), and the
    /// turns the boundary gave up waiting for: the audio marks' `turns`
    /// and `late` (`crate::audio::Audio::mark`).
    #[must_use]
    pub fn fmod_turn_state(&self) -> (bool, u32) {
        (
            self.fmod_on.load(Ordering::Acquire),
            self.fmod_late.load(Ordering::Acquire),
        )
    }

    fn vsync_ticks_now(&self) -> u64 {
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // positive seconds
        let t = (self.now() * 59.94) as u64;
        t
    }

    fn notify(&self) {
        let _g = self.wake.lock();
        self.changed.notify_all();
    }

    /// Waits (host time, at most `limit`) until `done`, waking on every
    /// change and every millisecond; false on time out or when the run
    /// ends.
    fn wait_until(&self, e: &Exec, limit: Duration, mut done: impl FnMut() -> bool) -> bool {
        let start = Instant::now();
        let Ok(mut g) = self.wake.lock() else {
            return false;
        };
        loop {
            if done() {
                return true;
            }
            if start.elapsed() > limit || e.shared().overdue() {
                return false;
            }
            g = match self.changed.wait_timeout(g, Duration::from_millis(1)) {
                Ok((g, _)) => g,
                Err(_) => return false,
            };
        }
    }
}

fn clock(e: &Exec) -> &Clock {
    &e.shared().clock
}

fn caller(e: &Exec, args: &Args) -> u32 {
    if args.slots == 0 {
        0
    } else {
        e.mem().read::<u32>(args.slots - 4)
    }
}

// ---- the time imports --------------------------------------------------

/// `QueryPerformanceCounter(&n)`: the clock at 10 MHz.
pub fn perf_counter(e: &mut Exec, args: &Args) -> Ret {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // positive
    let n = (clock(e).now() * 1e7).round() as u64;
    e.mem().write(args.stack.first().copied().unwrap_or(0), n);
    Ret::eax(1)
}

/// `QueryPerformanceFrequency(&n)`: 10 MHz.
pub fn perf_frequency(e: &mut Exec, args: &Args) -> Ret {
    e.mem()
        .write(args.stack.first().copied().unwrap_or(0), 10_000_000u64);
    Ret::eax(1)
}

fn millis(e: &Exec) -> u64 {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // positive
    let ms = (clock(e).now() * 1000.0) as u64;
    ms
}

/// `GetTickCount()` / `timeGetTime()`: the clock in ms.
pub fn tick_count(e: &mut Exec, _: &Args) -> Ret {
    #[allow(clippy::cast_possible_truncation)] // wraps as Windows' does
    Ret::eax(millis(e) as u32)
}

/// `GetTickCount64()`.
pub fn tick_count64(e: &mut Exec, _: &Args) -> Ret {
    Ret::u64(millis(e))
}

/// `Sleep(ms)` on the virtual clock: the frame limiter's steps the clock
/// to the next frame's time (returns true: done); any other is left to
/// the real sleep (false). Notes the main thread sleeping, for the
/// loader's turn.
pub fn sleep(e: &mut Exec, args: &Args) -> bool {
    let ms = args.stack.first().copied().unwrap_or(0);
    if caller(e, args) == LIMITER_RETURN && !clock(e).is_real() {
        limiter_sleep(e, ms);
        return true;
    }
    if e.is_main() {
        clock(e).main_sleeping.store(true, Ordering::Release);
        clock(e).notify();
    }
    false
}

/// After a real sleep (the main thread is awake again).
pub fn woke(e: &Exec) {
    if e.is_main() {
        clock(e).main_sleeping.store(false, Ordering::Release);
    }
}

/// The limiter's `Sleep(ms)` from `Game_Main`'s Rust side
/// (`crate::crt_start`), which calls it where the original calls `Sleep`.
pub(crate) fn limiter(e: &mut Exec, ms: u32) {
    if clock(e).is_real() {
        // the limiter counts game milliseconds: as many of the host's at
        // the game's speed (truncated, as the limiter's own `fistp`)
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // ms / 0.25 fits
        let ms = (f64::from(ms) / clock(e).speed()) as u32;
        let sleep = Args {
            stack: vec![ms],
            ..Args::default()
        };
        let t = Instant::now();
        crate::win32::real_sleep(e, &sleep);
        let d = t.elapsed();
        clock(e).waited(e.id, e.is_main(), true, d);
        crate::perf::blocked("limiter", ms, 0, true, t, d);
    } else {
        limiter_sleep(e, ms);
    }
}

/// The limiter's `Sleep(ms)` (`Game_Main` `0x0062f2a0`..`0x0062f3bb`): the
/// clock moves to the frame's time (start + last frame + vsyncs x
/// 1/59.94 s) and a little past it (the limiter compares in 80 bits), as
/// the hook's `fast_sleep` does.
fn limiter_sleep(e: &Exec, ms: u32) {
    let mem = e.mem();
    let start: f64 = mem.read(APP_START_TIME);
    let last: f64 = mem.read(FRAME_LIMITER_LAST);
    let count: u32 = mem.read(FRAME_VSYNCS);
    let c = clock(e);
    let interval = c
        .frame_interval()
        .unwrap_or(f64::from(count) * 0.016_683_333_333_333_335);
    let due = start + last + interval;
    let ahead = (due - c.now()).max(0.0) + 1e-9;
    if ahead < 1.0 {
        c.skip(ahead);
    } else {
        c.skip(f64::from(ms.max(1)) / 1000.0);
    }
}

// ---- the ports and wrappers ----------------------------------------------

/// `Phyre_PTimerWin32_GetTime()` (`0x0042fd80`): the virtual clock, in
/// `ST0`.
fn get_time(e: &mut Exec, _: &Args) -> Ret {
    Ret::st0(clock(e).now())
}

/// `SleepThreadInMillisecond(ms)` (`0x006f2d20`, cdecl, returns 0): the
/// start-up loop's 33 ms (from `0x0066b345`) moves the clock instead of
/// sleeping; any other sleeps for real.
fn sleep_ms(e: &mut Exec, args: &Args) -> Ret {
    let ms = args.stack.first().copied().unwrap_or(0);
    if caller(e, args) == BOOT_SLEEP_RETURN && !clock(e).is_real() {
        clock(e).skip(f64::from(ms.max(1)) / 1000.0);
        return Ret::eax(0);
    }
    let sleep = Args {
        stack: vec![ms],
        ..Args::default()
    };
    let t = Instant::now();
    crate::win32::real_sleep(e, &sleep);
    let d = t.elapsed();
    clock(e).waited(e.id, e.is_main(), true, d);
    crate::perf::blocked("SleepThreadInMillisecond", ms, 0, true, t, d);
    Ret::eax(0)
}

/// `FFXApplication_animate(app)` (`0x0042f520`, thiscall, eax): the frame
/// boundary, then the update.
fn animate(e: &mut Exec, args: &Args) -> Ret {
    let c = clock(e);
    let frame = c.frame();
    let real = c.is_real();
    c.app.store(args.ecx, Ordering::Release);
    c.lockstep.store(!real, Ordering::Release);
    c.at_boundary.store(true, Ordering::Release);
    c.notify();
    crate::perf::thread_started(e.id);
    let boundary = crate::perf::span(crate::perf::Kind::Boundary);
    crate::replay::boundary(e, frame);
    crate::harness::boundary(e, frame);
    crate::observe::boundary(e, frame);
    crate::playlog::boundary(e, frame);
    crate::requests::boundary(e, frame);
    if !real {
        loader_turn(e, frame);
        run_vsync(e);
        fmod_turn(e);
    }
    crate::harness::update_calls(e);
    let c = clock(e);
    c.at_boundary.store(false, Ordering::Release);
    if let Ok(mut s) = c.update_started.lock() {
        *s = Some(Instant::now());
    }
    c.notify();
    drop(boundary);
    crate::hitch::begin(crate::hitch::Kind::Update, frame);
    crate::perf::frame_edge(crate::perf::Role::Main, true);
    let span = crate::perf::span(crate::perf::Kind::Update);
    let t = Instant::now();
    let r = e.call_original(0x0042_f520, Conv::Thiscall, args);
    clock(e).update_time.add(t.elapsed());
    drop(span);
    crate::perf::frame_edge(crate::perf::Role::Main, false);
    clock(e).pacing.record(crate::pacing::Event::Update);
    crate::hitch::end(crate::hitch::Kind::Update);
    clock(e).frame.store(frame + 1, Ordering::Release);
    r.unwrap_or(Ret::eax(0))
}

/// `Renderer_PresentFlip(renderer)` (`0x00593760`, thiscall, bool): notes
/// the render thread; ends the opening logos on their first frame (on the
/// real clock only with [`Clock::set_skip_opening`]); before
/// the first update runs the vsyncs (no boundary yet).
fn present_flip(e: &mut Exec, args: &Args) -> Ret {
    let c = clock(e);
    c.render.store(e.id, Ordering::Release);
    crate::perf::set_render(e.id);
    crate::harness::before_present_flip(e.shared());
    // the mods' frame (keys, their corner text, the mod window's changes),
    // before this flip's vsync is read
    {
        let _span = crate::perf::span(crate::perf::Kind::ModFrame);
        crate::mods::dotnet::frame();
    }
    let c = clock(e);
    crate::hitch::begin(crate::hitch::Kind::Flip, c.flips());
    // a mod's vsync: the byte the flip passes to `Present`, put back after
    let vsync = c.vsync().filter(|_| args.ecx != 0).map(|on| {
        let at = args.ecx.wrapping_add(RENDERER_VSYNC);
        let saved: u8 = e.mem().read(at);
        e.mem().write(at, u8::from(on));
        (at, saved)
    });
    crate::perf::frame_edge(crate::perf::Role::Render, true);
    let span = crate::perf::span(crate::perf::Kind::Flip);
    let t = Instant::now();
    let r = e.call_original(0x0059_3760, Conv::Thiscall, args);
    if let Some((at, saved)) = vsync {
        e.mem().write(at, saved);
    }
    clock(e).flip_time.add(t.elapsed());
    drop(span);
    crate::perf::frame_edge(crate::perf::Role::Render, false);
    // with the back end on its worker, the stamp is the frame's shown
    // ([`crate::gfx::async_backend`])
    if !crate::gfx::async_backend::worker_stamps() {
        clock(e).pacing.record(crate::pacing::Event::FlipReturn);
    }
    crate::hitch::end(crate::hitch::Kind::Flip);
    crate::harness::after_present_flip();
    let c = clock(e);
    c.flips.fetch_add(1, Ordering::AcqRel);
    let real = c.is_real();
    if real && !c.skip_opening.load(Ordering::Relaxed) {
        return r.unwrap_or(Ret::eax(0));
    }
    let mut mem = e.mem();
    if mem.read::<u8>(OPENING_PLAYING) != 0 {
        mem.write(OPENING_PLAYING, 0u8);
        crate::log::note(&format!(
            "the opening logos end at flip {} ({})",
            c.flips(),
            if real { "skipped" } else { "fast mode" }
        ));
    }
    if real {
        return r.unwrap_or(Ret::eax(0));
    }
    if c.frame() == 0 {
        run_vsync(e);
    }
    r.unwrap_or(Ret::eax(0))
}

/// `createVsyncEmuThread(handler)` (`0x00679e60`, cdecl): no thread; the
/// handler runs at the boundary as game time passes.
fn vsync_start(e: &mut Exec, args: &Args) -> Ret {
    if clock(e).is_real() {
        return e
            .call_original(VSYNC_START, Conv::Cdecl, args)
            .unwrap_or(Ret::eax(0));
    }
    let c = clock(e);
    c.vsync_ticks.store(c.vsync_ticks_now(), Ordering::Release);
    c.vsync
        .store(args.stack.first().copied().unwrap_or(0), Ordering::Release);
    Ret::eax(1)
}

/// `endVsyncEmuThread()` (`0x00679f20`).
fn vsync_end(e: &mut Exec, args: &Args) -> Ret {
    if clock(e).is_real() {
        return e
            .call_original(VSYNC_END, Conv::Cdecl, args)
            .unwrap_or(Ret::eax(0));
    }
    clock(e).vsync.store(0, Ordering::Release);
    Ret::eax(0)
}

/// `VsyncEmu_Wake()` (`0x00679f80`): no thread to wake.
fn vsync_wake(e: &mut Exec, args: &Args) -> Ret {
    if clock(e).is_real() {
        return e
            .call_original(VSYNC_WAKE, Conv::Cdecl, args)
            .unwrap_or(Ret::eax(0));
    }
    Ret::VOID
}

/// Calls the vsync handler once per vsync of game time since the last.
fn run_vsync(e: &mut Exec) {
    let c = clock(e);
    let cb = c.vsync.load(Ordering::Acquire);
    if cb == 0 {
        return;
    }
    let now = c.vsync_ticks_now();
    let mut done = c.vsync_ticks.load(Ordering::Acquire);
    while done < now {
        if e.call_cdecl(cb, &[]).is_err() {
            return;
        }
        done += 1;
    }
    clock(e).vsync_ticks.store(done, Ordering::Release);
}

/// `FileSys_SubmitRead(request)` (`0x0061c220`, cdecl): the read and its
/// decompression on the calling thread at once
/// (`BigFileStream_fileTaskRead`, `BigFileStream_fileTaskUncompress`).
fn submit_read(e: &mut Exec, args: &Args) -> Ret {
    let request = args.stack.first().copied().unwrap_or(0);
    if e.call_stdcall(0x0061_b8d0, &[0, request, 0]).is_ok() {
        let _ = e.call_stdcall(0x0061_ba80, &[0, request, 0, 0]);
    }
    Ret::VOID
}

/// `AsyncLoadManager_threadMain_00691360(arg)` (cdecl): notes the
/// loader's thread, then runs it.
fn loader_thread(e: &mut Exec, args: &Args) -> Ret {
    clock(e).loader.store(e.id, Ordering::Release);
    e.call_original(0x0069_1360, Conv::Cdecl, args)
        .unwrap_or(Ret::eax(0))
}

/// `Phyre_PMutex_lockInner_00431850(this; &owner)` (thiscall): the
/// loader's turn rule before a take of the render lock.
fn lock_inner(e: &mut Exec, args: &Args) -> Ret {
    before_take(e, args.ecx, args.stack.first().copied().unwrap_or(0));
    e.call_original(0x0043_1850, Conv::Thiscall, args)
        .unwrap_or(Ret::eax(0))
}

fn before_take(e: &Exec, this: u32, owner: u32) {
    let c = clock(e);
    if this != RENDER_LOCK || !c.lockstep.load(Ordering::Acquire) {
        return;
    }
    if e.mem().read::<u32>(owner) == e.id {
        return;
    }
    if e.id == c.loader.load(Ordering::Acquire) {
        loader_wait(e);
    } else if e.id == c.render.load(Ordering::Acquire) && c.turn.load(Ordering::Acquire) {
        c.render_waiting.store(true, Ordering::Release);
        c.notify();
        c.wait_until(e, PATIENCE, || !c.turn.load(Ordering::Acquire));
        c.render_waiting.store(false, Ordering::Release);
    }
}

/// `WaitForSingleObject(handle)` by the loader on `g_AsyncLoadManager`'s
/// mutex (`+0x10`), which it takes to swap its request lists (`+0x38`)
/// before it runs the old one: in lockstep this waits for the loader's
/// turn too, as its takes of the render lock do ([`loader_wait`]).
/// Ungated, the loader ran the requests that take no render lock (cluster
/// reads, registered tasks) and emptied its lists on host time, so the
/// boundary that found them empty, and the update that saw a load done,
/// varied under load (story tour part d, 2026-12-09).
pub fn before_wait(e: &Exec, handle: u32) {
    let c = clock(e);
    if !c.lockstep.load(Ordering::Acquire) || e.id != c.loader.load(Ordering::Acquire) {
        return;
    }
    let mem = e.mem();
    let m: u32 = mem.read(ASYNC_LOAD_MANAGER);
    if m != 0 && mem.read::<u32>(m + 0x10) == handle {
        loader_wait(e);
    }
}

/// The loader before a take of the render lock: waits for its turn,
/// unless the main thread waits for it inside the update (in
/// `CdReadSync`'s read loop or a `Sleep`) and the loader has waited
/// [`MAIN_WAIT_STALL`] in that update, or the update has run longer than
/// [`STALL`].
fn loader_wait(e: &Exec) {
    let c = clock(e);
    let mut freed = None;
    let mut update = c.frame();
    let mut since = Instant::now();
    c.wait_until(e, Duration::MAX, || {
        if c.turn.load(Ordering::Acquire) {
            return true;
        }
        if c.at_boundary.load(Ordering::Acquire) {
            return false;
        }
        // the hook's stall rule: the wait counts from the later of this
        // update's start and the loader's first look in it
        let now = c.frame();
        if now != update {
            update = now;
            since = Instant::now();
        }
        // once freed in an update it stays free for the rest of it (the
        // hook's `STALL_FREED`): every texture is a take of its own
        let stalled =
            since.elapsed() > MAIN_WAIT_STALL || c.freed_noted.load(Ordering::Acquire) == now + 1;
        let long = c
            .update_started
            .lock()
            .ok()
            .and_then(|s| *s)
            .is_some_and(|s| s.elapsed() > stall());
        freed = if stalled && c.main_reading.load(Ordering::Acquire) > 0 {
            Some("the main thread waits for a read")
        } else if stalled && c.main_sleeping.load(Ordering::Acquire) {
            Some("the main thread sleeps")
        } else if long {
            Some("the update ran past the guard")
        } else {
            None
        };
        freed.is_some()
    });
    if let Some(why) = freed {
        c.loader_freed.fetch_add(1, Ordering::AcqRel);
        let frame = c.frame();
        if c.freed_noted.swap(frame + 1, Ordering::AcqRel) != frame + 1 {
            crate::log::note(&format!("the loader freed inside update {frame} ({why})"));
        }
    }
}

/// `CdReadSync_0076c490(mode)` (cdecl, 0/1): on the main thread, any mode
/// but 1 (the read loop) frees the loader while it runs ([`loader_wait`]).
fn cd_read_sync(e: &mut Exec, args: &Args) -> Ret {
    let waits = e.is_main() && args.stack.first().copied() != Some(1);
    if waits {
        clock(e).main_reading.fetch_add(1, Ordering::AcqRel);
        clock(e).notify();
    }
    let r = e.call_original(CD_READ_SYNC, Conv::Cdecl, args);
    if waits {
        clock(e).main_reading.fetch_sub(1, Ordering::AcqRel);
    }
    r.unwrap_or(Ret::eax(0))
}

fn loader_busy(e: &Exec) -> bool {
    let mem = e.mem();
    let m: u32 = mem.read(ASYNC_LOAD_MANAGER);
    m != 0 && (mem.read::<u32>(m + 0x20) != 0 || mem.read::<u32>(m + 0x2c) != 0)
}

/// At the boundary: when the loader has work, its turn, waited out.
fn loader_turn(e: &Exec, frame: u32) {
    let c = clock(e);
    let loader = c.loader.load(Ordering::Acquire);
    if loader == 0 || !loader_busy(e) {
        return;
    }
    c.loader_turns.fetch_add(1, Ordering::AcqRel);
    c.turn.store(true, Ordering::Release);
    c.notify();
    let render = c.render.load(Ordering::Acquire);
    let owner = || e.mem().read::<u32>(RENDER_LOCK_OWNER);
    let free = c.wait_until(e, LOCK_PATIENCE, || {
        owner() != render || render == 0 || c.render_waiting.load(Ordering::Acquire)
    });
    let drained = free && c.wait_until(e, PATIENCE, || !loader_busy(e) && owner() != loader);
    if !drained {
        crate::log::note(&format!(
            "loader turn at frame {frame}: {}",
            if free {
                "the loader did not finish"
            } else {
                "the render thread kept the lock"
            }
        ));
    }
    c.turn.store(false, Ordering::Release);
    c.notify();
}

// ---- FMOD's turn -------------------------------------------------------------

/// `FmodManager_tick(mgr)` (`0x006fa700`, thiscall): from the first
/// boundary on, runs once per turn the main thread gives, serving the
/// synchronous commands in between.
fn fmod_tick(e: &mut Exec, args: &Args) -> Ret {
    if clock(e).is_real() {
        return e
            .call_original(0x006f_a700, Conv::Thiscall, args)
            .unwrap_or(Ret::eax(0));
    }
    let manager = args.ecx;
    let c = clock(e);
    c.fmod.store(manager, Ordering::Release);
    if c.frame() > 0 {
        c.fmod_on.store(true, Ordering::Release);
        fmod_wait_for_turn(e, manager);
    }
    let on = clock(e).fmod_on.load(Ordering::Acquire);
    if on {
        // the tick's own wait (less than a period since the last
        // soundLoop) returns at once
        let ev = e.mem().read::<u32>(manager + 0x18);
        e.shared().sync.set_event(ev, true, e.id);
    }
    let r = e.call_original(0x006f_a700, Conv::Thiscall, args);
    let c = clock(e);
    if on {
        c.fmod_done
            .store(c.fmod_asked.load(Ordering::Acquire), Ordering::Release);
        c.notify();
    }
    r.unwrap_or(Ret::eax(0))
}

fn fmod_wait_for_turn(e: &mut Exec, manager: u32) {
    loop {
        let c = clock(e);
        if c.fmod_asked.load(Ordering::Acquire) > c.fmod_done.load(Ordering::Acquire)
            || e.shared().overdue()
        {
            return;
        }
        let mem = e.mem();
        // the thread is asked to stop (`FmodManager_threadMain`'s loop)
        if mem.read::<u8>(manager + 0x4c) == 0 {
            return;
        }
        if mem.read::<u8>(manager + 0x44) == 0 {
            serve_sync(e, manager);
        }
        let ev = e.mem().read::<u32>(manager + 0x18);
        let id = e.id;
        e.shared().sync.wait(id, &[ev], false, 50);
        e.shared().sync.set_event(ev, false, e.id);
    }
}

/// Runs the pending synchronous command alone, as the queue run
/// (`0x006fa7e0`) does first: `handler[+0x30](+8, +0x34)` into `+0x48`,
/// `+0x44` = 1, `SetEvent(+0x1c)`.
fn serve_sync(e: &mut Exec, manager: u32) {
    let mem = e.mem();
    let command: u32 = mem.read(manager + 0x30);
    if command >= 70 {
        return;
    }
    let fmod: u32 = mem.read(manager + 8);
    let handler: u32 = mem.read(FMOD_HANDLERS + 4 * command);
    let Ok(result) = e.call_cdecl(handler, &[fmod, manager + 0x34]) else {
        return;
    };
    let mut mem = e.mem();
    mem.write(manager + 0x48, result);
    mem.write(manager + 0x44, 1u8);
    let ev: u32 = mem.read(manager + 0x1c);
    e.shared().sync.set_event(ev, true, e.id);
}

/// At the boundary: the `FmodManager` thread's tick, waited for.
fn fmod_turn(e: &Exec) {
    let c = clock(e);
    let manager = c.fmod.load(Ordering::Acquire);
    if !c.fmod_on.load(Ordering::Acquire) || manager == 0 {
        return;
    }
    let asked = c.fmod_asked.fetch_add(1, Ordering::AcqRel) + 1;
    let ev = e.mem().read::<u32>(manager + 0x18);
    e.shared().sync.set_event(ev, true, e.id);
    if !c.wait_until(e, PATIENCE, || c.fmod_done.load(Ordering::Acquire) >= asked) {
        c.fmod_late.fetch_add(1, Ordering::AcqRel);
        e.shared().audio.note_late(c.frame());
        crate::log::note(&format!("the FMOD turn of frame {} did not end", c.frame()));
    }
}

// ---- input ---------------------------------------------------------------

/// `Input_KeyHeld(devices; binding, device)` (`0x00629d50`, thiscall):
/// for each button the script holds, the first keyboard binding (≥ 28)
/// paired with it reads as held.
fn key_held(e: &mut Exec, args: &Args) -> Ret {
    let held = e
        .call_original(0x0062_9d50, Conv::Thiscall, args)
        .map_or(0, |r| r.eax);
    let buttons = clock(e).buttons.load(Ordering::Acquire);
    let binding = args.stack.first().copied().unwrap_or(0);
    let device = args.stack.get(1).copied().unwrap_or(0);
    if buttons == 0 || device != 0 || binding < 28 {
        return Ret::eax(held);
    }
    let mem = e.mem();
    let count = mem.read::<u32>(INPUT + 0x9c).min(256);
    let pairs: u32 = mem.read(INPUT + 0xa4);
    if pairs == 0 {
        return Ret::eax(held);
    }
    let pair = |k: u32| -> (u32, u32) { (mem.read(pairs + 8 * k), mem.read(pairs + 8 * k + 4)) };
    let bound = (0..32).any(|bit| {
        let bit = 1u32 << bit;
        buttons & bit != 0
            && (0..count)
                .map(pair)
                .find(|&(b, p)| b >= 28 && p == bit)
                .is_some_and(|(b, _)| b == binding)
    });
    Ret::eax(if bound { (held & !0xff) | 1 } else { held })
}

/// Registers the clock's ports and wrappers.
pub fn register(t: &mut Table) {
    let entry = |name, conv, words, port: HostPort| Entry {
        name,
        conv,
        words,
        port: Port::Exec(port),
    };
    t.register(
        0x0042_fd80,
        entry("Phyre_PTimerWin32_GetTime", Conv::Cdecl, 0, get_time),
    );
    t.register(
        0x006f_2d20,
        entry("SleepThreadInMillisecond", Conv::Cdecl, 1, sleep_ms),
    );
    t.register(
        0x0061_c220,
        entry("FileSys_SubmitRead", Conv::Cdecl, 1, submit_read),
    );
    // wrapped: on the real clock the thread runs as in the original
    // (the `ported!` entries there). push ebp; mov ebp, esp; sub esp, 0x68
    t.wrap(
        VSYNC_START,
        entry("createVsyncEmuThread", Conv::Cdecl, 1, vsync_start),
        &[0x55, 0x8b, 0xec, 0x83, 0xec, 0x68],
    );
    // mov eax, [0x00ccc7c0] (both)
    t.wrap(
        VSYNC_END,
        entry("endVsyncEmuThread", Conv::Cdecl, 0, vsync_end),
        &[0xa1, 0xc0, 0xc7, 0xcc, 0x00],
    );
    t.wrap(
        VSYNC_WAKE,
        entry("VsyncEmu_Wake", Conv::Cdecl, 0, vsync_wake),
        &[0xa1, 0xc0, 0xc7, 0xcc, 0x00],
    );
    // cmp byte [0x00cc9cf5], 0; push esi; mov esi, ecx
    t.wrap(
        0x0042_f520,
        entry("FFXApplication_animate", Conv::Thiscall, 0, animate),
        &[0x80, 0x3d, 0xf5, 0x9c, 0xcc, 0x00, 0x00, 0x56, 0x8b, 0xf1],
    );
    // push esi; mov esi, ecx; mov edx, [esi + 0x74]
    t.wrap(
        0x0059_3760,
        entry("Renderer_PresentFlip", Conv::Thiscall, 0, present_flip),
        &[0x56, 0x8b, 0xf1, 0x8b, 0x56, 0x74],
    );
    // push ebp; mov ebp, esp; mov eax, [g_AsyncLoadManager]
    t.wrap(
        0x0069_1360,
        entry(
            "AsyncLoadManager_threadMain_00691360",
            Conv::Cdecl,
            1,
            loader_thread,
        ),
        &[0x55, 0x8b, 0xec, 0xa1, 0x8c, 0xc8, 0xcc, 0x00],
    );
    // push ebp; mov ebp, esp; push ecx; push ebx; push esi; push edi
    t.wrap(
        0x0043_1850,
        entry(
            "Phyre_PMutex_lockInner_00431850",
            Conv::Thiscall,
            1,
            lock_inner,
        ),
        &[0x55, 0x8b, 0xec, 0x51, 0x53, 0x56, 0x57],
    );
    // push ebp; mov ebp, esp (then a relative call)
    t.wrap(
        CD_READ_SYNC,
        entry("CdReadSync_0076c490", Conv::Cdecl, 1, cd_read_sync),
        &[0x55, 0x8b, 0xec],
    );
    // push ebp; mov ebp, esp; sub esp, 8
    t.wrap(
        0x006f_a700,
        entry("FmodManager_tick", Conv::Thiscall, 0, fmod_tick),
        &[0x55, 0x8b, 0xec, 0x83, 0xec, 0x08],
    );
    // push ebp; mov ebp, esp; mov eax, [ecx + 0x2b8]
    t.wrap(
        0x0062_9d50,
        entry("Input_KeyHeld", Conv::Thiscall, 2, key_held),
        &[0x55, 0x8b, 0xec, 0x8b, 0x81, 0xb8, 0x02, 0x00, 0x00],
    );
    crate::harness::register(t);
}
