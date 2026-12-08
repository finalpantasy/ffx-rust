//! FMOD's 40 imports (`fmod_event.dll` 17, `fmodex.dll` 23) on the Rust
//! mixer (docs/host.md, "FMOD"): the same engine the hooked game's
//! `FFX_RUST_AUDIO=1` drives (`crates/ffx-hook/src/rust_audio.rs`,
//! [`ffx_sound::replay::Engine`], checked sample for sample against FMOD's
//! captures by the audio gate), with the same calls.
//!
//! - The objects the game calls through vtables (`EventProject`,
//!   `EventGroup`) are 8-byte blocks on the arena heap whose vtables hold
//!   traps (`Shared::add_trap`); event, channel and sound handles are
//!   numbers the game never reads through.
//! - Files are read through the game's own file callbacks
//!   (`System::setFileSystem`, run in Unicorn), so the VBF archive and mods
//!   work as with FMOD.
//! - Each `EventSystem::update` mixes one 1,600-frame block (one FMOD tick
//!   of game time: the clock is virtual, `crate::clock`) and raises the end
//!   callbacks where FMOD does.
//! - The output: none (the null output: the blocks are counted), or with
//!   `--audio-wav FILE` (`Options::audio_wav`) the mix in FMOD's WAV writer
//!   format, as the audio gate's captures (`FFX_AUDIO_WAV`).
//! - The movie's user stream (`createSound` with `FMOD_OPENUSER`) is
//!   mixed from the game's read callback ([`movie`]).

use std::cell::Cell;
use std::collections::HashMap;
use std::io::Write as _;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use ffx_bridge::Mem as _;
use ffx_sound::mixer::BLOCK;
use ffx_sound::replay::{Call, Engine, Files};

use crate::exec::{Exec, Shared, Trap};

mod movie;

/// Starts the platform's device output once
/// (`crate::platform::Platform::audio_start`; on Windows WASAPI, shared
/// mode, the hook's `rust_audio_out.rs`). Off on the virtual clock (a
/// harness game, a test: the mix would reach the speakers at the run's
/// speed, too fast and broken up; the hook keeps it off there too) and in
/// harness games, unless `FFX_RUST_AUDIO_OUT=1`; off with `--audio-wav`.
/// Whether it was asked to start (the mix is FMOD's stereo one then,
/// whether or not the platform has a device).
fn start_device(wav: bool, real_clock: bool) -> bool {
    let env = |n: &str| std::env::var(n).unwrap_or_default();
    let harness = !env("FFX_HARNESS").is_empty();
    if !device_wanted(wav, real_clock, harness, &env("FFX_RUST_AUDIO_OUT")) {
        return false;
    }
    crate::platform::get().audio_start();
    true
}

/// [`start_device`]'s rule: no device with a capture file; on the virtual
/// clock or in a harness game only when `out` (`FFX_RUST_AUDIO_OUT`) is
/// `1`.
fn device_wanted(wav: bool, real_clock: bool, harness: bool, out: &str) -> bool {
    !wav && ((real_clock && !harness) || out == "1")
}

/// Frames the feeder keeps queued for the device by default: the device's
/// prefill (it starts, and starts again after an underrun, at 4,800) and
/// one block more. A platform may ask for another target
/// ([`crate::platform::Platform::audio_target`]).
pub const FEED_TARGET: usize = 4800 + BLOCK;
/// How often the feeder looks.
const FEED_PERIOD: std::time::Duration = std::time::Duration::from_millis(4);
/// Blocks the feeder mixes at most per look on the wall clock (no device):
/// a longer stall skips that time, as the device would underrun.
const FEED_CATCH_UP: u64 = 4;

/// Blocks to mix now, by the device's queue (`queued` frames, while the
/// device runs) or else by the wall clock (`elapsed` frames since the
/// feeder started, `mixed` blocks so far). Returns the blocks and how
/// many to count as skipped (wall clock only).
#[must_use]
pub fn feed_due(queued: Option<usize>, elapsed: u64, mixed: u64) -> (u64, u64) {
    feed_due_to(FEED_TARGET, queued, elapsed, mixed)
}

/// [`feed_due`] with the device's queue kept at `target` frames.
#[must_use]
pub fn feed_due_to(target: usize, queued: Option<usize>, elapsed: u64, mixed: u64) -> (u64, u64) {
    let block = BLOCK as u64;
    match queued {
        Some(q) => ((target.saturating_sub(q)).div_ceil(BLOCK) as u64, 0),
        None => {
            let due = (elapsed / block).saturating_sub(mixed);
            (due.min(FEED_CATCH_UP), due.saturating_sub(FEED_CATCH_UP))
        }
    }
}

/// The real-time mix (a player's run: the device on and the real clock,
/// no capture): as FMOD's own mixer, which runs on its own thread and
/// follows the device, this thread mixes block after block as the
/// device's queue needs them ([`feed_due`]), whatever the `FmodManager`
/// thread's ticks do. `EventSystem::update` then only hands the game the
/// callbacks and movie reads the blocks raised. The ticks paced the mix
/// before: one block per `EventSystem::update`, so every tick the game's
/// thread missed (its `FmodManager_tick` skips periods it is late for)
/// was 33 ms of sound the device never got, and it played in bursts
/// between underruns (2026-11-15, m5-player-io: 75 % of the blocks in a
/// player's run on Windows, 90 % headless).
fn feeder(shared: &std::sync::Weak<crate::exec::Shared>) {
    let start = std::time::Instant::now();
    let mut mixed = 0u64;
    let mut skipped = 0u64;
    let mut report = std::time::Instant::now();
    loop {
        std::thread::sleep(FEED_PERIOD);
        let Some(shared) = shared.upgrade() else {
            return;
        };
        if shared.sync.stopping() {
            return;
        }
        let device = crate::platform::get();
        let queued = device.audio_running().then(|| device.audio_queued());
        let target = device.audio_target();
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // >= 0
        let elapsed = (start.elapsed().as_secs_f64() * 48_000.0) as u64;
        let (due, skip) = feed_due_to(target, queued, elapsed, mixed + skipped);
        skipped += skip;
        for _ in 0..due {
            let asked = std::time::Instant::now();
            let Ok(mut g) = shared.audio.state.lock() else {
                return;
            };
            let waited = asked.elapsed();
            if waited >= std::time::Duration::from_millis(50) {
                crate::log::note(&format!(
                    "fmod: feeder waited {} ms for the mixer",
                    waited.as_millis()
                ));
            }
            let Some(s) = g.as_mut() else { break };
            let block = mix_block(s);
            drop(g);
            device.audio_push(&block);
            shared.audio.blocks.fetch_add(1, Ordering::AcqRel);
            mixed += 1;
        }
        if report.elapsed() >= std::time::Duration::from_secs(10) {
            report = std::time::Instant::now();
            crate::log::note(&format!(
                "fmod: feeder: {mixed} blocks mixed, {skipped} skipped, {} queued, {} underruns",
                device.audio_queued(),
                device.audio_underruns()
            ));
        }
    }
}

/// Mixes one block (one FMOD update): the voices, the movie's stream; the
/// callbacks it raised and the movie chunks to read are kept for the next
/// `EventSystem::update`.
fn mix_block(s: &mut State) -> Vec<f32> {
    s.engine.update_frames(BLOCK);
    let mut block = std::mem::take(&mut s.engine.out);
    s.reads += s.movie.as_mut().map_or(0, |m| m.mix(&mut block));
    let due = s.engine.callbacks().to_vec();
    s.due.extend(due);
    s.updates += 1;
    block
}
use crate::imports::{ImportFn, a};
use crate::table::{Args, Conv, Ret};

const OK: u32 = 0;
/// `FMOD_ERR_INVALID_PARAM`.
const ERR_PARAM: u32 = 0x25;
/// `FMOD_ERR_EVENT_NOTFOUND` (the game tests 0x59 for it: "voiceRead:
/// mVoiceEvent not find!").
const ERR_EVENT_NOT_FOUND: u32 = 0x59;
/// `FMOD_ERR_FILE_NOTFOUND`.
const ERR_FILE_NOT_FOUND: u32 = 0x17;
/// Where the game's sound files are, as it names them to FMOD.
const ROOT: &str = "../../../FFX_Data/GameData/PS3Data/Sound_PC/";

