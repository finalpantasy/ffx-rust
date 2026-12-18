//! A replay script (`tools/replays/*.txt`) played in-process at the frame
//! boundary (`ffx-rust --replay FILE`): the harness's commands that drive
//! the game, with its rules (docs/harness.md, "Snapshots and replays").
//! Every boundary is a lockstep hold: the script reads and decides there,
//! and the next update runs only when it is done with this one.
//!
//! | Command | Here |
//! |---|---|
//! | `waitfor <range> <value> [mask] [frames]` | until the bytes match (at most `frames` updates, default 600) |
//! | `shotwhen <range> <value> <mask> <frames> <path>` | as `waitfor`; notes the update the shot shows (no image: the null device) |
//! | `press <buttons> <frames> [gap]` | holds the buttons `frames` updates, then waits `gap` more |
//! | `key <scan-codes> <frames> [gap]` | holds DirectInput scan codes `frames` updates, then waits `gap` more |
//! | `wait <frames>` | `frames` updates |
//! | `pin` | the time parts of the harness's `pin` (docs/harness.md, "Pinned state") |
//! | `audiomark <name>` | the mixer's sample clock into the marks file (`--audio-wav`), as the harness's |
//! | `loadsave <slot or path> [frames]`, `devsave <n> [frames]` | taps Start through the title's logos, then the harness's load (retried while the game is not ready, at most `frames` updates, default 6000) |
//! | `battle <field> <group> <formation>` | writes a battle request as the original's route does (`requests::ask_battle`), no walking |
//! | `waitstate`, `autobattle`, `encounter` | the battle kit ([`crate::battlekit`]; docs/harness.md, "Battle kit") |
//! | `lockstep`, `trace`, `realtime`, `settings`, `calllog` | nothing (always in lockstep; no trace file) |
//!
//! A range is `addr:len`, `addr+off:len` or `*addr+off:len` (through the
//! pointer at `addr`). A script that fails ends the run with the reason.

use std::sync::atomic::Ordering;

use ffx_bridge::Mem as _;

use crate::clock::{FRAME, VIRTUAL_START};
use crate::exec::{Exec, Stop};

/// The script and where it stands.
#[derive(Debug, Default)]
pub struct Script {
    lines: Vec<String>,
    pos: usize,
    /// The current command's limit or release frame, once started.
    started: Option<Started>,
    /// What each command answered: (line, reply).
    pub replies: Vec<(String, String)>,
    /// The shots: (path, update shown).
    pub shots: Vec<(String, u32)>,
    /// DirectInput scan codes held by this replay, separate from socket
    /// harness keys so either mode can release its own inputs.
    held_keys: Vec<u8>,
    /// Ends the run when the script is done.
    pub stop_when_done: bool,
    done: bool,
    /// The battle-kit command running across boundaries.
    kit: Option<(crate::battlekit::Run, crate::battlekit::PadState)>,
}

#[derive(Debug, Clone, Copy)]
enum Started {
    /// Wait until this frame (`waitfor`/`shotwhen` limit, `wait`).
    Until(u32),
    /// Release the buttons at the first, go on at the second.
    Press(u32, u32),
    /// `loadsave`/`devsave`: gives up at the first; the first update it
    /// ran at; the update the title proper was reached at.
    Load(u32, u32, Option<u32>),
    /// Release raw keyboard keys at the first, go on at the second.
    Key(u32, u32),
}

impl Script {
    /// A script from its text.
    #[must_use]
    pub fn new(text: &str) -> Self {
        let lines = text
            .lines()
            .map(|l| l.split('#').next().unwrap_or("").trim().to_owned())
            .filter(|l| !l.is_empty())
            .collect();
        Self {
            lines,
            ..Self::default()
        }
    }

    /// Whether every command ran.
    #[must_use]
    pub fn done(&self) -> bool {
        self.done
    }

    fn hold_keys(&mut self, codes: &[u8]) {
        self.held_keys.clear();
        self.held_keys.extend_from_slice(codes);
    }

    fn release_keys_at(&mut self, frame: u32, release: u32) {
        if frame >= release {
            self.held_keys.clear();
        }
    }
}

