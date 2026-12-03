//! A per-edge call counter for the router-overhead work (lane
//! `directcalls`): how often a port (or import, or trap) calls another
//! address through `ffx_bridge::route`, by (caller, callee). A development
//! aid: nothing counts until `FFX_HOST_EDGE_PROF=1` is set (or the
//! harness's `edgeprof on`), and the check is one relaxed load per routed
//! call when it is off. The counting takes a lock, so a counting run is
//! for counts, not for timing.
//!
//! The harness's `edgeprof [reset]` replies with the top edges since the
//! last reset; `edgeprof dump PATH` writes every edge to a TSV file.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

static ON: AtomicBool = AtomicBool::new(false);
static EDGES: Mutex<Option<HashMap<Edge, u64>>> = Mutex::new(None);

/// What the callee turned out to be.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Callee {
    /// A `ported!` port (served by the fast routed path).
    Routed,
    /// A hand-written or hooked port.
    OtherPort,
    /// Anything else (an import stub, a trap, a thunk, game code).
    Other,
}

/// One edge: the innermost host entry when the call was made, and the
/// address called.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Edge {
    /// The game thread's id.
    pub thread: u32,
    /// The caller's kind (0: none, 1: port, 2: import, 3: trap).
    pub kind: u8,
    /// The caller's address (or import index).
    pub caller: u32,
    /// The address called.
    pub callee: u32,
    /// What it was.
    pub class: Callee,
}

/// Turns the counting on or off.
pub fn set(on: bool) {
    ON.store(on, Ordering::Relaxed);
}

/// Turns the counting on when the environment asks for it.
pub fn init_from_env() {
    if std::env::var_os("FFX_HOST_EDGE_PROF").is_some_and(|v| v != "0") {
        set(true);
    }
}

/// Whether the counting is on.
#[inline]
pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Counts one call.
pub fn hit(edge: Edge) {
    if let Ok(mut g) = EDGES.lock() {
        *g.get_or_insert_with(HashMap::new).entry(edge).or_default() += 1;
    }
}

/// The edges so far, the most called first, and starts over when `reset`.
pub fn take(reset: bool) -> Vec<(Edge, u64)> {
    let Ok(mut g) = EDGES.lock() else {
        return Vec::new();
    };
    let mut v: Vec<(Edge, u64)> = if reset {
        g.take().unwrap_or_default().into_iter().collect()
    } else {
        g.as_ref()
            .map(|m| m.iter().map(|(&e, &n)| (e, n)).collect())
            .unwrap_or_default()
    };
    v.sort_by_key(|&(e, n)| (std::cmp::Reverse(n), e));
    v
}