thread_local! {
    /// The executor of the import running on this thread, for the file
    /// callbacks the engine reaches while it runs ([`with_exec`]).
    static EXEC: Cell<*mut Exec> = const { Cell::new(std::ptr::null_mut()) };
}

/// Runs `f` with `e` reachable from [`GameFiles`] on this thread.
fn with_exec<T>(e: &mut Exec, f: impl FnOnce() -> T) -> T {
    let before = EXEC.with(|c| c.replace(std::ptr::from_mut(e)));
    let r = f();
    EXEC.with(|c| c.set(before));
    r
}

/// The game's file callbacks (`FmodFile_open/close/read/seek`, stdcall).
#[derive(Debug, Clone, Copy, Default)]
struct GameFiles {
    open: u32,
    close: u32,
    read: u32,
    seek: u32,
}

impl GameFiles {
    /// `len` bytes from `at` (all from `at` with `None`) of a file below
    /// `Sound_PC/`, through the callbacks.
    fn range(self, path: &str, at: usize, len: Option<usize>) -> Option<Vec<u8>> {
        if self.open == 0 {
            return None;
        }
        let p = EXEC.with(Cell::get);
        if p.is_null() {
            return None;
        }
        // SAFETY: set by `with_exec` from the `&mut Exec` of the import
        // running on this thread, which does not touch it until the engine
        // call that got here returns.
        let e = unsafe { &mut *p };
        let name = format!("{ROOT}{path}\0");
        let scratch = e.alloc(u32::try_from(name.len()).ok()? + 16);
        if scratch == 0 {
            return None;
        }
        let out = scratch + u32::try_from(name.len()).ok()?.next_multiple_of(4);
        let mut mem = e.mem_owned();
        mem.write_bytes(scratch, name.as_bytes());
        mem.write_bytes(out, &[0u8; 12]);
        let r = e.call_stdcall(self.open, &[scratch, 0, out, out + 4, out + 8]);
        let (size, handle, user): (u32, u32, u32) =
            (mem.read(out), mem.read(out + 4), mem.read(out + 8));
        if r.ok() != Some(0) {
            e.release(scratch);
            return None;
        }
        let len = len.unwrap_or((size as usize).saturating_sub(at));
        let mut buf = vec![0u8; len];
        let chunk = 1u32 << 20;
        let block = e.alloc(chunk + 4);
        let mut done = 0usize;
        let mut ok = block != 0
            && e.call_stdcall(self.seek, &[handle, u32::try_from(at).ok()?, user])
                .ok()
                == Some(0);
        while ok && done < len {
            let want = u32::try_from((len - done).min(chunk as usize)).unwrap_or(0);
            mem.write(block + chunk, 0u32);
            let r = e
                .call_stdcall(self.read, &[handle, block, want, block + chunk, user])
                .unwrap_or(u32::MAX);
            let got = mem.read::<u32>(block + chunk).min(want) as usize;
            mem.read_bytes(block, &mut buf[done..done + got]);
            done += got;
            ok = (r == 0 || r == 0x16) && got > 0;
        }
        let _ = e.call_stdcall(self.close, &[handle, user]);
        if block != 0 {
            e.release(block);
        }
        e.release(scratch);
        buf.truncate(done);
        Some(buf)
    }
}

/// The engine's files: the game's callbacks.
struct SharedFiles(Arc<Mutex<GameFiles>>);

impl Files for SharedFiles {
    fn read(&mut self, path: &str) -> Option<Arc<Vec<u8>>> {
        let f = *self.0.lock().ok()?;
        f.range(path, 0, None).map(Arc::new)
    }
    fn read_range(&mut self, path: &str, at: usize, len: usize) -> Option<Vec<u8>> {
        let f = *self.0.lock().ok()?;
        f.range(path, at, Some(len)).filter(|b| b.len() == len)
    }
}

struct State {
    engine: Engine<SharedFiles>,
    files: Arc<Mutex<GameFiles>>,
    next: u32,
    callbacks: HashMap<u32, (u32, u32)>,
    sounds: HashMap<u32, String>,
    subsounds: HashMap<u32, (u32, u32)>,
    movie: Option<movie::Movie>,
    /// Movie chunks to read after the blocks mixed.
    reads: usize,
    /// The end callbacks the blocks mixed raised, `(event, type)`, for
    /// the next `EventSystem::update`.
    due: Vec<(u32, u32)>,
    /// The feeder mixes ([`feeder`]), not `EventSystem::update`.
    fed: bool,
    wav: Option<std::fs::File>,
    /// Blocks mixed.
    updates: u64,
    /// The project and group vtables (arena), once made.
    project_vt: u32,
    group_vt: u32,
}

impl State {
    fn handle(&mut self) -> u32 {
        self.next += 1;
        (self.next << 8) | 1
    }
    fn call(
        &mut self,
        function: &str,
        args: &[u32],
        outs: &[(usize, u32)],
        strings: &[(usize, String)],
    ) {
        self.engine.call(&Call {
            frame: 0,
            function: function.to_owned(),
            args: args.to_vec(),
            result: 0,
            outs: outs.to_vec(),
            strings: strings.to_vec(),
        });
    }
}

/// The mixer's state (`Shared::audio`).
#[derive(Default)]
pub struct Audio {
    /// Keep game-facing commands ordered across wave preparation. The feeder
    /// only needs `state`, so it can mix while guest file callbacks run.
    commands: Mutex<()>,
    state: Mutex<Option<State>>,
    /// Where the mix goes (`--audio-wav`), set before the run.
    pub wav: Mutex<Option<std::path::PathBuf>>,
    /// `<wav>.marks` ([`Audio::capture`]): where the harness's
    /// `audiomark`s fall in the WAV.
    marks: Mutex<Option<std::fs::File>>,
    /// Blocks mixed ([`BLOCK`] frames each): the mixer's sample clock is
    /// this times [`BLOCK`], FMOD's `System::getDSPClock` after as many
    /// `EventSystem::update`s.
    blocks: AtomicU64,
    /// The capture's mixer waits for the map's load: `EventSystem::update`
    /// mixes nothing and counts nothing until [`Audio::release`] (the
    /// harness's `loadsave` and `devsave`). See [`Audio::capture`].
    held: AtomicBool,
}

impl std::fmt::Debug for Audio {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("audio::Audio")
    }
}

impl Audio {
    /// The audio capture (docs/harness.md, "Audio capture"): the mix goes
    /// to the WAV file `wav` (FMOD's WAV writer format, as the hook's
    /// `FFX_AUDIO_WAV` capture writes it) and `<wav>.marks` beside it
    /// gets the format line and, later, one line per [`Audio::mark`].
    /// Call before the run.
    ///
    /// With `FFX_AUDIO_HOLD=1` under a harness, the mixer is held until the
    /// harness loads a save or the `audiomark start` ([`Audio::release`]),
    /// and without it the mixer runs from the start. The original's FMOD
    /// `EventSystem::update` ran in two modes at the start of a `load
    /// direct` capture (docs/harness.md, "Where the original's mixer
    /// starts"): in one the first update came at the boundary of the load,
    /// after the boot and the title ran without one (`updates 1` at the
    /// start mark, sample 1,600); in the other, an update every frame from
    /// the boot on, which leaves the title's sounds and the load's fade-in
    /// mid-phase at the mark by as many blocks as the boot took frames (158
    /// to 163 in six menu-browse runs), so two runs of it never agree
    /// sample for sample. The hold makes the original start in the first
    /// mode and the port does the same. Five of the six references
    /// (menu-browse, battle-attack, event-besaid, movie-fmv, battle-shout)
    /// were recorded with the hold on, 2026-12-02, each pair of original
    /// runs agreeing sample for sample; the older every-frame references
    /// of event-besaid, movie-fmv and battle-shout are replaced.
    /// battle-ifrit has none (its save slot is missing).
    ///
    /// # Errors
    /// When the marks file can't be made.
    pub fn capture(&self, wav: &std::path::Path) -> std::io::Result<()> {
        // opt-in (`FFX_AUDIO_HOLD=1`, which `run-all.sh --audio` sets): a
        // capture that never loads a save would stay silent
        let hold = std::env::var("FFX_AUDIO_HOLD").is_ok_and(|v| v == "1");
        self.capture_held(wav, hold && crate::harness::active())
    }