/// Merges the in-process replay's held DirectInput scan codes (`0x80` per
/// key) into a state that already contains the socket harness keys. Returns
/// whether this running replay has used raw keys, including during its gap.
/// A completed or failed script never leaves keys held.
pub(crate) fn merge_keyboard_state(e: &Exec, out: &mut [u8]) -> bool {
    if !e.shared().clock.replay_keys.load(Ordering::Acquire) {
        return false;
    }
    let Ok(script) = e.shared().clock.script.lock() else {
        return false;
    };
    let Some(script) = script.as_ref().filter(|s| !s.done) else {
        return false;
    };
    for &code in &script.held_keys {
        if let Some(key) = out.get_mut(usize::from(code)) {
            *key = 0x80;
        }
    }
    true
}

/// A range of the harness's trace syntax.
#[derive(Debug, Clone, Copy)]
struct Range {
    addr: u32,
    deref: bool,
    off: u32,
    len: u32,
}

fn parse_u32(s: &str) -> Result<u32, String> {
    let r = s
        .strip_prefix("0x")
        .map_or_else(|| s.parse(), |h| u32::from_str_radix(h, 16));
    r.map_err(|e| format!("{s}: {e}"))
}

fn parse_range(spec: &str) -> Result<Range, String> {
    let (at, len) = spec
        .split_once(':')
        .ok_or_else(|| format!("{spec}: want addr:len"))?;
    let len = parse_u32(len)?;
    let (deref, at) = at.strip_prefix('*').map_or((false, at), |a| (true, a));
    let (addr, off) = match at.split_once('+') {
        Some((a, o)) => (parse_u32(a)?, parse_u32(o)?),
        None => (parse_u32(at)?, 0),
    };
    Ok(Range {
        addr,
        deref,
        off,
        len,
    })
}

fn hex_bytes(t: &str) -> Result<Vec<u8>, String> {
    (0..t.len() / 2)
        .map(|i| u8::from_str_radix(&t[2 * i..2 * i + 2], 16).map_err(|e| e.to_string()))
        .collect()
}

fn read_range(e: &Exec, r: Range) -> Vec<u8> {
    let mem = e.mem();
    let at = if r.deref {
        mem.read::<u32>(r.addr).wrapping_add(r.off)
    } else {
        r.addr + r.off
    };
    let mut out = vec![0u8; r.len as usize];
    mem.read_bytes(at, &mut out);
    out
}

fn matches(bytes: &[u8], value: &[u8], mask: &[u8]) -> bool {
    bytes
        .iter()
        .zip(value)
        .zip(mask)
        .all(|((b, v), m)| b & m == v & m)
}

/// A PS2 button mask from names joined by `+`, or a hex mask.
fn parse_buttons(s: &str) -> Result<u32, String> {
    if s.starts_with("0x") {
        return parse_u32(s);
    }
    s.split('+').try_fold(0, |mask, name| {
        let bit = match name {
            "l2" => 0x1,
            "r2" => 0x2,
            "l1" => 0x4,
            "r1" => 0x8,
            "triangle" => 0x10,
            "circle" => 0x20,
            "cross" => 0x40,
            "square" => 0x80,
            "select" => 0x100,
            "l3" => 0x200,
            "r3" => 0x400,
            "start" => 0x800,
            "up" => 0x1000,
            "right" => 0x2000,
            "down" => 0x4000,
            "left" => 0x8000,
            other => return Err(format!("unknown button {other:?}")),
        };
        Ok(mask | bit)
    })
}

/// What one step of a command did.
enum Step {
    /// Done with this reply: on to the next command at this boundary.
    Next(String),
    /// Not yet: the next boundary.
    Wait,
}

/// The script's turn at frame boundary `frame` (the main thread, between
/// two updates).
pub fn boundary(e: &mut Exec, frame: u32) {
    loop {
        let shared = std::sync::Arc::clone(e.shared());
        let line = {
            let Ok(s) = shared.clock.script.lock() else {
                return;
            };
            let Some(s) = s.as_ref() else { return };
            if s.done {
                return;
            }
            s.lines.get(s.pos).cloned()
        };
        let Some(line) = line else {
            finish(e, frame, None);
            return;
        };
        match step(e, frame, &line) {
            Ok(Step::Wait) => return,
            Ok(Step::Next(reply)) => {
                crate::log::note(&format!("replay, frame {frame}: {line} -> {reply}"));
                if let Ok(mut s) = e.shared().clock.script.lock()
                    && let Some(s) = s.as_mut()
                {
                    s.replies.push((line, reply));
                    s.pos += 1;
                    s.started = None;
                }
            }
            Err(why) => {
                finish(e, frame, Some(format!("{line}: {why}")));
                return;
            }
        }
    }
}

