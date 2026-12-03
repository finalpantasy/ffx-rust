//! Opt-in attribution of the wall time between two flip returns
//! (docs/host.md, "Frame time"): the harness's `frametime start|stop`.
//!
//! Off, each measuring point costs one relaxed atomic load ([`on`]). On,
//! three things are kept for the window:
//!
//! - **Spans** ([`span`], [`closed`]): host time by kind on the main, the
//!   render and the other game threads. Spans nest on a thread; a span's
//!   *exclusive* time is its own time less its children's, so a thread's
//!   exclusive times never count a nanosecond twice and add up to at most
//!   the window ([`Stack`]).
//! - **The timeline** ([`Timeline`]): when the main thread was inside an
//!   update, the render thread inside a flip, and when either was blocked
//!   (a wait or a sleep of [`TIMELINE_MIN`] or longer). At the stop every
//!   instant of the window falls into exactly one (main state, render
//!   state) cell ([`cells`]), so the cells add up to the window: who was
//!   waiting while the other worked. The update a flip shows completed
//!   some time before the flip returns ([`latency`]).
//! - **Wait owners** ([`blocked`]): the main and the render thread's
//!   blocked time by import, object and the port that made the call.
//!
//! All times are wall time in milliseconds. Spans still open at the stop
//! are left out (at most one frame of each kind).

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// What a span measures.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Kind {
    /// `FFXApplication_animate` (the update), without the boundary.
    Update,
    /// The frame boundary's own work before the update (the harness, the
    /// replay, the requests).
    Boundary,
    /// `Renderer_PresentFlip`.
    Flip,
    /// A wait on a game object (event, semaphore, mutex, section, thread).
    Wait,
    /// A `Sleep`, the frame limiter's included.
    Sleep,
    /// A managed mod hook: the dispatcher and the mod's own code.
    ModHook,
    /// The hooked routine itself, run through the hook's `Next`.
    ModNext,
    /// A game routine a mod calls on its own (`Game.Call`).
    ModCall,
    /// The mods' per-frame callback before the present.
    ModFrame,
    /// A Direct3D 11 or DXGI method of the game: the host's layer.
    D3d11,
    /// The back end's part of a method: recording the call.
    GfxOp,
    /// The back end's part of a draw call.
    GfxDraw,
    /// The frame's arena uploads and the command buffer's encoding.
    GfxEncode,
    /// `Queue::submit`.
    GfxSubmit,
    /// The blit onto the window's surface and its present.
    GfxShow,
    /// `Device::poll` waiting for an older frame's submission.
    GfxPollWait,
    /// `Device::poll` without a wait.
    GfxPoll,
    /// A read-back (a map of a GPU resource, a query, a screenshot).
    GfxRead,
    /// The render worker's turn on one message of its queue
    /// ([`crate::gfx::async_backend`]): decoding the records and the calls
    /// outside the spans above.
    GfxWorker,
}

/// Every kind, in the order of the report.
pub const KINDS: [Kind; 19] = [
    Kind::Update,
    Kind::Boundary,
    Kind::Flip,
    Kind::Wait,
    Kind::Sleep,
    Kind::ModHook,
    Kind::ModNext,
    Kind::ModCall,
    Kind::ModFrame,
    Kind::D3d11,
    Kind::GfxOp,
    Kind::GfxDraw,
    Kind::GfxEncode,
    Kind::GfxSubmit,
    Kind::GfxShow,
    Kind::GfxPollWait,
    Kind::GfxPoll,
    Kind::GfxRead,
    Kind::GfxWorker,
];

impl Kind {
    /// The kind's name in the report.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            Kind::Update => "update",
            Kind::Boundary => "boundary",
            Kind::Flip => "flip",
            Kind::Wait => "wait",
            Kind::Sleep => "sleep",
            Kind::ModHook => "mod_hook",
            Kind::ModNext => "mod_next",
            Kind::ModCall => "mod_call",
            Kind::ModFrame => "mod_frame",
            Kind::D3d11 => "d3d11",
            Kind::GfxOp => "gfx_op",
            Kind::GfxDraw => "gfx_draw",
            Kind::GfxEncode => "gfx_encode",
            Kind::GfxSubmit => "gfx_submit",
            Kind::GfxShow => "gfx_show",
            Kind::GfxPollWait => "gfx_poll_wait",
            Kind::GfxPoll => "gfx_poll",
            Kind::GfxRead => "gfx_read",
            Kind::GfxWorker => "gfx_work",
        }
    }
}