    fn capture_held(&self, wav: &std::path::Path, hold: bool) -> std::io::Result<()> {
        if let Ok(mut w) = self.wav.lock() {
            *w = Some(wav.to_owned());
        }
        self.held.store(hold, Ordering::Release);
        let mut name = wav.as_os_str().to_owned();
        name.push(".marks");
        let mut f = std::fs::File::create(std::path::PathBuf::from(name))?;
        f.write_all(marks_header(&wav.display().to_string()).as_bytes())?;
        if let Ok(mut m) = self.marks.lock() {
            *m = Some(f);
        }
        Ok(())
    }

    /// The harness's `audiomark <name>` at `frame` (the main thread held at
    /// that boundary, so the `FmodManager` thread waits for its turn and
    /// the mixer's clock is the same in every run): the hook's marks line,
    /// written to the marks file when there is one, and its reply.
    /// `turns`: FMOD ticks in turns ([`crate::clock::Clock::fmod_turn_state`]),
    /// `late`: turns the boundary gave up waiting for.
    pub fn mark(&self, name: &str, frame: u32, turns: bool, late: u32) -> String {
        // the window starts here: a mixer still held would count nothing in it
        if name == "start" {
            self.release();
        }
        let blocks = self.blocks.load(Ordering::Acquire);
        self.mark_line(&mark_line(name, frame, blocks, late, turns));
        mark_reply(frame, blocks, late)
    }

    /// The harness loaded a save or marked `start`: the held mixer ([`Audio::capture`]) runs
    /// from the next `EventSystem::update` on.
    pub fn release(&self) {
        self.held.store(false, Ordering::Release);
    }

    /// Whether the mixer is held ([`Audio::capture`]).
    #[must_use]
    pub fn is_held(&self) -> bool {
        self.held.load(Ordering::Acquire)
    }

    /// A turn the boundary gave up waiting for (the hook's `late` line).
    pub fn note_late(&self, frame: u32) {
        self.mark_line(&format!("late frame {frame}"));
    }

    fn mark_line(&self, line: &str) {
        if let Ok(mut m) = self.marks.lock()
            && let Some(f) = m.as_mut()
        {
            let _ = writeln!(f, "{line}");
            let _ = f.flush();
        }
    }

    /// Blocks mixed and calls the engine did not follow.
    #[must_use]
    pub fn summary(&self) -> Option<(u64, Vec<(String, u32)>)> {
        let s = self.state.lock().ok()?;
        let s = s.as_ref()?;
        let mut ignored: Vec<_> = s
            .engine
            .ignored
            .iter()
            .map(|(k, v)| (k.clone(), *v))
            .collect();
        ignored.sort();
        Some((s.updates, ignored))
    }
}

/// Runs `f` on the state (made on first use).
fn with<T>(e: &mut Exec, f: impl FnOnce(&mut State) -> T) -> Option<T> {
    let shared = Arc::clone(e.shared());
    let _command = shared.audio.commands.lock().ok()?;
    with_state(&shared, e, f)
}

fn with_state<T>(shared: &Arc<Shared>, e: &mut Exec, f: impl FnOnce(&mut State) -> T) -> Option<T> {
    let mut guard = shared.audio.state.lock().ok()?;
    if guard.is_none() {
        let files = Arc::new(Mutex::new(GameFiles::default()));
        let wav = shared
            .audio
            .wav
            .lock()
            .ok()
            .and_then(|w| w.clone())
            .and_then(|p| wav_file(&p));
        let device = start_device(wav.is_some(), e.shared().clock.is_real());
        let mut fed = device && e.shared().clock.is_real();
        if fed {
            let weak = Arc::downgrade(shared);
            let spawned = std::thread::Builder::new()
                .name("ffx-rust-audio-feeder".into())
                .spawn(move || feeder(&weak));
            if let Err(err) = spawned {
                fed = false;
                crate::log::note(&format!("fmod: no feeder thread: {err}"));
            }
        }
        let mut engine = Engine::new(SharedFiles(Arc::clone(&files)));
        // the device: FMOD's stereo speaker mode (pans, mono waves on both
        // sides); the capture and harness games keep the raw one
        engine.stereo = device;
        // FFX_HOST_EVENT_TRACE=1: every FMOD Designer event the game starts,
        // ends or asks for and does not find, as notes (docs/voice-language.md)
        if std::env::var_os("FFX_HOST_EVENT_TRACE").is_some() {
            engine.trace = Some(Vec::new());
        }
        *guard = Some(State {
            engine,
            files,
            next: 0x100,
            callbacks: HashMap::new(),
            sounds: HashMap::new(),
            subsounds: HashMap::new(),
            movie: None,
            reads: 0,
            due: Vec::new(),
            fed,
            wav,
            updates: 0,
            project_vt: 0,
            group_vt: 0,
        });
    }
    let s = guard.as_mut()?;
    Some(with_exec(e, || f(s)))
}

fn indexed_event(e: &mut Exec, group: u32, index: u32) -> Option<u32> {
    let shared = Arc::clone(e.shared());
    let _command = shared.audio.commands.lock().ok()?;
    let (handle, plan) = with_state(&shared, e, |state| {
        let handle = state.handle();
        let plan = state
            .engine
            .plan_indexed_event(group, index)
            .map(|plan| (plan, SharedFiles(Arc::clone(&state.files))));
        (handle, plan)
    })?;
    if let Some((plan, mut files)) = plan {
        let prepared = with_exec(e, || plan.prepare(&mut files));
        with_state(&shared, e, |state| {
            state.engine.install_indexed_event(prepared, handle)
        })?;
    }
    Some(handle)
}

/// The marks file's first lines: the hook's header and the format FMOD's
/// WAV writer runs with under the capture (48 kHz, `PCMFLOAT` (5), 2
/// channels, 32 bits, blocks of [`BLOCK`], output `WAVWRITER_NRT` (5)).
fn marks_header(wav: &str) -> String {
    format!(
        "# audiomarks 1 {wav}\nformat rate 48000 format 5 channels 2 bits 32 block {BLOCK} output 5 init 0x0\n"
    )
}

/// One `audiomark` line, as the hook writes it (`free`: the hook's free
/// FMOD ticks; the clock here gives none).
fn mark_line(name: &str, frame: u32, blocks: u64, late: u32, turns: bool) -> String {
    format!(
        "mark {name} frame {frame} sample {} updates {blocks} free 0 late {late} turns {turns}",
        blocks * BLOCK as u64
    )
}

/// The reply to `audiomark`, as the hook's.
fn mark_reply(frame: u32, blocks: u64, late: u32) -> String {
    format!(
        "ok frame {frame} sample {} updates {blocks} free 0 late {late}",
        blocks * BLOCK as u64
    )
}

/// A WAV file in FMOD's writer format: float, 2 channels, 48 kHz, sizes 0.
fn wav_file(p: &std::path::Path) -> Option<std::fs::File> {
    let mut f = std::fs::File::create(p).ok()?;
    let mut h = Vec::new();
    h.extend_from_slice(b"RIFF");
    h.extend_from_slice(&0x38u32.to_le_bytes());
    h.extend_from_slice(b"WAVEfmt ");
    h.extend_from_slice(&0x28u32.to_le_bytes());
    h.extend_from_slice(&3u16.to_le_bytes());
    h.extend_from_slice(&2u16.to_le_bytes());
    h.extend_from_slice(&48_000u32.to_le_bytes());
    h.extend_from_slice(&(48_000u32 * 8).to_le_bytes());
    h.extend_from_slice(&8u16.to_le_bytes());
    h.extend_from_slice(&32u16.to_le_bytes());
    h.extend_from_slice(&[0u8; 24]);
    h.extend_from_slice(b"data");
    h.extend_from_slice(&0u32.to_le_bytes());
    f.write_all(&h).ok()?;
    Some(f)
}

fn put<T: ffx_bridge::Value>(e: &Exec, p: u32, v: T) {
    if p != 0 {
        e.mem().write(p, v);
    }
}

fn cstr(e: &Exec, p: u32) -> Option<String> {
    if p == 0 {
        return None;
    }
    let mem = e.mem();
    let mut b = Vec::new();
    let mut at = p;
    while b.len() < 4096 {
        let c: u8 = mem.read(at);
        if c == 0 {
            break;
        }
        b.push(c);
        at += 1;
    }
    Some(String::from_utf8_lossy(&b).into_owned())
}