fn finish(e: &mut Exec, frame: u32, failed: Option<String>) {
    let stop = e.shared().clock.script.lock().ok().and_then(|mut scripts| {
        let s = scripts.as_mut()?;
        s.done = true;
        s.held_keys.clear();
        Some(s.stop_when_done)
    });
    e.shared().clock.replay_keys.store(false, Ordering::Release);
    let Some(stop) = stop else { return };
    let what = failed.map_or_else(
        || format!("replay done at frame {frame}"),
        |why| format!("replay failed at frame {frame}: {why}"),
    );
    crate::log::note(&what);
    if stop {
        e.end(Stop::Milestone(what));
    }
}

fn started(e: &Exec) -> Option<Started> {
    e.shared()
        .clock
        .script
        .lock()
        .ok()
        .and_then(|s| s.as_ref().and_then(|s| s.started))
}

fn set_started(e: &Exec, st: Started) {
    if let Ok(mut s) = e.shared().clock.script.lock()
        && let Some(s) = s.as_mut()
    {
        s.started = Some(st);
    }
}

#[allow(clippy::too_many_lines)] // one arm per replay command
fn step(e: &mut Exec, frame: u32, line: &str) -> Result<Step, String> {
    let words: Vec<&str> = line.split_whitespace().collect();
    let arg = |i: usize| words.get(i).copied().ok_or("missing argument");
    match words[0] {
        "waitfor" | "shotwhen" => {
            let shot = words[0] == "shotwhen";
            let r = parse_range(arg(1)?)?;
            let value = hex_bytes(arg(2)?)?;
            let mask = words
                .get(3)
                .map_or_else(|| Ok(vec![0xff; value.len()]), |m| hex_bytes(m))?;
            if value.len() != r.len as usize || mask.len() != r.len as usize {
                return Err("value and mask must be as long as the range".into());
            }
            let frames = words.get(4).map_or(Ok(600), |w| parse_u32(w))?;
            let first = match started(e) {
                Some(Started::Until(limit)) if frame > limit => {
                    return Err(format!(
                        "timed out (the range holds {:02x?})",
                        read_range(e, r)
                    ));
                }
                Some(_) => false,
                None => {
                    set_started(e, Started::Until(frame + frames));
                    true
                }
            };
            if !matches(&read_range(e, r), &value, &mask) {
                return Ok(Step::Wait);
            }
            if shot {
                if first {
                    return Err("matched at its first check (its image may be gone)".into());
                }
                let path = words.get(5..).map(|w| w.join(" ")).unwrap_or_default();
                // the image of the update after which the bytes matched
                let shown = frame.saturating_sub(1);
                if let Ok(mut s) = e.shared().clock.script.lock()
                    && let Some(s) = s.as_mut()
                {
                    s.shots.push((path, shown));
                }
                return Ok(Step::Next(format!("ok update {shown}")));
            }
            Ok(Step::Next(format!("ok frame {frame}")))
        }
        "wait" => {
            let until = match started(e) {
                Some(Started::Until(u)) => u,
                _ => {
                    let u = frame + parse_u32(arg(1)?)?;
                    set_started(e, Started::Until(u));
                    u
                }
            };
            if frame >= until {
                Ok(Step::Next(format!("ok frame {frame}")))
            } else {
                Ok(Step::Wait)
            }
        }
        "press" => {
            let (release, until) = if let Some(Started::Press(r, u)) = started(e) {
                (r, u)
            } else {
                let buttons = parse_buttons(arg(1)?)?;
                let hold = parse_u32(arg(2)?)?;
                let gap = words.get(3).map_or(Ok(hold), |w| parse_u32(w))?;
                e.shared().clock.buttons.store(buttons, Ordering::Release);
                set_started(e, Started::Press(frame + hold, frame + hold + gap));
                (frame + hold, frame + hold + gap)
            };
            if frame >= release {
                e.shared().clock.buttons.store(0, Ordering::Release);
            }
            if frame >= until {
                Ok(Step::Next(format!("ok frame {frame}")))
            } else {
                Ok(Step::Wait)
            }
        }
        "loadsave" | "devsave" => load_step(e, frame, &words),
        "battle" => battle_request(e, &words),
        "cheat" => crate::cheat::Cheat::parse(&words[1..])
            .and_then(|c| crate::cheat::run(e, &c))
            .map(|s| Step::Next(format!("ok {s}"))),
        w if crate::battlekit::Run::is_command(w) => kit_step(e, frame, line),
        "key" => {
            let (release, until) = if let Some(Started::Key(r, u)) = started(e) {
                (r, u)
            } else {
                let codes = crate::harness::parse_key_codes(arg(1)?).map_err(str::to_owned)?;
                let hold = parse_u32(arg(2)?)?;
                let gap = words.get(3).map_or(Ok(hold), |w| parse_u32(w))?;
                let release = frame.checked_add(hold).ok_or("key hold frame overflow")?;
                // The raw up-state needs one update even with an explicit
                // zero gap, as the socket harness's deferred release does.
                let until = release
                    .checked_add(gap.max(1))
                    .ok_or("key gap frame overflow")?;
                if let Ok(mut s) = e.shared().clock.script.lock()
                    && let Some(s) = s.as_mut()
                {
                    s.hold_keys(&codes);
                }
                e.shared().clock.replay_keys.store(true, Ordering::Release);
                set_started(e, Started::Key(release, until));
                (release, until)
            };
            if let Ok(mut s) = e.shared().clock.script.lock()
                && let Some(s) = s.as_mut()
            {
                s.release_keys_at(frame, release);
            }
            if frame >= until {
                Ok(Step::Next(format!("ok frame {frame}")))
            } else {
                Ok(Step::Wait)
            }
        }
        "pin" => Ok(Step::Next(format!("ok {}", pin(e)))),
        "audiomark" => {
            let (turns, late) = e.shared().clock.fmod_turn_state();
            Ok(Step::Next(e.shared().audio.mark(
                arg(1)?,
                frame,
                turns,
                late,
            )))
        }
        "lockstep" | "trace" | "realtime" | "settings" | "calllog" => {
            Ok(Step::Next("ok (nothing to do here)".into()))
        }
        other => Err(format!("{other}: not supported in-process")),
    }
}

