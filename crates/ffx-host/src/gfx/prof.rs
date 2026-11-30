//! Opt-in counters of the layer's work per `Present` (measurement only:
//! `FFX_HOST_GFX_PROF=1`; no document describes them, and the frame-time
//! spans of `crate::perf` are meant to replace them).
//!
//! Off, a measuring point costs one relaxed atomic load. On, the totals
//! since the last report go to stderr every [`EVERY`] presents as
//! per-present means, with the methods called most. The times are
//! inclusive (a span inside another is counted in both).
//!
//! The `*_allocs` counters read 0 in every build of this tree: nothing
//! here counts allocations. They were read from a build with a counting
//! `#[global_allocator]` added by hand that bumped [`ALLOCS`], which was
//! never committed.

use std::collections::BTreeMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering::Relaxed};
use std::time::Instant;

/// Presents per report.
const EVERY: u64 = 256;

/// What is counted. The `*Ns` ones are wall nanoseconds.
#[derive(Clone, Copy)]
#[repr(usize)]
pub enum C {
    /// Method calls, and the time inside `gfx::method` (the lock's wait
    /// and the `Present` included).
    Methods,
    MethodNs,
    /// `Gfx::present`, all of it.
    PresentNs,
    /// The back end's `op` (the draws' recording included).
    OpNs,
    /// The back end's part of the draws alone.
    DrawNs,
    /// The flush: the arenas' writes, the encoding, the submit.
    UploadNs,
    EncodeNs,
    SubmitNs,
    /// The wait for the submission two frames back, and the poll after.
    PollWaitNs,
    PollNs,
    ShowNs,
    /// The whole flush.
    FlushNs,
    Flushes,
    Cmds,
    Draws,
    Passes,
    BindGroupsMade,
    BindGroupHits,
    /// The arenas' bytes (uniform, geometry, upload) and the direct
    /// queue writes' bytes.
    UniformBytes,
    GeometryBytes,
    UploadBytes,
    DirectBytes,
    /// `touch_view_texture`: calls and objects visited.
    Touches,
    TouchVisited,
    /// Heap allocations (0 without the counting allocator): inside
    /// `gfx::method` (the flush included), and inside the flush.
    MethodAllocs,
    FlushAllocs,
    DrawAllocs,
    /// `set_*` calls made on render passes, and the ones skipped.
    Sets,
    SetsSkipped,
}

const N: usize = C::SetsSkipped as usize + 1;
const NAMES: [&str; N] = [
    "methods",
    "method_ns",
    "present_ns",
    "op_ns",
    "draw_ns",
    "upload_ns",
    "encode_ns",
    "submit_ns",
    "poll_wait_ns",
    "poll_ns",
    "show_ns",
    "flush_ns",
    "flushes",
    "cmds",
    "draws",
    "passes",
    "bind_groups_made",
    "bind_group_hits",
    "uniform_bytes",
    "geometry_bytes",
    "upload_bytes",
    "direct_bytes",
    "touches",
    "touch_visited",
    "method_allocs",
    "flush_allocs",
    "draw_allocs",
    "sets",
    "sets_skipped",
];

static STATE: AtomicU8 = AtomicU8::new(0);
static V: [AtomicU64; N] = [const { AtomicU64::new(0) }; N];
static PRESENTS: AtomicU64 = AtomicU64::new(0);
static LAST: Mutex<Option<(Instant, BTreeMap<String, u64>)>> = Mutex::new(None);

/// Whether the counters run.
#[inline]
pub fn on() -> bool {
    match STATE.load(Relaxed) {
        2 => true,
        1 => false,
        _ => {
            let on = std::env::var("FFX_HOST_GFX_PROF").is_ok_and(|v| v == "1");
            STATE.store(if on { 2 } else { 1 }, Relaxed);
            on
        }
    }
}

/// Adds `n` to a counter.
#[inline]
pub fn add(c: C, n: u64) {
    if on() {
        V[c as usize].fetch_add(n, Relaxed);
    }
}

/// The start of a timed stretch (none when off).
#[inline]
pub fn start() -> Option<Instant> {
    on().then(Instant::now)
}

/// Ends a timed stretch.
#[inline]
pub fn end(c: C, t: Option<Instant>) {
    if let Some(t) = t {
        let ns = u64::try_from(t.elapsed().as_nanos()).unwrap_or(u64::MAX);
        V[c as usize].fetch_add(ns, Relaxed);
    }
}

/// This thread's heap allocations so far (0 without the counting
/// allocator, a measurement build's).
#[inline]
pub fn allocs() -> u64 {
    ALLOCS.with(std::cell::Cell::get)
}

/// Times a stretch (and counts its allocations) until dropped.
pub struct Span(C, Option<C>, Option<Instant>, u64);

/// A stretch that ends when the value is dropped.
#[inline]
pub fn span(time: C, allocs_into: Option<C>) -> Span {
    let t = start();
    Span(time, allocs_into, t, if t.is_some() { allocs() } else { 0 })
}

impl Drop for Span {
    fn drop(&mut self) {
        if self.2.is_some() {
            end(self.0, self.2);
            if let Some(c) = self.1 {
                V[c as usize].fetch_add(allocs() - self.3, Relaxed);
            }
        }
    }
}

thread_local! {
    /// Bumped by the counting allocator of a measurement build.
    pub static ALLOCS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// One `Present` was made: reports every [`EVERY`]. `counts` are the
/// layer's calls per method so far.
pub fn present(counts: &dyn Fn() -> BTreeMap<String, u64>) {
    if !on() {
        return;
    }
    let n = PRESENTS.fetch_add(1, Relaxed) + 1;
    if !n.is_multiple_of(EVERY) {
        return;
    }
    let now = Instant::now();
    let counts = counts();
    let mut last = LAST.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut line = String::new();
    #[allow(clippy::cast_precision_loss)]
    let per = EVERY as f64;
    #[allow(clippy::cast_precision_loss)]
    for (i, name) in NAMES.iter().enumerate() {
        let v = V[i].swap(0, Relaxed) as f64 / per;
        if let Some(ms) = name.strip_suffix("_ns") {
            line.push_str(&format!(" {ms}_ms={:.4}", v / 1e6));
        } else {
            line.push_str(&format!(" {name}={v:.1}"));
        }
    }
    let mut top = String::new();
    if let Some((then, before)) = last.as_ref() {
        #[allow(clippy::cast_precision_loss)]
        let ms = now.duration_since(*then).as_secs_f64() * 1e3 / per;
        line.push_str(&format!(" wall_ms={ms:.4}"));
        let mut d: Vec<(u64, &String)> = counts
            .iter()
            .map(|(k, v)| (v - before.get(k).copied().unwrap_or(0), k))
            .filter(|(v, _)| *v > 0)
            .collect();
        d.sort_by(|a, b| b.0.cmp(&a.0));
        #[allow(clippy::cast_precision_loss)]
        for (v, k) in d {
            top.push_str(&format!(" {k}={:.2}", v as f64 / per));
        }
    }
    eprintln!("gfxprof: presents={n}{line}");
    if !top.is_empty() {
        eprintln!("gfxprof-methods: presents={n}{top}");
    }
    *last = Some((now, counts));
}