/// The thread a time is counted for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Role {
    /// The game's main thread.
    Main,
    /// The thread that runs `Renderer_PresentFlip`.
    Render,
    /// Any other game thread (jobs, the loader, FMOD).
    Other,
    /// The render worker ([`crate::gfx::async_backend`]): the back end's
    /// work, when it runs off the render thread.
    Gfx,
}

const ROLES: [Role; 4] = [Role::Main, Role::Render, Role::Other, Role::Gfx];

impl Role {
    fn name(self) -> &'static str {
        match self {
            Role::Main => "main",
            Role::Render => "render",
            Role::Other => "other",
            Role::Gfx => "gfx_worker",
        }
    }
}

/// One thread's open spans with explicit times (ns): the accounting
/// itself, apart from the clock and the thread-local.
#[derive(Debug, Default)]
pub struct Stack {
    /// Kind, start, the children's inclusive time so far.
    open: Vec<(Kind, u64, u64)>,
}

/// A span that ended: its kind, its own time and its whole time (ns).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ended {
    /// The span's kind.
    pub kind: Kind,
    /// Its time less its children's.
    pub exclusive: u64,
    /// Its whole time.
    pub inclusive: u64,
}

impl Stack {
    /// A span of `kind` starts at `now`.
    pub fn enter(&mut self, kind: Kind, now: u64) {
        self.open.push((kind, now, 0));
    }

    /// The innermost span ends at `now`. A span that started before
    /// `floor` (the window's start) counts from `floor`.
    pub fn leave(&mut self, now: u64, floor: u64) -> Option<Ended> {
        let (kind, start, children) = self.open.pop()?;
        let inclusive = now.saturating_sub(start.max(floor));
        if let Some(parent) = self.open.last_mut() {
            parent.2 += inclusive;
        }
        Some(Ended {
            kind,
            exclusive: inclusive.saturating_sub(children),
            inclusive,
        })
    }

    /// A span of `kind` that took `ns` ended just now (a leaf measured by
    /// its caller).
    pub fn closed(&mut self, kind: Kind, ns: u64) -> Ended {
        if let Some(parent) = self.open.last_mut() {
            parent.2 += ns;
        }
        Ended {
            kind,
            exclusive: ns,
            inclusive: ns,
        }
    }
}

/// What a thread is doing on the timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum State {
    /// Inside its frame routine (the update, the flip), running.
    Frame,
    /// Inside its frame routine, blocked in a wait.
    FrameWait,
    /// Inside its frame routine, in a `Sleep`.
    FrameSleep,
    /// Outside it, running.
    Between,
    /// Outside it, blocked in a wait.
    BetweenWait,
    /// Outside it, in a `Sleep`.
    BetweenSleep,
}

impl State {
    fn name(self, role: Role) -> &'static str {
        match (role, self) {
            (Role::Main, State::Frame) => "update",
            (Role::Main, State::FrameWait) => "update_wait",
            (Role::Main, State::FrameSleep) => "update_sleep",
            (_, State::Frame) => "flip",
            (_, State::FrameWait) => "flip_wait",
            (_, State::FrameSleep) => "flip_sleep",
            (_, State::Between) => "between",
            (_, State::BetweenWait) => "between_wait",
            (_, State::BetweenSleep) => "between_sleep",
        }
    }

    fn of(frame: bool, wait: bool, sleep: bool) -> Self {
        match (frame, wait, sleep) {
            (true, _, true) => State::FrameSleep,
            (true, true, false) => State::FrameWait,
            (true, false, false) => State::Frame,
            (false, _, true) => State::BetweenSleep,
            (false, true, false) => State::BetweenWait,
            (false, false, false) => State::Between,
        }
    }
}

/// A change on one thread's timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Edge {
    /// The frame routine ends (sorted before a begin at the same time).
    FrameEnd,
    /// A wait ends.
    WaitEnd,
    /// A sleep ends.
    SleepEnd,
    /// The frame routine begins.
    FrameBegin,
    /// A wait begins.
    WaitBegin,
    /// A sleep begins.
    SleepBegin,
}