/// `battle <field> <group> <formation>`: the original's route (ffx-harness
/// `battle`): write the request, no walking.
fn battle_request(e: &mut Exec, words: &[&str]) -> Result<Step, String> {
    fn num<T: std::str::FromStr>(words: &[&str], i: usize) -> Result<T, String> {
        let w = words.get(i).ok_or("battle: missing argument")?;
        w.parse().map_err(|_| format!("battle: bad number {w:?}"))
    }
    let (field, group, formation): (u16, u8, u8) = (num(words, 1)?, num(words, 2)?, num(words, 3)?);
    crate::requests::ask_battle(e, field, group, formation)
        .map_err(|err| format!("battle: {err}"))?;
    Ok(Step::Next(format!(
        "ok battle {field}/{group}/{formation} requested"
    )))
}

/// `g_SaveData`'s map and previous map as the title proper has them
/// (`0x17`, `0x15c`), and the jump request.
const SAVE_DATA: u32 = 0x0112_ca90;
const JUMP_REQUEST: u32 = 0x0133_084c;
/// Updates the title proper runs before the load (as the Rust client).
const TITLE_SETTLE: u32 = 30;
/// Updates between Start taps, and how long one is held.
const TAP_EVERY: u32 = 24;
const TAP_HOLD: u32 = 3;

/// What `loadsave`/`devsave` does at one update.
#[derive(Debug, PartialEq, Eq)]
enum LoadPhase {
    /// The title is not up: Start held (true) or released.
    Tap(bool),
    /// The title proper ran at the frame; the load waits [`TITLE_SETTLE`]
    /// updates.
    Settle(u32),
    /// Load now (the title proper ran at the frame).
    Load(u32),
}