// ---- the objects (vtables of traps) ----------------------------------------

/// Project and group vtables: slot count, and each slot's stack words
/// (`this` included); the unlisted slots take `this` only and return OK.
const PROJECT_SLOTS: usize = 14;
const GROUP_SLOTS: usize = 18;
const KIND_PROJECT: u32 = 1;
const KIND_GROUP: u32 = 2;

fn slot_words(kind: u32, slot: usize) -> usize {
    match (kind, slot) {
        (KIND_PROJECT, 1 | 9) => 2,
        (KIND_PROJECT, 2) | (KIND_GROUP, 8 | 9) => 4,
        (KIND_GROUP, 1 | 2) => 3,
        _ => 1,
    }
}

/// Makes the two vtables in the arena: a slot table and an `int3` per
/// slot, each a trap running [`object_method`].
fn vtables(e: &mut Exec) -> (u32, u32) {
    let Ok(at) = e.map_region(0x1_0000, "FMOD vtables") else {
        return (0, 0);
    };
    let arena = Arc::clone(e.arena());
    let mut mem = e.mem();
    let mut stub = at + 0x400;
    let mut out = [0u32; 2];
    for (i, (kind, n)) in [(KIND_PROJECT, PROJECT_SLOTS), (KIND_GROUP, GROUP_SLOTS)]
        .into_iter()
        .enumerate()
    {
        let table = at + 0x100 * u32::try_from(i).unwrap_or(0);
        out[i] = table;
        for slot in 0..n {
            mem.write(table + 4 * u32::try_from(slot).unwrap_or(0), stub);
            mem.write(stub, 0xccu8);
            e.shared().add_trap(
                stub,
                Trap {
                    run: object_method,
                    tag: (kind << 8) | u32::try_from(slot).unwrap_or(0),
                    conv: Conv::Stdcall,
                    words: slot_words(kind, slot),
                },
            );
            stub += 1;
        }
    }
    drop(arena);
    (out[0], out[1])
}

/// A project or group object: `{vtable, project}` on the heap.
fn object(e: &mut Exec, kind: u32, project: u32) -> u32 {
    let vt = with(e, |s| {
        if kind == KIND_PROJECT {
            s.project_vt
        } else {
            s.group_vt
        }
    })
    .unwrap_or(0);
    let vt = if vt == 0 {
        let (p, g) = vtables(e);
        with(e, |s| {
            s.project_vt = p;
            s.group_vt = g;
        });
        if kind == KIND_PROJECT { p } else { g }
    } else {
        vt
    };
    let o = e.alloc(8);
    if o != 0 {
        let mut mem = e.mem();
        mem.write(o, vt);
        mem.write(o + 4, project);
    }
    o
}

fn object_method(e: &mut Exec, tag: u32, args: &Args) -> Ret {
    let w = |i: usize| args.stack.get(i).copied().unwrap_or(0);
    let this = w(0);
    let r = match (tag >> 8, (tag & 0xff) as usize) {
        (KIND_PROJECT, 0) => {
            with(e, |s| s.call("EventProjectI::release", &[this], &[], &[]));
            OK
        }
        (KIND_PROJECT, 1) => {
            let n = with(e, |s| s.engine.playing_events(this)).unwrap_or(0);
            put(e, w(1) + 0x114, n);
            OK
        }
        (KIND_PROJECT, 2) => {
            let Some(name) = cstr(e, w(1)) else {
                return Ret::eax(ERR_PARAM);
            };
            let g = object(e, KIND_GROUP, this);
            with(e, |s| {
                s.call("EventProjectI::getGroup", &[this], &[(3, g)], &[(1, name)]);
            });
            put(e, w(3), g);
            OK
        }
        (KIND_PROJECT, 9) => {
            with(e, |s| {
                s.call("EventProjectI::stopAllEvents", &[this], &[], &[]);
            });
            OK
        }
        (KIND_GROUP, 2) => {
            let ev = w(1);
            with(e, |s| s.call("Event::stop", &[ev, 1], &[], &[]));
            OK
        }
        (KIND_GROUP, 8) => {
            let Some(name) = cstr(e, w(1)) else {
                return Ret::eax(ERR_PARAM);
            };
            // FMOD answers a name the group does not hold with
            // FMOD_ERR_EVENT_NOTFOUND and leaves the event pointer alone:
            // the game prints "voiceRead: mVoiceEvent not find!", has no
            // event, and a voice nobody can hear is not waited for
            // (FmodVoice_start with no event: not playing). A handle for
            // an event that was never there made it a playing voice with
            // no length until its first update cleared it.
            let found = with(e, |s| {
                let missing = s.engine.has_event_named(this, &name) == Some(false);
                let h = (!missing).then(|| s.handle());
                s.call(
                    "EventGroupI::getEvent",
                    &[this],
                    &[(3, h.unwrap_or(0))],
                    &[(1, name)],
                );
                flush_trace(s);
                h
            });
            if found == Some(None) {
                return Ret::eax(ERR_EVENT_NOT_FOUND);
            }
            put(e, w(3), found.flatten().unwrap_or(0));
            OK
        }
        (KIND_GROUP, 9) => {
            let index = w(1);
            let h = indexed_event(e, this, index);
            put(e, w(3), h.unwrap_or(0));
            OK
        }
        _ => OK,
    };
    Ret::eax(r)
}

// ---- fmod_event.dll ----------------------------------------------------------

fn event_system_create(e: &mut Exec, args: &Args) -> Ret {
    put(e, a(args, 0), 0x00e5_0001u32);
    Ret::eax(OK)
}

fn event_system_get_system(e: &mut Exec, args: &Args) -> Ret {
    put(e, a(args, 1), 0x00e5_0002u32);
    Ret::eax(OK)
}

fn ok(_: &mut Exec, _: &Args) -> Ret {
    Ret::eax(OK)
}

/// The engine's event log ([`ffx_sound::replay::Engine::trace`]) as notes.
fn flush_trace(s: &mut State) {
    for line in s.engine.take_trace() {
        crate::log::note(&format!("fmod: {line}"));
    }
}

/// One `EventSystem::update`'s mix: a block to the WAV (or the device)
/// unless the feeder mixes or the capture is `held`, and the end callbacks
/// raised so far. Returns whether it mixed (the block count's step).
fn update_block(s: &mut State, held: bool) -> (bool, Vec<(u32, u32, u32, u32)>) {
    let mixed = !s.fed && !held;
    if mixed {
        let block = mix_block(s);
        if let Some(f) = s.wav.as_mut() {
            let bytes: Vec<u8> = block.iter().flat_map(|x| x.to_le_bytes()).collect();
            let _ = f.write_all(&bytes);
        } else {
            crate::platform::get().audio_push(&block);
        }
    }
    flush_trace(s);
    let due = std::mem::take(&mut s.due)
        .into_iter()
        .filter_map(|(ev, kind)| s.callbacks.get(&ev).map(|&(f, u)| (ev, kind, f, u)))
        .collect();
    (mixed, due)
}

/// `EventSystem::update`: one block, then the end callbacks (outside the
/// state's lock: the game's callback may call FMOD again).
/// With the feeder ([`feeder`]) it mixes nothing: the callbacks and movie
/// reads of the blocks the feeder mixed since the last one.
fn event_system_update(e: &mut Exec, _: &Args) -> Ret {
    // a held capture ([`Audio::capture`]) mixes and counts nothing, but its
    // callbacks and movie reads still come
    let held = e.shared().audio.is_held();
    let mut mixed = false;
    let due = with(e, |s| {
        let (m, due) = update_block(s, held);
        mixed = m;
        due
    });
    if due.is_some() && mixed {
        e.shared().audio.blocks.fetch_add(1, Ordering::AcqRel);
    }
    let due = due.unwrap_or_default();
    let reads = with(e, |s| std::mem::take(&mut s.reads)).unwrap_or(0);
    movie_reads(e, reads);
    for (ev, kind, f, user) in due {
        callback(e, ev, kind, f, user);
    }
    Ret::eax(OK)
}