/// One thread's states over `0..end` from its edges (any order): a list
/// of `(from, to, state)` that covers the window without gaps or
/// overlaps. Waits and sleeps may nest or overlap one another (depths are
/// counted); the thread is in its frame routine from a `FrameBegin` to
/// the next `FrameEnd`, and `in_frame` says whether it was at 0.
#[must_use]
pub fn segments(edges: &[(u64, Edge)], end: u64, in_frame: bool) -> Vec<(u64, u64, State)> {
    let mut edges: Vec<(u64, Edge)> = edges.iter().copied().filter(|e| e.0 <= end).collect();
    edges.sort_unstable();
    let (mut frame, mut wait, mut sleep) = (in_frame, 0u32, 0u32);
    let mut out: Vec<(u64, u64, State)> = Vec::new();
    let mut at = 0u64;
    let mut push = |from: u64, to: u64, s: State| {
        if to > from {
            match out.last_mut() {
                Some(last) if last.2 == s && last.1 == from => last.1 = to,
                _ => out.push((from, to, s)),
            }
        }
    };
    for (t, edge) in edges {
        push(at, t, State::of(frame, wait > 0, sleep > 0));
        at = at.max(t);
        match edge {
            Edge::FrameBegin => frame = true,
            Edge::FrameEnd => frame = false,
            Edge::WaitBegin => wait += 1,
            Edge::WaitEnd => wait = wait.saturating_sub(1),
            Edge::SleepBegin => sleep += 1,
            Edge::SleepEnd => sleep = sleep.saturating_sub(1),
        }
    }
    push(at, end, State::of(frame, wait > 0, sleep > 0));
    out
}