/// The pure part of [`load_step`]: `first` the update it began at, `ready`
/// the update the title proper was first seen at, `title` whether it is up
/// now.
fn load_phase(frame: u32, first: u32, ready: Option<u32>, title: bool) -> LoadPhase {
    let at = match ready {
        Some(r) => r,
        None if title => frame,
        None => return LoadPhase::Tap((frame - first) % TAP_EVERY < TAP_HOLD),
    };
    if frame < at + TITLE_SETTLE {
        LoadPhase::Settle(at)
    } else {
        LoadPhase::Load(at)
    }
}

/// `loadsave`/`devsave`: Start taps until the title proper runs, then the
/// load, retried while the game is not ready (docs/harness.md, "Loading
/// without the menus").
fn load_step(e: &mut Exec, frame: u32, words: &[&str]) -> Result<Step, String> {
    let arg = |i: usize| words.get(i).copied().ok_or("missing argument");
    let (limit, first, ready) = match started(e) {
        Some(Started::Load(l, f, r)) => (l, f, r),
        _ => {
            let l = frame + words.get(2).map_or(Ok(6000), |w| parse_u32(w))?;
            (l, frame, None)
        }
    };
    if frame > limit {
        e.shared().clock.buttons.store(0, Ordering::Release);
        return Err("the game never got ready to load".into());
    }
    let title =
        e.mem().read::<u32>(SAVE_DATA) == 0x015c_0017 && e.mem().read::<u32>(JUMP_REQUEST) == 0;
    let at = match load_phase(frame, first, ready, title) {
        LoadPhase::Tap(held) => {
            e.shared()
                .clock
                .buttons
                .store(if held { 0x800 } else { 0 }, Ordering::Release);
            set_started(e, Started::Load(limit, first, None));
            return Ok(Step::Wait);
        }
        LoadPhase::Settle(at) => {
            e.shared().clock.buttons.store(0, Ordering::Release);
            set_started(e, Started::Load(limit, first, Some(at)));
            return Ok(Step::Wait);
        }
        LoadPhase::Load(at) => at,
    };
    e.shared().clock.buttons.store(0, Ordering::Release);
    set_started(e, Started::Load(limit, first, Some(at)));
    let r = if words[0] == "devsave" {
        let n = i32::try_from(parse_u32(arg(1)?)?).map_err(|e| e.to_string())?;
        crate::devsave::load(e, n)
    } else {
        crate::harness::load_save(e, arg(1)?)
    };
    match r {
        Ok(s) => Ok(Step::Next(format!("ok {s}"))),
        // made a little after the first event
        Err(why) if why.contains("no save data manager") || why.contains("no event runs") => {
            Ok(Step::Wait)
        }
        Err(why) => Err(why),
    }
}

/// A battle-kit command ([`crate::battlekit`]): ticked at every boundary
/// until it is done.
fn kit_step(e: &mut Exec, frame: u32, line: &str) -> Result<Step, String> {
    let taken = e
        .shared()
        .clock
        .script
        .lock()
        .ok()
        .and_then(|mut s| s.as_mut().and_then(|s| s.kit.take()));
    let (mut run, mut pad) = match taken {
        Some(k) => k,
        None => (
            crate::battlekit::Run::parse(line, frame)?,
            crate::battlekit::PadState::default(),
        ),
    };
    let poll = run.tick(e, frame, &mut pad);
    match poll {
        crate::battlekit::Poll::Pending => {
            if let Ok(mut s) = e.shared().clock.script.lock()
                && let Some(s) = s.as_mut()
            {
                s.kit = Some((run, pad));
            }
            Ok(Step::Wait)
        }
        crate::battlekit::Poll::Done(r) => Ok(Step::Next(r)),
        crate::battlekit::Poll::Failed(why) => Err(why),
    }
}