/// The game's `FMOD_EVENT_CALLBACK` (`eventcallback` `0x00707a50`,
/// stdcall: event, type, param1, param2, userdata).
fn callback(e: &mut Exec, event: u32, kind: u32, f: u32, user: u32) {
    if f != 0 {
        let _ = e.call_stdcall(f, &[event, kind, 0, 0, user]);
    }
}

fn event_system_load(e: &mut Exec, args: &Args) -> Ret {
    let Some(name) = cstr(e, a(args, 1)) else {
        return Ret::eax(ERR_PARAM);
    };
    let p = object(e, KIND_PROJECT, 0);
    let loaded = with(e, |s| {
        s.call("EventSystem::load", &[0], &[(3, p)], &[(1, name.clone())]);
        s.engine.has_project(p)
    })
    .unwrap_or(false);
    crate::log::note(&format!("fmod: EventSystem::load {name}: {loaded}"));
    if !loaded {
        return Ret::eax(ERR_FILE_NOT_FOUND);
    }
    put(e, a(args, 3), p);
    Ret::eax(OK)
}

fn event_start(e: &mut Exec, args: &Args) -> Ret {
    let ev = a(args, 0);
    with(e, |s| s.call("Event::start", &[ev], &[], &[]));
    Ret::eax(OK)
}

fn event_stop(e: &mut Exec, args: &Args) -> Ret {
    let (ev, immediate) = (a(args, 0), a(args, 1) & 0xff);
    let cb = with(e, |s| {
        let playing = s.engine.state(ev) != ffx_sound::replay::STATE_READY;
        s.call("Event::stop", &[ev, immediate], &[], &[]);
        if playing {
            s.callbacks.get(&ev).copied()
        } else {
            None
        }
    })
    .flatten();
    // measured: stop calls EVENTFINISHED at once
    if let Some((f, u)) = cb {
        callback(e, ev, ffx_sound::replay::CALLBACK_EVENTFINISHED, f, u);
    }
    Ret::eax(OK)
}

fn event_get_state(e: &mut Exec, args: &Args) -> Ret {
    let ev = a(args, 0);
    let st = with(e, |s| s.engine.state(ev)).unwrap_or(1);
    put(e, a(args, 1), st);
    Ret::eax(OK)
}

fn event_set_callback(e: &mut Exec, args: &Args) -> Ret {
    let (ev, f, user) = (a(args, 0), a(args, 1), a(args, 2));
    with(e, |s| {
        if f == 0 {
            s.callbacks.remove(&ev);
        } else {
            s.callbacks.insert(ev, (f, user));
        }
    });
    Ret::eax(OK)
}

fn event_set_volume(e: &mut Exec, args: &Args) -> Ret {
    let (ev, v) = (a(args, 0), a(args, 1));
    with(e, |s| s.call("Event::setVolume", &[ev, v], &[], &[]));
    Ret::eax(OK)
}

fn event_get_volume(e: &mut Exec, args: &Args) -> Ret {
    let ev = a(args, 0);
    let v = with(e, |s| s.engine.paused_volume(ev).1).unwrap_or(0.0);
    put(e, a(args, 1), v);
    Ret::eax(OK)
}

fn event_set_paused(e: &mut Exec, args: &Args) -> Ret {
    let (ev, p) = (a(args, 0), a(args, 1) & 0xff);
    with(e, |s| s.call("Event::setPaused", &[ev, p], &[], &[]));
    Ret::eax(OK)
}

fn event_get_paused(e: &mut Exec, args: &Args) -> Ret {
    let ev = a(args, 0);
    let p = with(e, |s| s.engine.paused_volume(ev).0).unwrap_or(false);
    put(e, a(args, 1), u8::from(p));
    Ret::eax(OK)
}

fn event_get_info(e: &mut Exec, args: &Args) -> Ret {
    let (ev, index, name, info) = (a(args, 0), a(args, 1), a(args, 2), a(args, 3));
    put(e, index, 0u32);
    put(e, name, 0u32);
    if info != 0 {
        let (ms, playing) = with(e, |s| s.engine.info(ev))
            .flatten()
            .unwrap_or((0, false));
        put(e, info + 8, ms);
        put(e, info + 0x28, u32::from(playing));
    }
    Ret::eax(OK)
}

fn event_get_channel_group(e: &mut Exec, args: &Args) -> Ret {
    let ev = a(args, 0);
    let g = ev | 2;
    with(e, |s| {
        s.call("Event::getChannelGroup", &[ev], &[(1, g)], &[]);
    });
    put(e, a(args, 1), g);
    Ret::eax(OK)
}

// ---- fmodex.dll --------------------------------------------------------------

fn memory_get_stats(e: &mut Exec, args: &Args) -> Ret {
    put(e, a(args, 0), 0u32);
    put(e, a(args, 1), 0u32);
    Ret::eax(OK)
}

fn system_set_file_system(e: &mut Exec, args: &Args) -> Ret {
    let f = GameFiles {
        open: a(args, 1),
        close: a(args, 2),
        read: a(args, 3),
        seek: a(args, 4),
    };
    with(e, |s| {
        if let Ok(mut g) = s.files.lock() {
            *g = f;
        }
    });
    Ret::eax(OK)
}

fn system_create_sound(e: &mut Exec, args: &Args) -> Ret {
    let (name, mode, exinfo, out) = (a(args, 1), a(args, 2), a(args, 3), a(args, 4));
    let movie = name == 0 && (mode & 0x8 != 0 || exinfo != 0);
    let text = cstr(e, name);
    let r = with(e, |s| {
        let h = s.handle();
        if movie {
            // the movie's user stream: made below, read twice
            s.movie = None;
            return Some(h);
        }
        let name = text?;
        s.sounds.insert(h, Engine::<SharedFiles>::bank_path(&name));
        s.call(
            "System::createSound",
            &[0, 0, mode],
            &[(4, h)],
            &[(1, name)],
        );
        Some(h)
    })
    .flatten();
    if movie && let Some(h) = r {
        let mut m = movie::Movie::new(e, h, exinfo);
        // FMOD_LOOP_NORMAL, FMOD_LOOP_BIDI: a looping stream has no end
        if mode & 6 != 0 {
            m.length = 0;
        }
        crate::log::note(&format!(
            "fmod: movie stream: sound {h:#x}, mode {mode:#x}, length {} bytes",
            m.length
        ));
        m.stereo = with(e, |s| s.engine.stereo).unwrap_or(false);
        with(e, |s| s.movie = Some(m));
        movie_reads(e, 2);
    }
    match r {
        Some(h) => {
            put(e, out, h);
            Ret::eax(OK)
        }
        None => Ret::eax(ERR_FILE_NOT_FOUND),
    }
}

/// Runs the movie's read callback `n` times (outside the state's lock:
/// the callback asks for the sound's user data) and queues the chunks.
fn movie_reads(e: &mut Exec, n: usize) {
    for _ in 0..n {
        let Some(req) = with(e, |s| s.movie.as_ref().and_then(movie::Movie::request)).flatten()
        else {
            return;
        };
        let samples = movie::read(e, req);
        with(e, |s| {
            if let Some(m) = s.movie.as_mut().filter(|m| m.sound == req.1) {
                m.push(&samples);
            }
        });
    }
}

fn is_movie_channel(s: &State, ch: u32) -> bool {
    ch != 0 && s.movie.as_ref().is_some_and(|m| m.channel == ch)
}

fn system_play_sound(e: &mut Exec, args: &Args) -> Ret {
    let (sound, paused, out) = (a(args, 2), a(args, 3) & 0xff, a(args, 4));
    let old: u32 = if out == 0 { 0 } else { e.mem().read(out) };
    let ch = with(e, |s| {
        if let Some(m) = s.movie.as_mut().filter(|m| m.sound == sound) {
            m.channel = sound | 4;
            m.paused = paused != 0;
            crate::log::note(&format!(
                "fmod: movie playSound: sound {sound:#x} channel {:#x} paused {}",
                m.channel, m.paused
            ));
            return m.channel;
        }
        // CHANNEL_REUSE: the channel the game passes back, else a new one
        let ch = if old != 0 && old & 0xff == 5 {
            old
        } else {
            (s.handle() & !0xff) | 5
        };
        s.call("System::playSound", &[0, 0, sound, paused], &[(4, ch)], &[]);
        ch
    });
    put(e, out, ch.unwrap_or(0));
    Ret::eax(OK)
}