/// The time two threads spent in each pair of states: every instant both
/// lists cover lands in exactly one cell.
#[must_use]
pub fn cells(a: &[(u64, u64, State)], b: &[(u64, u64, State)]) -> BTreeMap<(State, State), u64> {
    let mut out = BTreeMap::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() && j < b.len() {
        let from = a[i].0.max(b[j].0);
        let to = a[i].1.min(b[j].1);
        if to > from {
            *out.entry((a[i].2, b[j].2)).or_default() += to - from;
        }
        if a[i].1 <= b[j].1 {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

/// For each flip return, the time since the last update completed before
/// it (ns), sorted: how long a finished update waits to be shown.
#[must_use]
pub fn latency(update_ends: &[u64], flip_ends: &[u64]) -> Vec<u64> {
    let mut updates = update_ends.to_vec();
    updates.sort_unstable();
    let mut out: Vec<u64> = flip_ends
        .iter()
        .filter_map(|&f| {
            let n = updates.partition_point(|&u| u <= f);
            (n > 0).then(|| f - updates[n - 1])
        })
        .collect();
    out.sort_unstable();
    out
}

/// A wait shorter than this stays off the timeline (the thread counts as
/// running) and is summed under one owner, `short`: an uncontended
/// `EnterCriticalSection` is one of thousands a frame.
pub const TIMELINE_MIN: Duration = Duration::from_micros(20);
/// Timeline edges kept (about 80 s of a busy scene); more are counted as
/// dropped.
const MAX_EDGES: usize = 1 << 20;

static ON: AtomicBool = AtomicBool::new(false);
/// The render thread's game id.
static RENDER: AtomicU32 = AtomicU32::new(0);

#[derive(Debug, Default)]
struct Total {
    count: AtomicU64,
    exclusive: AtomicU64,
    inclusive: AtomicU64,
    max: AtomicU64,
}

static TOTALS: [[Total; KINDS.len()]; 4] = [const { [const { Total::new() }; KINDS.len()] }; 4];

impl Total {
    const fn new() -> Self {
        Self {
            count: AtomicU64::new(0),
            exclusive: AtomicU64::new(0),
            inclusive: AtomicU64::new(0),
            max: AtomicU64::new(0),
        }
    }

    fn add(&self, e: Ended) {
        self.count.fetch_add(1, Ordering::Relaxed);
        self.exclusive.fetch_add(e.exclusive, Ordering::Relaxed);
        self.inclusive.fetch_add(e.inclusive, Ordering::Relaxed);
        self.max.fetch_max(e.inclusive, Ordering::Relaxed);
    }

    fn reset(&self) {
        self.count.store(0, Ordering::Relaxed);
        self.exclusive.store(0, Ordering::Relaxed);
        self.inclusive.store(0, Ordering::Relaxed);
        self.max.store(0, Ordering::Relaxed);
    }
}

/// A named counter of the window (draws, passes, bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Count {
    /// Draw commands encoded.
    Draws,
    /// Render passes begun for draws.
    Passes,
    /// Commands in the frame's list, draws included.
    Commands,
    /// Command buffers submitted.
    Submits,
    /// Bytes uploaded through the frame's arenas.
    ArenaBytes,
    /// Direct3D 11 and DXGI methods called.
    Methods,
    /// Color clears executed at the start of the following draw pass.
    FusedColorClears,
}

const COUNTS: [(Count, &str); 7] = [
    (Count::Draws, "draws"),
    (Count::Passes, "passes"),
    (Count::Commands, "commands"),
    (Count::Submits, "submits"),
    (Count::ArenaBytes, "arena_bytes"),
    (Count::Methods, "methods"),
    (Count::FusedColorClears, "fused_color_clears"),
];

static COUNTERS: [AtomicU64; COUNTS.len()] = [const { AtomicU64::new(0) }; COUNTS.len()];

/// Named tallies of the window ([`tally`], [`sync_call`]), in the order
/// first seen.
static TALLIES: Mutex<Vec<(&'static str, u64)>> = Mutex::new(Vec::new());

/// Adds `n` to the window's tally `name` (the report's `tally` entries:
/// back-end calls that wait for the GPU, the render thread's waits).
pub fn tally(name: &'static str, n: u64) {
    if !on() {
        return;
    }
    let Ok(mut v) = TALLIES.lock() else {
        return;
    };
    match v.iter_mut().find(|(k, _)| *k == name) {
        Some((_, c)) => *c += n,
        None => v.push((name, n)),
    }
}

/// A back-end call of the kind that waits for the GPU or the surface
/// (`name`: a map for reading, a query's data, a read-back, a screenshot):
/// tallied, and the first one of each name put into the notes with its
/// call stack, so a queue in front of the back end knows what it cannot
/// answer ahead.
pub fn sync_call(name: &'static str) {
    static SEEN: Mutex<Vec<&'static str>> = Mutex::new(Vec::new());
    if !on() {
        return;
    }
    tally(name, 1);
    let first = SEEN.lock().is_ok_and(|mut s| {
        if s.contains(&name) {
            false
        } else {
            s.push(name);
            true
        }
    });
    if first {
        let stack = std::backtrace::Backtrace::force_capture().to_string();
        let short: String = stack.chars().take(1800).collect();
        crate::log::note(&format!(
            "perf: first sync call {name}:
{short}"
        ));
    }
}

/// The window's shared state.
#[derive(Debug)]
struct Window {
    start: Instant,
    updates: u32,
    flips: u32,
    /// Whether the main thread was inside an update, the render thread
    /// inside a flip, when the window opened.
    in_frame: [bool; 2],
    edges: [Vec<(u64, Edge)>; 2],
    dropped: u64,
    /// (role, import, object, port) -> (count, ns).
    owners: HashMap<(Role, &'static str, u32, u32), (u64, u64)>,
}

static WINDOW: Mutex<Option<Window>> = Mutex::new(None);
/// The window's start for the threads' spans (ns since [`epoch`]).
static FLOOR: AtomicU64 = AtomicU64::new(0);
/// Whether the main thread is inside an update, the render thread inside
/// a flip (kept while off too: two relaxed stores a frame).
static IN_FRAME: [AtomicBool; 2] = [AtomicBool::new(false), AtomicBool::new(false)];

thread_local! {
    static STACK: RefCell<Stack> = const { RefCell::new(Stack { open: Vec::new() }) };
    /// This thread's game id (0: not a game thread yet).
    static THREAD: Cell<u32> = const { Cell::new(0) };
    /// Whether this is the render worker's thread ([`mark_gfx_worker`]).
    static GFX_WORKER: Cell<bool> = const { Cell::new(false) };
}

fn epoch() -> Instant {
    static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

fn ns(t: Instant) -> u64 {
    u64::try_from(t.saturating_duration_since(epoch()).as_nanos()).unwrap_or(u64::MAX)
}

/// Whether a window is open: the one check every measuring point makes.
#[inline]
#[must_use]
pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// A game thread starts on this host thread.
pub fn thread_started(id: u32) {
    THREAD.with(|t| t.set(id));
}

/// The render thread's game id (from its first flip on).
pub fn set_render(id: u32) {
    RENDER.store(id, Ordering::Relaxed);
}

/// This host thread is the render worker's: its spans count under
/// [`Role::Gfx`].
pub fn mark_gfx_worker() {
    GFX_WORKER.with(|w| w.set(true));
}

fn role() -> Role {
    if GFX_WORKER.with(Cell::get) {
        return Role::Gfx;
    }
    let id = THREAD.with(Cell::get);
    if id == crate::exec::MAIN_THREAD {
        Role::Main
    } else if id != 0 && id == RENDER.load(Ordering::Relaxed) {
        Role::Render
    } else {
        Role::Other
    }
}

/// An open span: ends when dropped.
#[derive(Debug)]
#[must_use = "the span ends when this is dropped"]
pub struct Span(bool);

/// Starts a span of `kind` on this thread (nothing while no window is
/// open).
#[inline]
pub fn span(kind: Kind) -> Span {
    if !on() {
        return Span(false);
    }
    let now = ns(Instant::now());
    STACK.with(|s| s.borrow_mut().enter(kind, now));
    Span(true)
}

impl Drop for Span {
    fn drop(&mut self) {
        if !self.0 {
            return;
        }
        let now = ns(Instant::now());
        let floor = FLOOR.load(Ordering::Relaxed);
        if let Some(e) = STACK.with(|s| s.borrow_mut().leave(now, floor))
            && on()
        {
            TOTALS[role() as usize][e.kind as usize].add(e);
        }
    }
}

/// The part of a block of `d` ns from `t` that lies at or after `floor`
/// (the window's start): where it starts and how long it is. A wait the
/// window opened in counts from the window's start only, as a span does.
#[must_use]
pub fn clamped(floor: u64, t: u64, d: u64) -> (u64, u64) {
    let cut = floor.saturating_sub(t).min(d);
    (t + cut, d - cut)
}

/// A span of `kind` that its caller timed ended just now after `d` (of
/// which the caller counts only what lies in the window: [`clamped`]).
#[inline]
pub fn closed(kind: Kind, d: Duration) {
    if !on() {
        return;
    }
    let ns = u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
    let e = STACK.with(|s| s.borrow_mut().closed(kind, ns));
    TOTALS[role() as usize][kind as usize].add(e);
}

/// Adds `n` to a counter of the window.
#[inline]
pub fn count(c: Count, n: u64) {
    if on() {
        COUNTERS[c as usize].fetch_add(n, Ordering::Relaxed);
    }
}

/// A game thread was blocked from `t` for `d` in `import` on `object` (a
/// handle, a section's address, a sleep's milliseconds), called by
/// `port`: a [`Kind::Wait`] or [`Kind::Sleep`] span, and for the main and
/// the render thread the timeline's edges and the owner's total.
pub fn blocked(import: &'static str, object: u32, port: u32, sleep: bool, t: Instant, d: Duration) {
    if !on() {
        return;
    }
    let floor = FLOOR.load(Ordering::Relaxed);
    let (from, dn) = clamped(
        floor,
        ns(t),
        u64::try_from(d.as_nanos()).unwrap_or(u64::MAX),
    );
    let d = Duration::from_nanos(dn);
    closed(if sleep { Kind::Sleep } else { Kind::Wait }, d);
    let role = role();
    if matches!(role, Role::Other | Role::Gfx) {
        return;
    }
    let short = d < TIMELINE_MIN;
    let Ok(mut w) = WINDOW.lock() else {
        return;
    };
    let Some(w) = w.as_mut() else {
        return;
    };
    let key = if short {
        (role, "short", 0, 0)
    } else {
        (role, import, object, port)
    };
    let o = w.owners.entry(key).or_default();
    o.0 += 1;
    o.1 += dn;
    // (a window opened since `floor` was read starts later: no edge)
    let Some(from) = from.checked_sub(ns(w.start)).filter(|_| !short) else {
        return;
    };
    let (begin, end) = if sleep {
        (Edge::SleepBegin, Edge::SleepEnd)
    } else {
        (Edge::WaitBegin, Edge::WaitEnd)
    };
    let edges = &mut w.edges[role as usize];
    if edges.len() + 2 > MAX_EDGES {
        w.dropped += 2;
    } else {
        edges.push((from, begin));
        edges.push((from + dn, end));
    }
}

/// The main thread's update (`Role::Main`) or the render thread's flip
/// (`Role::Render`) begins or ends now.
pub fn frame_edge(role: Role, begin: bool) {
    if matches!(role, Role::Other | Role::Gfx) {
        return;
    }
    IN_FRAME[role as usize].store(begin, Ordering::Relaxed);
    if !on() {
        return;
    }
    let now = Instant::now();
    if let Ok(mut w) = WINDOW.lock()
        && let Some(w) = w.as_mut()
        && now >= w.start
    {
        let at = u64::try_from(now.duration_since(w.start).as_nanos()).unwrap_or(u64::MAX);
        let edges = &mut w.edges[role as usize];
        if edges.len() >= MAX_EDGES {
            w.dropped += 1;
        } else {
            edges.push((
                at,
                if begin {
                    Edge::FrameBegin
                } else {
                    Edge::FrameEnd
                },
            ));
        }
    }
}

/// `frametime start`: opens the window (`updates` and `flips` so far).
///
/// # Errors
/// A window is already open.
pub fn start(updates: u32, flips: u32) -> Result<(), &'static str> {
    let mut w = WINDOW.lock().map_err(|_| "frametime lock poisoned")?;
    if w.is_some() {
        return Err("frametime already started");
    }
    for role in &TOTALS {
        for t in role {
            t.reset();
        }
    }
    for c in &COUNTERS {
        c.store(0, Ordering::Relaxed);
    }
    if let Ok(mut v) = TALLIES.lock() {
        v.clear();
    }
    let start = Instant::now();
    FLOOR.store(ns(start), Ordering::Relaxed);
    *w = Some(Window {
        start,
        updates,
        flips,
        in_frame: [
            IN_FRAME[0].load(Ordering::Relaxed),
            IN_FRAME[1].load(Ordering::Relaxed),
        ],
        edges: [Vec::new(), Vec::new()],
        dropped: 0,
        owners: HashMap::new(),
    });
    ON.store(true, Ordering::Release);
    Ok(())
}

#[allow(clippy::cast_precision_loss)] // ns totals far below 2^52
fn ms(ns: u64) -> f64 {
    ns as f64 / 1e6
}

/// `frametime stop`: closes the window and reports it in one line,
/// `;`-separated: the window, then `span role kind count exclusive_ms
/// inclusive_ms max_ms`, `count name n`, `cell main_state render_state
/// ms`, `wait role import object port count ms` (the 24 longest owners)
/// and `latency` (update completion to the next flip return: mean, p50,
/// p95, max in ms). `name` names a port.
///
/// # Errors
/// No window is open.
pub fn stop(
    updates: u32,
    flips: u32,
    name: impl Fn(u32) -> String,
) -> Result<String, &'static str> {
    let w = {
        let mut w = WINDOW.lock().map_err(|_| "frametime lock poisoned")?;
        ON.store(false, Ordering::Release);
        w.take().ok_or("frametime has not started")?
    };
    let end = u64::try_from(w.start.elapsed().as_nanos()).unwrap_or(u64::MAX);
    let mut out = format!(
        "wall_ms {:.3} updates {} flips {} dropped_edges {}",
        ms(end),
        updates.saturating_sub(w.updates),
        flips.saturating_sub(w.flips),
        w.dropped
    );
    for role in ROLES {
        for kind in KINDS {
            let t = &TOTALS[role as usize][kind as usize];
            let n = t.count.load(Ordering::Relaxed);
            if n == 0 {
                continue;
            }
            let _ = write!(
                out,
                "; span {} {} {n} {:.3} {:.3} {:.3}",
                role.name(),
                kind.name(),
                ms(t.exclusive.load(Ordering::Relaxed)),
                ms(t.inclusive.load(Ordering::Relaxed)),
                ms(t.max.load(Ordering::Relaxed)),
            );
        }
    }
    for (c, name) in COUNTS {
        let _ = write!(
            out,
            "; count {name} {}",
            COUNTERS[c as usize].load(Ordering::Relaxed)
        );
    }
    if let Ok(v) = TALLIES.lock() {
        for (name, n) in v.iter() {
            let _ = write!(out, "; tally {name} {n}");
        }
    }
    let main = segments(&w.edges[0], end, w.in_frame[0]);
    let render = segments(&w.edges[1], end, w.in_frame[1]);
    for ((a, b), t) in cells(&main, &render) {
        let _ = write!(
            out,
            "; cell {} {} {:.3}",
            a.name(Role::Main),
            b.name(Role::Render),
            ms(t)
        );
    }
    let mut owners: Vec<_> = w.owners.into_iter().collect();
    owners.sort_by(|a, b| b.1.1.cmp(&a.1.1));
    for ((role, import, object, port), (n, t)) in owners.into_iter().take(24) {
        let port = if port == 0 {
            "-".to_string()
        } else {
            name(port)
        };
        let _ = write!(
            out,
            "; wait {} {import} {object:#x} {port} {n} {:.3}",
            role.name(),
            ms(t)
        );
    }
    let ends = |edges: &[(u64, Edge)]| -> Vec<u64> {
        edges
            .iter()
            .filter(|e| e.1 == Edge::FrameEnd)
            .map(|e| e.0)
            .collect()
    };
    let l = latency(&ends(&w.edges[0]), &ends(&w.edges[1]));
    if !l.is_empty() {
        let sum: u64 = l.iter().sum();
        #[allow(clippy::cast_precision_loss)]
        let mean = ms(sum) / l.len() as f64;
        let _ = write!(
            out,
            "; latency update_to_flip_ms {mean:.3} {:.3} {:.3} {:.3}",
            ms(l[l.len() / 2]),
            ms(l[(l.len() * 95).div_ceil(100) - 1]),
            ms(l[l.len() - 1]),
        );
    }
    Ok(out)
}

/// The process's private bytes in MB (0 off Windows).
#[cfg(windows)]
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub fn private_mb() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: a zeroed counters struct of the size the call is told
    unsafe {
        let mut c: PROCESS_MEMORY_COUNTERS_EX = std::mem::zeroed();
        c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        if K32GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut c).cast(), c.cb) == 0 {
            return 0;
        }
        (c.PrivateUsage as u64) >> 20
    }
}