/// `Sg_FrameSync`'s carries (`f32`).
const FRAME_SYNC_CARRY_60: u32 = 0x012f_b7f8;
const FRAME_SYNC_CARRY_30: u32 = 0x012f_b7fc;
/// `g_Vu0_R`, `g_Vu0_RSeeded`, and the pinned `R`.
const VU0_R: u32 = 0x00c0_a000;
const VU0_R_SEEDED: u32 = 0x00c8_f728;
const VU0_R_PINNED: u32 = 0x3f80_0000 | 0x0035_a5c3;
/// The title's water frame and draw count.
const TITLE_WATER_FRAME: u32 = 0x00cc_ba09;
const TITLE_WATER_DRAWS: u32 = 0x00cc_ba0a;
/// `g_AppStartTime`, `g_FrameLimiterLast`, `g_AtelPlayTimeLast`.
const APP_START_TIME: u32 = 0x00c9_0278;
const FRAME_LIMITER_LAST: u32 = 0x00cc_9d00;
const ATEL_PLAY_TIME_LAST: u32 = 0x0132_5b84;
/// The clock and the game time the pin sets.
const PINNED_CLOCK: f64 = 4096.0;
const PINNED_GAME_TIME: f64 = 64.0;
/// `g_FmodManager` (its `+0x20`: `FmodManager_tick`'s last period, `f64`
/// ms of `graphicGetTimeInMicroseconds`), `g_FfxFmodLastLoop`
/// (`FfxFmod_soundLoop`'s last run, `u64` us) and the tick's period
/// (`f64` ms, 1000 / 30).
const FMOD_MANAGER: u32 = 0x00ce_9010;
const FMOD_LAST_LOOP: u32 = 0x00ce_c168;
const FMOD_TICK_PERIOD: u32 = 0x00b4_c368;

/// `FfxFmod_soundLoop` runs when more than this many us passed since its
/// last run (`0x80e8`, an immediate in `0x007070d0`).
const FMOD_LOOP_GAP_US: u64 = 0x80e8;

/// FMOD's clock after a pin that moved the game time back to `now_ms`
/// (`FmodManager +0x20` at `tick_ms`, `FfxFmod_soundLoop`'s last run at
/// `last_us`): both moved back by the same whole number of tick periods,
/// the fewest after which the next turn finds a period gone by (`tick_ms`
/// at least one period before `now_ms`) and `soundLoop` due (its last run
/// more than [`FMOD_LOOP_GAP_US`] before). FMOD then mixes at the next
/// turn, in the same phase, as after a pin that moved the time on.
/// Without it `FmodManager_tick` waits until the game time is back where
/// it was (no `soundLoop`, so no `EventSystem::update`: every voice and
/// the movie's stream silent): about 90 s for a title reached at update
/// 4,400, as a headless Linux run reaches it (docs/host.md, "FMOD").
/// `None` when the time moved on.
#[must_use]
pub fn fmod_clock_after_pin(
    now_ms: f64,
    tick_ms: f64,
    last_us: u64,
    period_ms: f64,
) -> Option<(f64, u64)> {
    let behind = tick_ms - (now_ms - period_ms);
    // NaNs included: nothing to move
    if behind.is_nan() || behind <= 0.0 || period_ms.is_nan() || period_ms <= 0.0 {
        return None;
    }
    #[allow(clippy::cast_precision_loss)] // microseconds of game time
    let loop_behind = (last_us as f64 + FMOD_LOOP_GAP_US as f64 + 1.0) / 1000.0 - now_ms;
    let periods = (behind / period_ms)
        .ceil()
        .max((loop_behind / period_ms).ceil());
    let shift = periods * period_ms;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // > 0
    let shift_us = (shift * 1000.0).ceil() as u64;
    Some((tick_ms - shift, last_us.saturating_sub(shift_us)))
}
/// `rand`'s seed in the CRT's per-thread data.
const HOLDRAND: u32 = 0x14;