fn sound_release(e: &mut Exec, args: &Args) -> Ret {
    let sound = a(args, 0);
    with(e, |s| {
        if s.movie.as_ref().is_some_and(|m| m.sound == sound)
            && let Some(m) = s.movie.take()
        {
            crate::log::note(&format!(
                "fmod: movie stream released: {} frames read (the stream {} bytes), {} played",
                m.fetched,
                m.length,
                m.mixed
            ));
        }
    });
    Ret::eax(OK)
}

fn sound_get_sub_sound(e: &mut Exec, args: &Args) -> Ret {
    let (sound, index) = (a(args, 0), a(args, 1));
    let h = with(e, |s| {
        let h = s.handle();
        s.subsounds.insert(h, (sound, index));
        s.call("Sound::getSubSound", &[sound, index], &[(2, h)], &[]);
        h
    });
    put(e, a(args, 2), h.unwrap_or(0));
    Ret::eax(OK)
}

fn sound_get_name(e: &mut Exec, args: &Args) -> Ret {
    let (sound, buf, len) = (a(args, 0), a(args, 1), a(args, 2).cast_signed());
    let name = with(e, |s| {
        let (parent, i) = s.subsounds.get(&sound).copied()?;
        let bank = s.sounds.get(&parent)?.clone();
        s.engine.sample_names(&bank).get(i as usize).cloned()
    })
    .flatten()
    .unwrap_or_default();
    if buf != 0 && len > 0 {
        let n = name.len().min(usize::try_from(len).unwrap_or(1) - 1);
        let mut mem = e.mem();
        mem.write_bytes(buf, &name.as_bytes()[..n]);
        mem.write(buf + u32::try_from(n).unwrap_or(0), 0u8);
    }
    Ret::eax(OK)
}

fn sound_get_num_sub_sounds(e: &mut Exec, args: &Args) -> Ret {
    let sound = a(args, 0);
    let n = with(e, |s| {
        let bank = s.sounds.get(&sound)?.clone();
        Some(s.engine.sample_names(&bank).len())
    })
    .flatten()
    .unwrap_or(0);
    put(e, a(args, 1), u32::try_from(n).unwrap_or(0));
    Ret::eax(OK)
}

fn sound_get_open_state(e: &mut Exec, args: &Args) -> Ret {
    put(e, a(args, 1), 0u32); // FMOD_OPENSTATE_READY
    put(e, a(args, 2), 100u32);
    put(e, a(args, 3), 0u8);
    put(e, a(args, 4), 0u8);
    Ret::eax(OK)
}

/// `Sound::setUserData` / `getUserData`: one word per sound.
fn sound_set_user_data(e: &mut Exec, args: &Args) -> Ret {
    let (sound, data) = (a(args, 0), a(args, 1));
    with(e, |s| {
        s.callbacks.insert(sound | 0x8000_0000, (data, 0));
    });
    Ret::eax(OK)
}

fn sound_get_user_data(e: &mut Exec, args: &Args) -> Ret {
    let sound = a(args, 0);
    let d = with(e, |s| s.callbacks.get(&(sound | 0x8000_0000)).map(|x| x.0))
        .flatten()
        .unwrap_or(0);
    put(e, a(args, 1), d);
    Ret::eax(OK)
}

fn channel_set_volume(e: &mut Exec, args: &Args) -> Ret {
    let (ch, v) = (a(args, 0), a(args, 1));
    with(e, |s| {
        if is_movie_channel(s, ch) {
            if let Some(m) = s.movie.as_mut() {
                m.volume = f32::from_bits(v);
            }
        } else {
            s.call("Channel::setVolume", &[ch, v], &[], &[]);
        }
    });
    Ret::eax(OK)
}

fn channel_get_volume(e: &mut Exec, args: &Args) -> Ret {
    put(e, a(args, 1), 1.0f32);
    Ret::eax(OK)
}

fn channel_set_pan(e: &mut Exec, args: &Args) -> Ret {
    let (ch, p) = (a(args, 0), a(args, 1));
    with(e, |s| s.call("Channel::setPan", &[ch, p], &[], &[]));
    Ret::eax(OK)
}

fn channel_get_pan(e: &mut Exec, args: &Args) -> Ret {
    put(e, a(args, 1), 0.0f32);
    Ret::eax(OK)
}

fn channel_get_loop_count(e: &mut Exec, args: &Args) -> Ret {
    let ch = a(args, 0);
    let looping = with(e, |s| s.engine.looping(ch & !0xff | 1)).unwrap_or(false);
    put(e, a(args, 1), if looping { u32::MAX } else { 0 });
    Ret::eax(OK)
}

fn channel_set_paused(e: &mut Exec, args: &Args) -> Ret {
    let (ch, p) = (a(args, 0), a(args, 1) & 0xff);
    with(e, |s| {
        if is_movie_channel(s, ch) {
            if let Some(m) = s.movie.as_mut() {
                m.paused = p != 0;
                crate::log::note(&format!(
                    "fmod: movie channel {ch:#x} paused {} ({} frames played)",
                    m.paused, m.mixed
                ));
            }
        } else {
            s.call("Channel::setPaused", &[ch, p], &[], &[]);
        }
    });
    Ret::eax(OK)
}

fn channel_group_get_num_channels(e: &mut Exec, args: &Args) -> Ret {
    put(e, a(args, 1), 1u32);
    Ret::eax(OK)
}

fn channel_group_get_channel(e: &mut Exec, args: &Args) -> Ret {
    let (g, index) = (a(args, 0), a(args, 1));
    let ch = (g & !0xff) | 4;
    with(e, |s| {
        s.call("ChannelGroup::getChannel", &[g, index], &[(2, ch)], &[]);
    });
    put(e, a(args, 2), ch);
    Ret::eax(OK)
}

const EV: &str = "fmod_event.dll";
const EX: &str = "fmodex.dll";