#[cfg(not(windows))]
#[must_use]
pub fn private_mb() -> u64 {
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wait_the_window_opens_in_counts_from_the_window_start() {
        // the window starts at 100: a wait 84..101 counts 1 from 100
        assert_eq!(clamped(100, 84, 17), (100, 1));
        // one that ended before it counts nothing
        assert_eq!(clamped(100, 50, 20), (70, 0));
        // one inside it counts whole
        assert_eq!(clamped(100, 120, 30), (120, 30));
        assert_eq!(clamped(100, 100, 5), (100, 5));
    }

    #[test]
    fn nested_spans_count_each_nanosecond_once() {
        // update 0..100 holding a hook 10..60, which calls the game 20..50,
        // which waits 30..35; then a wait 70..80 measured by its caller
        let mut s = Stack::default();
        let mut got: Vec<Ended> = Vec::new();
        s.enter(Kind::Update, 0);
        s.enter(Kind::ModHook, 10);
        s.enter(Kind::ModCall, 20);
        got.push(s.closed(Kind::Wait, 5));
        got.extend(s.leave(50, 0));
        got.extend(s.leave(60, 0));
        got.push(s.closed(Kind::Wait, 10));
        got.extend(s.leave(100, 0));
        let ex = |k: Kind| -> u64 {
            got.iter()
                .filter(|e| e.kind == k)
                .map(|e| e.exclusive)
                .sum()
        };
        assert_eq!(ex(Kind::Wait), 15);
        assert_eq!(ex(Kind::ModCall), 25);
        assert_eq!(ex(Kind::ModHook), 20);
        assert_eq!(ex(Kind::Update), 40);
        // the exclusive times add up to the outer span's whole time
        assert_eq!(got.iter().map(|e| e.exclusive).sum::<u64>(), 100);
        assert_eq!(got.last().map(|e| e.inclusive), Some(100));
        assert!(s.leave(110, 0).is_none());
    }

    #[test]
    fn a_span_open_at_the_windows_start_counts_from_there() {
        let mut s = Stack::default();
        s.enter(Kind::Update, 10);
        s.enter(Kind::D3d11, 20);
        // the window opens at 50
        let inner = s.leave(60, 50).unwrap();
        assert_eq!((inner.exclusive, inner.inclusive), (10, 10));
        let outer = s.leave(90, 50).unwrap();
        assert_eq!((outer.exclusive, outer.inclusive), (30, 40));
    }

    #[test]
    fn segments_cover_the_window_once() {
        use Edge::{FrameBegin, FrameEnd, SleepBegin, SleepEnd, WaitBegin, WaitEnd};
        // given out of order, with a wait inside the update, a sleep
        // between updates, two waits that overlap, and an edge past the end
        let edges = [
            (40, FrameEnd),
            (10, FrameBegin),
            (20, WaitBegin),
            (25, WaitEnd),
            (50, SleepBegin),
            (60, SleepEnd),
            (70, FrameBegin),
            (75, WaitBegin),
            (80, WaitBegin),
            (85, WaitEnd),
            (90, WaitEnd),
            (500, FrameEnd),
        ];
        let s = segments(&edges, 100, false);
        assert_eq!(
            s,
            vec![
                (0, 10, State::Between),
                (10, 20, State::Frame),
                (20, 25, State::FrameWait),
                (25, 40, State::Frame),
                (40, 50, State::Between),
                (50, 60, State::BetweenSleep),
                (60, 70, State::Between),
                (70, 75, State::Frame),
                (75, 90, State::FrameWait),
                (90, 100, State::Frame),
            ]
        );
        assert_eq!(s.iter().map(|x| x.1 - x.0).sum::<u64>(), 100);
        for pair in s.windows(2) {
            assert_eq!(pair[0].1, pair[1].0);
        }
        // a thread that was inside its frame routine when the window opened
        assert_eq!(
            segments(&[(30, FrameEnd)], 50, true),
            vec![(0, 30, State::Frame), (30, 50, State::Between)]
        );
    }

    #[test]
    fn overlapping_threads_fill_each_instant_into_one_cell() {
        use Edge::{FrameBegin, FrameEnd, WaitBegin, WaitEnd};
        // main: update 0..40 with a wait 30..40, then between
        let main = segments(
            &[
                (0, FrameBegin),
                (30, WaitBegin),
                (40, WaitEnd),
                (40, FrameEnd),
            ],
            100,
            false,
        );
        // render: waits for work 0..20, works 20..60, flip 60..90
        let render = segments(
            &[
                (0, WaitBegin),
                (20, WaitEnd),
                (60, FrameBegin),
                (90, FrameEnd),
            ],
            100,
            false,
        );
        let c = cells(&main, &render);
        assert_eq!(c.values().sum::<u64>(), 100);
        assert_eq!(c[&(State::Frame, State::BetweenWait)], 20);
        assert_eq!(c[&(State::Frame, State::Between)], 10);
        assert_eq!(c[&(State::FrameWait, State::Between)], 10);
        assert_eq!(c[&(State::Between, State::Between)], 30);
        assert_eq!(c[&(State::Between, State::Frame)], 30);
        assert_eq!(c.len(), 5);
    }

    #[test]
    fn a_flip_shows_the_last_update_completed_before_it() {
        // updates end at 10, 40, 70; flips return at 5 (nothing to show
        // yet), 25, 45, 100
        assert_eq!(latency(&[40, 10, 70], &[5, 25, 45, 100]), vec![5, 15, 30]);
        assert!(latency(&[], &[5]).is_empty());
    }

    #[test]
    fn a_closed_window_measures_nothing() {
        // no window is open in the unit tests: the points are no-ops
        assert!(!on());
        let s = span(Kind::Update);
        assert!(!s.0);
        drop(s);
        closed(Kind::Wait, Duration::from_millis(1));
        count(Count::Draws, 3);
        assert_eq!(COUNTERS[Count::Draws as usize].load(Ordering::Relaxed), 0);
        assert_eq!(
            TOTALS[Role::Other as usize][Kind::Wait as usize]
                .count
                .load(Ordering::Relaxed),
            0
        );
    }
}