/// The harness's `pin` (`crates/ffx-hook/src/harness.rs`,
/// `pin_carried_state`): the time, the shaders' time, `Sg_FrameSync`'s
/// carries, `g_Vu0_R`, the title's water and the main thread's CRT seed.
pub(crate) fn pin(e: &mut Exec) -> String {
    let mut pinned = vec!["frame sync", "vu0 R", "title water"];
    let app = e.shared().clock.app.load(Ordering::Acquire);
    {
        let mut mem = e.mem();
        mem.write(FRAME_SYNC_CARRY_60, 0f32);
        mem.write(FRAME_SYNC_CARRY_30, 0f32);
        mem.write(VU0_R, VU0_R_PINNED);
        mem.write(VU0_R_SEEDED, 1u32);
        mem.write(TITLE_WATER_FRAME, 0u8);
        mem.write(TITLE_WATER_DRAWS, 0u8);
        if app != 0 {
            mem.write(app + 0x28, 0f32);
            let now = VIRTUAL_START + PINNED_CLOCK;
            let start = now - PINNED_GAME_TIME;
            e.shared().clock.set_skipped(PINNED_CLOCK);
            mem.write(APP_START_TIME, start);
            mem.write(FRAME_LIMITER_LAST, now - start);
            #[allow(clippy::cast_possible_truncation)] // the game's f32s
            let game_time = (now - start) as f32;
            mem.write(app + 0x20, game_time);
            mem.write(app + 0x3b0, 0f32);
            mem.write(app + 0x120, 0f32);
            #[allow(clippy::cast_possible_truncation)]
            let next = (now - start + FRAME) as f32;
            mem.write(app + 0x24, next - game_time);
            mem.write(ATEL_PLAY_TIME_LAST, game_time);
            pinned.push("time");
            pinned.push("global time");
            let manager: u32 = mem.read(FMOD_MANAGER);
            if manager != 0 {
                let tick: f64 = mem.read(manager + 0x20);
                let last: u64 = mem.read(FMOD_LAST_LOOP);
                let period: f64 = mem.read(FMOD_TICK_PERIOD);
                if let Some((tick, last)) =
                    fmod_clock_after_pin(PINNED_GAME_TIME * 1000.0, tick, last, period)
                {
                    mem.write(manager + 0x20, tick);
                    mem.write(FMOD_LAST_LOOP, last);
                    pinned.push("FMOD's clock");
                }
            }
        }
    }
    // the game's `rand` is always the Rust side's (`exec::RUST_WITH_DLLS`):
    // its state is this thread's, the main thread's here (m5 gates: without
    // the player's DLLs, as `ffx-rust.exe` runs, nothing was pinned, and the
    // reply had no "main CRT seed")
    e.crt.rand = 1;
    // the DLL's own, for its own callers
    let getptd = e
        .shared()
        .dll("MSVCR110.dll")
        .and_then(|d| d.exports.get("_getptd").copied());
    if let Some(f) = getptd
        && let Ok(ptd) = e.call_cdecl(f, &[])
        && ptd != 0
    {
        e.mem().write(ptd + HOLDRAND, 1u32);
    }
    pinned.push("main CRT seed");
    pinned.join(", ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// m5 gates (2026-11-15): `pin` resets the main thread's `rand` (the
    /// Rust side's state, which the game's import always reaches), with or
    /// without the player's DLLs. Needs `FFX_GAME_DIR`.
    #[test]
    fn pin_resets_the_main_threads_rand() {
        let Some(dir) = std::env::var_os("FFX_GAME_DIR") else {
            eprintln!("FFX_GAME_DIR is not set; skipping");
            return;
        };
        let mut e = crate::boot(&std::path::Path::new(&dir).join("FFX.exe")).unwrap();
        e.crt.rand = 0x1234_5678;
        let reply = pin(&mut e);
        assert_eq!(e.crt.rand, 1);
        assert!(reply.ends_with("main CRT seed"), "{reply}");
    }

    #[test]
    fn ranges_values_and_buttons_parse_as_the_harness_reads_them() {
        let r = parse_range("0x01325d94:4").unwrap();
        assert_eq!((r.addr, r.deref, r.off, r.len), (0x0132_5d94, false, 0, 4));
        let r = parse_range("*0x023c44e4+0x4d4:16").unwrap();
        assert_eq!(
            (r.addr, r.deref, r.off, r.len),
            (0x023c_44e4, true, 0x4d4, 16)
        );
        assert!(parse_range("0x10").is_err());
        assert_eq!(hex_bytes("6c000000").unwrap(), [0x6c, 0, 0, 0]);
        // the boot replay's count window: 108..111 match, 112 does not
        let value = hex_bytes("6c000000").unwrap();
        let mask = hex_bytes("fcffffff").unwrap();
        assert!(matches(&111u32.to_le_bytes(), &value, &mask));
        assert!(!matches(&112u32.to_le_bytes(), &value, &mask));
        assert_eq!(parse_buttons("start").unwrap(), 0x800);
        assert_eq!(parse_buttons("cross+up").unwrap(), 0x1040);
        assert!(parse_buttons("jump").is_err());
        assert_eq!(
            crate::harness::parse_key_codes("1c,0x39").unwrap(),
            [0x1c, 0x39]
        );
        assert_eq!(crate::harness::parse_key_codes("1c,zz"), Err("bad key"));
    }

    #[test]
    fn a_pin_back_in_time_moves_fmods_clock_back_by_whole_periods() {
        let p = 1000.0 / 30.0;
        // the headless probe: the title at update 4,640, FMOD's last
        // period at 154,866.67 ms, the pin to 64 s
        let (tick, last) = fmod_clock_after_pin(64_000.0, 154_866.666_666_665_96, 154_888_066, p)
            .expect("moved back");
        let behind = 64_000.0 - tick;
        // a period gone by at the next turn (two here: the last soundLoop
        // ran 21 ms into its period)
        assert!((p..3.0 * p).contains(&behind), "{behind}");
        // the same phase: a whole number of periods
        let periods = (154_866.666_666_665_96 - tick) / p;
        assert!((periods - periods.round()).abs() < 1e-6, "{periods}");
        // the last soundLoop by as much, so its next one is due too
        let gap = 64_000_000 - last;
        assert!(
            gap > FMOD_LOOP_GAP_US && gap < FMOD_LOOP_GAP_US + 33_334,
            "{gap}"
        );
        // a pin that moves the time on, or leaves FMOD a period behind,
        // changes nothing
        assert_eq!(fmod_clock_after_pin(64_000.0, 9_700.0, 9_700_000, p), None);
        assert_eq!(fmod_clock_after_pin(64_000.0, 64_000.0 - p, 1, p), None);
        assert!(fmod_clock_after_pin(64_000.0, 64_000.0 - p + 0.001, 1, p).is_some());
        assert_eq!(fmod_clock_after_pin(64_000.0, f64::NAN, 1, p), None);
        // a last run nearer than the shift: 0, not a wrap
        assert_eq!(
            fmod_clock_after_pin(64_000.0, 100_000.0, 5, p).map(|r| r.1),
            Some(0)
        );
    }

    #[test]
    fn comments_and_blank_lines_are_not_commands() {
        let s = Script::new("# a comment\n\nwaitfor 0x10:4 01000000 # why\n  press start 3 0\n");
        assert_eq!(s.lines, ["waitfor 0x10:4 01000000", "press start 3 0"]);
        assert!(!s.done());
    }

    #[test]
    fn load_taps_start_until_the_title_then_settles_then_loads() {
        // before the title: Start held for TAP_HOLD updates of every TAP_EVERY
        assert_eq!(load_phase(100, 100, None, false), LoadPhase::Tap(true));
        assert_eq!(
            load_phase(100 + TAP_HOLD, 100, None, false),
            LoadPhase::Tap(false)
        );
        assert_eq!(
            load_phase(100 + TAP_EVERY, 100, None, false),
            LoadPhase::Tap(true)
        );
        // the title shows: its first update starts the settle
        assert_eq!(load_phase(200, 100, None, true), LoadPhase::Settle(200));
        // later updates keep that first update, even if the title flickers
        assert_eq!(
            load_phase(210, 100, Some(200), false),
            LoadPhase::Settle(200)
        );
        assert_eq!(
            load_phase(200 + TITLE_SETTLE - 1, 100, Some(200), true),
            LoadPhase::Settle(200)
        );
        assert_eq!(
            load_phase(200 + TITLE_SETTLE, 100, Some(200), true),
            LoadPhase::Load(200)
        );
    }

    #[test]
    fn key_holds_release_at_the_release_frame() {
        let mut s = Script::default();
        s.hold_keys(&[0x1c, 0x39]);
        s.release_keys_at(9, 10);
        assert_eq!(s.held_keys, [0x1c, 0x39]);
        s.release_keys_at(10, 10);
        assert!(s.held_keys.is_empty());
    }
}