/// The 40 imports: DLL, decorated name, convention (`QAG`: stdcall with
/// `this` on the stack), stack words, Rust side.
pub const TABLE: &[(&str, &str, Conv, usize, ImportFn)] = &[
    (
        EV,
        "?getChannelGroup@Event@FMOD@@QAG?AW4FMOD_RESULT@@PAPAVChannelGroup@2@@Z",
        Conv::Stdcall,
        2,
        event_get_channel_group,
    ),
    (
        EV,
        "?getInfo@Event@FMOD@@QAG?AW4FMOD_RESULT@@PAHPAPADPAUFMOD_EVENT_INFO@@@Z",
        Conv::Stdcall,
        4,
        event_get_info,
    ),
    (
        EV,
        "?getPaused@Event@FMOD@@QAG?AW4FMOD_RESULT@@PA_N@Z",
        Conv::Stdcall,
        2,
        event_get_paused,
    ),
    (
        EV,
        "?setPaused@Event@FMOD@@QAG?AW4FMOD_RESULT@@_N@Z",
        Conv::Stdcall,
        2,
        event_set_paused,
    ),
    (
        EV,
        "?getVolume@Event@FMOD@@QAG?AW4FMOD_RESULT@@PAM@Z",
        Conv::Stdcall,
        2,
        event_get_volume,
    ),
    (
        EV,
        "?setVolume@Event@FMOD@@QAG?AW4FMOD_RESULT@@M@Z",
        Conv::Stdcall,
        2,
        event_set_volume,
    ),
    (
        EV,
        "?setCallback@Event@FMOD@@QAG?AW4FMOD_RESULT@@P6G?AW43@PAUFMOD_EVENT@@W4FMOD_EVENT_CALLBACKTYPE@@PAX22@Z2@Z",
        Conv::Stdcall,
        3,
        event_set_callback,
    ),
    (
        EV,
        "?getState@Event@FMOD@@QAG?AW4FMOD_RESULT@@PAI@Z",
        Conv::Stdcall,
        2,
        event_get_state,
    ),
    (
        EV,
        "?stop@Event@FMOD@@QAG?AW4FMOD_RESULT@@_N@Z",
        Conv::Stdcall,
        2,
        event_stop,
    ),
    (
        EV,
        "?start@Event@FMOD@@QAG?AW4FMOD_RESULT@@XZ",
        Conv::Stdcall,
        1,
        event_start,
    ),
    (
        EV,
        "?load@EventSystem@FMOD@@QAG?AW4FMOD_RESULT@@PBDPAUFMOD_EVENT_LOADINFO@@PAPAVEventProject@2@@Z",
        Conv::Stdcall,
        4,
        event_system_load,
    ),
    (
        EV,
        "?unload@EventSystem@FMOD@@QAG?AW4FMOD_RESULT@@XZ",
        Conv::Stdcall,
        1,
        ok,
    ),
    (
        EV,
        "?getSystemObject@EventSystem@FMOD@@QAG?AW4FMOD_RESULT@@PAPAVSystem@2@@Z",
        Conv::Stdcall,
        2,
        event_system_get_system,
    ),
    (
        EV,
        "?update@EventSystem@FMOD@@QAG?AW4FMOD_RESULT@@XZ",
        Conv::Stdcall,
        1,
        event_system_update,
    ),
    (
        EV,
        "?release@EventSystem@FMOD@@QAG?AW4FMOD_RESULT@@XZ",
        Conv::Stdcall,
        1,
        ok,
    ),
    (
        EV,
        "?init@EventSystem@FMOD@@QAG?AW4FMOD_RESULT@@HIPAXI@Z",
        Conv::Stdcall,
        5,
        ok,
    ),
    (
        EV,
        "FMOD_EventSystem_Create",
        Conv::Stdcall,
        1,
        event_system_create,
    ),
    (
        EX,
        "?setPriority@Channel@FMOD@@QAG?AW4FMOD_RESULT@@H@Z",
        Conv::Stdcall,
        2,
        ok,
    ),
    (
        EX,
        "?setPaused@Channel@FMOD@@QAG?AW4FMOD_RESULT@@_N@Z",
        Conv::Stdcall,
        2,
        channel_set_paused,
    ),
    (
        EX,
        "?stop@Channel@FMOD@@QAG?AW4FMOD_RESULT@@XZ",
        Conv::Stdcall,
        1,
        ok,
    ),
    (
        EX,
        "?getUserData@Sound@FMOD@@QAG?AW4FMOD_RESULT@@PAPAX@Z",
        Conv::Stdcall,
        2,
        sound_get_user_data,
    ),
    (
        EX,
        "?setUserData@Sound@FMOD@@QAG?AW4FMOD_RESULT@@PAX@Z",
        Conv::Stdcall,
        2,
        sound_set_user_data,
    ),
    (
        EX,
        "?getOpenState@Sound@FMOD@@QAG?AW4FMOD_RESULT@@PAW4FMOD_OPENSTATE@@PAIPA_N2@Z",
        Conv::Stdcall,
        5,
        sound_get_open_state,
    ),
    (
        EX,
        "FMOD_Memory_GetStats",
        Conv::Stdcall,
        3,
        memory_get_stats,
    ),
    (
        EX,
        "?setFileSystem@System@FMOD@@QAG?AW4FMOD_RESULT@@P6G?AW43@PBDHPAIPAPAX2@ZP6G?AW43@PAX4@ZP6G?AW43@44I14@ZP6G?AW43@4I4@ZP6G?AW43@PAUFMOD_ASYNCREADINFO@@4@Z5H@Z",
        Conv::Stdcall,
        8,
        system_set_file_system,
    ),
    (
        EX,
        "?setStreamBufferSize@System@FMOD@@QAG?AW4FMOD_RESULT@@II@Z",
        Conv::Stdcall,
        3,
        ok,
    ),
    (
        EX,
        "?createSound@System@FMOD@@QAG?AW4FMOD_RESULT@@PBDIPAUFMOD_CREATESOUNDEXINFO@@PAPAVSound@2@@Z",
        Conv::Stdcall,
        5,
        system_create_sound,
    ),
    (
        EX,
        "?playSound@System@FMOD@@QAG?AW4FMOD_RESULT@@W4FMOD_CHANNELINDEX@@PAVSound@2@_NPAPAVChannel@2@@Z",
        Conv::Stdcall,
        5,
        system_play_sound,
    ),
    (
        EX,
        "?release@Sound@FMOD@@QAG?AW4FMOD_RESULT@@XZ",
        Conv::Stdcall,
        1,
        sound_release,
    ),
    (
        EX,
        "?getSubSound@Sound@FMOD@@QAG?AW4FMOD_RESULT@@HPAPAV12@@Z",
        Conv::Stdcall,
        3,
        sound_get_sub_sound,
    ),
    (
        EX,
        "?getName@Sound@FMOD@@QAG?AW4FMOD_RESULT@@PADH@Z",
        Conv::Stdcall,
        3,
        sound_get_name,
    ),
    (
        EX,
        "?getNumSubSounds@Sound@FMOD@@QAG?AW4FMOD_RESULT@@PAH@Z",
        Conv::Stdcall,
        2,
        sound_get_num_sub_sounds,
    ),
    (
        EX,
        "?setVolume@Channel@FMOD@@QAG?AW4FMOD_RESULT@@M@Z",
        Conv::Stdcall,
        2,
        channel_set_volume,
    ),
    (
        EX,
        "?getVolume@Channel@FMOD@@QAG?AW4FMOD_RESULT@@PAM@Z",
        Conv::Stdcall,
        2,
        channel_get_volume,
    ),
    (
        EX,
        "?setPan@Channel@FMOD@@QAG?AW4FMOD_RESULT@@M@Z",
        Conv::Stdcall,
        2,
        channel_set_pan,
    ),
    (
        EX,
        "?getPan@Channel@FMOD@@QAG?AW4FMOD_RESULT@@PAM@Z",
        Conv::Stdcall,
        2,
        channel_get_pan,
    ),
    (EX, "FMOD_Memory_Initialize", Conv::Stdcall, 6, ok),
    (
        EX,
        "?getLoopCount@Channel@FMOD@@QAG?AW4FMOD_RESULT@@PAH@Z",
        Conv::Stdcall,
        2,
        channel_get_loop_count,
    ),
    (
        EX,
        "?getChannel@ChannelGroup@FMOD@@QAG?AW4FMOD_RESULT@@HPAPAVChannel@2@@Z",
        Conv::Stdcall,
        3,
        channel_group_get_channel,
    ),
    (
        EX,
        "?getNumChannels@ChannelGroup@FMOD@@QAG?AW4FMOD_RESULT@@PAH@Z",
        Conv::Stdcall,
        2,
        channel_group_get_num_channels,
    ),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_speakers_play_only_a_real_clock_game() {
        // the player
        assert!(device_wanted(false, true, false, ""));
        // a test or a replay on the virtual clock, a harness game: silent
        assert!(!device_wanted(false, false, false, ""));
        assert!(!device_wanted(false, true, true, ""));
        assert!(!device_wanted(false, false, true, "0"));
        // asked for
        assert!(device_wanted(false, false, false, "1"));
        assert!(device_wanted(false, true, true, "1"));
        // a capture file: never
        assert!(!device_wanted(true, true, false, "1"));
    }

    /// The lines of a reference capture's marks file (battle-attack, the
    /// hook's `FFX_AUDIO_WAV` on the original code), field for field.
    #[test]
    fn marks_lines_are_the_hooks() {
        assert_eq!(
            marks_header("C:\\t\\a.wav"),
            "# audiomarks 1 C:\\t\\a.wav\n\
             format rate 48000 format 5 channels 2 bits 32 block 1600 output 5 init 0x0\n"
        );
        assert_eq!(
            mark_line("start", 192, 189, 0, true),
            "mark start frame 192 sample 302400 updates 189 free 0 late 0 turns true"
        );
        assert_eq!(
            mark_reply(1315, 1179, 0),
            "ok frame 1315 sample 1886400 updates 1179 free 0 late 0"
        );
    }

    #[test]
    fn a_held_capture_mixes_nothing_until_released() {
        let dir = std::env::temp_dir().join(format!("ffx-host-hold-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = Audio::default();
        // no capture: the mixer runs from the start
        assert!(!a.is_held());
        // a capture outside the harness, or without the opt-in, runs too
        a.capture(&dir.join("x.wav")).unwrap();
        assert!(!a.is_held());
        a.capture_held(&dir.join("x.wav"), true).unwrap();
        assert!(a.is_held());
        // the update path: no block, no count, no WAV bytes while held
        let wav = dir.join("held.wav");
        let mut s = State {
            engine: Engine::new(SharedFiles(Arc::new(Mutex::new(GameFiles::default())))),
            files: Arc::new(Mutex::new(GameFiles::default())),
            next: 0x100,
            callbacks: HashMap::new(),
            sounds: HashMap::new(),
            subsounds: HashMap::new(),
            movie: None,
            reads: 0,
            due: Vec::new(),
            fed: false,
            wav: wav_file(&wav),
            updates: 0,
            project_vt: 0,
            group_vt: 0,
        };
        let len = |p: &std::path::Path| std::fs::metadata(p).unwrap().len();
        let header = len(&wav);
        for _ in 0..3 {
            let (mixed, _) = update_block(&mut s, a.is_held());
            assert!(!mixed);
        }
        assert_eq!((s.updates, len(&wav)), (0, header));
        // released: the first update after it is block 1
        a.release();
        let (mixed, _) = update_block(&mut s, a.is_held());
        assert!(mixed);
        assert_eq!(s.updates, 1);
        s.wav = None;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_start_mark_releases_a_held_capture() {
        let dir = std::env::temp_dir().join(format!("ffx-host-holdmark-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let a = Audio::default();
        a.capture_held(&dir.join("x.wav"), true).unwrap();
        let _ = a.mark("other", 1, true, 0);
        assert!(a.is_held());
        let _ = a.mark("start", 2, true, 0);
        assert!(!a.is_held());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_capture_writes_its_marks_beside_the_wav() {
        let dir = std::env::temp_dir().join(format!("ffx-host-marks-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("x.wav");
        let a = Audio::default();
        a.capture(&wav).unwrap();
        assert_eq!(a.wav.lock().unwrap().as_deref(), Some(wav.as_path()));
        a.blocks.store(3, Ordering::Release);
        assert_eq!(
            a.mark("start", 5, true, 0),
            "ok frame 5 sample 4800 updates 3 free 0 late 0"
        );
        a.note_late(6);
        let text = std::fs::read_to_string(dir.join("x.wav.marks")).unwrap();
        let lines: Vec<_> = text.lines().collect();
        assert_eq!(lines.len(), 4);
        assert!(lines[0].starts_with("# audiomarks 1 "));
        assert!(lines[1].starts_with("format rate 48000 "));
        assert_eq!(
            lines[2],
            "mark start frame 5 sample 4800 updates 3 free 0 late 0 turns true"
        );
        assert_eq!(lines[3], "late frame 6");
        // the WAV itself: FMOD's writer header, 0x44 bytes before the data
        drop(wav_file(&wav).unwrap());
        let h = std::fs::read(&wav).unwrap();
        assert_eq!(h.len(), 0x44);
        assert_eq!(&h[0x3c..0x40], b"data");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_feeder_keeps_the_devices_queue_and_else_the_wall_clock() {
        let b = BLOCK as u64;
        // the device: up to the prefill and one block
        assert_eq!(feed_due(Some(0), 0, 0), (4, 0));
        assert_eq!(feed_due(Some(4800), 0, 0), (1, 0));
        assert_eq!(feed_due(Some(4801), 0, 0), (1, 0));
        assert_eq!(feed_due(Some(FEED_TARGET), 0, 0), (0, 0));
        // a platform's lower target: one block more below it
        assert_eq!(feed_due_to(3200, Some(3200), 0, 0), (0, 0));
        assert_eq!(feed_due_to(3200, Some(1600), 0, 0), (1, 0));
        assert_eq!(feed_due(Some(20_000), 0, 0), (0, 0));
        // the wall clock: whole blocks of elapsed time not yet mixed
        assert_eq!(feed_due(None, 3 * b - 1, 0), (2, 0));
        assert_eq!(feed_due(None, 3 * b, 3), (0, 0));
        assert_eq!(feed_due(None, 10 * b, 9), (1, 0));
        // a stall of more than four blocks skips the rest
        assert_eq!(feed_due(None, 10 * b, 0), (4, 6));
        assert_eq!(feed_due(None, 10 * b, 10), (0, 0));
    }

    #[test]
    fn without_a_capture_a_mark_still_answers() {
        let a = Audio::default();
        assert_eq!(
            a.mark("end", 9, false, 0),
            "ok frame 9 sample 0 updates 0 free 0 late 0"
        );
    }

    /// A one-event project (`loop/fixture`) on the engine, its group `loop`
    /// handed out as `group` as `EventProjectI::getGroup` does.
    #[cfg(not(feature = "dev-unicorn"))]
    fn group_with_one_event(e: &mut Exec, group: u32) {
        use ffx_sound::fev::{
            Bank as ProjectBank, Category, Event, Group, Layer, Project, SoundDef, Wave,
        };
        let event = Event {
            name: "fixture".to_owned(),
            guid: [0; 16],
            volume: 1.0,
            pitch: 0.0,
            pitch_randomization: 0.0,
            volume_randomization: 0.0,
            mode: 0,
            max_playbacks: 1,
            flags: 0,
            layers: vec![Layer {
                sound_def: 0,
                oneshot: true,
            }],
            category: "master".to_owned(),
            raw: [0; 36],
        };
        let project = Project {
            name: "fixture".to_owned(),
            version: 1,
            banks: vec![ProjectBank {
                name: "fixture".to_owned(),
                mode: 0,
                max_streams: 1,
            }],
            category: Category {
                name: "master".to_owned(),
                volume: 1.0,
                pitch: 1.0,
                children: vec![],
            },
            groups: vec![Group {
                name: "loop".to_owned(),
                groups: vec![],
                events: vec![event],
            }],
            configs: vec![],
            sound_defs: vec![SoundDef {
                name: "fixture".to_owned(),
                config: 0,
                waves: vec![Wave {
                    file: "voice.wav".to_owned(),
                    bank: 0,
                    index: 0,
                    length_ms: 1,
                    weight: 100,
                }],
            }],
        };
        with(e, |s| {
            s.engine.install_project(1, project, "fixture/fixture.fsb");
            s.call(
                "EventProjectI::getGroup",
                &[1],
                &[(3, group)],
                &[(1, "loop".to_owned())],
            );
        })
        .unwrap();
    }

    /// `EventGroupI::getEvent(name, mode, &event)` through the host's
    /// trap: the result and the word the event pointer holds after.
    #[cfg(not(feature = "dev-unicorn"))]
    fn get_event(e: &mut Exec, group: u32, name: &str) -> (u32, u32) {
        use crate::exec::fastpath_tests::DATA;
        const NAME: u32 = DATA + 0x100;
        const OUT: u32 = DATA + 0x200;
        const UNTOUCHED: u32 = 0xdead_beef;
        {
            let mut mem = e.mem();
            for (i, b) in name.bytes().chain([0]).enumerate() {
                mem.write(NAME + u32::try_from(i).unwrap(), b);
            }
            mem.write(OUT, UNTOUCHED);
        }
        let args = Args {
            stack: vec![group, NAME, 0, OUT].into(),
            ..Args::default()
        };
        let r = object_method(e, (KIND_GROUP << 8) | 8, &args);
        let out: u32 = e.mem().read(OUT);
        (r.eax, out)
    }

    /// FMOD answers a name the group does not hold with
    /// `FMOD_ERR_EVENT_NOTFOUND` and does not write the event pointer;
    /// a name it holds is `FMOD_OK` and a handle.
    #[test]
    #[cfg(not(feature = "dev-unicorn"))]
    fn get_event_of_a_missing_name_is_event_not_found_and_writes_nothing() {
        let mut e = crate::exec::fastpath_tests::boot(crate::table::Table::new(), &[]);
        group_with_one_event(&mut e, 7);
        assert_eq!(get_event(&mut e, 7, "010203ga"), (0x59, 0xdead_beef));
        assert_eq!(get_event(&mut e, 7, "fixture").0, OK);
        let (r, handle) = get_event(&mut e, 7, "fixture");
        assert_eq!(r, OK);
        assert_ne!(handle, 0xdead_beef);
        assert_ne!(handle, 0);
        // a group the engine does not follow keeps the old answer: a handle
        let (r, handle) = get_event(&mut e, 99, "010203ga");
        assert_eq!(r, OK);
        assert_ne!(handle, 0xdead_beef);
    }
}
