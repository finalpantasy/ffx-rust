//! A per-import call counter for the render-thread cost work (lane
//! `guestrender`): how often each import is called and how many bytes the
//! copying ones move, by import index. A development aid: nothing counts
//! until `FFX_HOST_IMPORT_PROF=1` is set (or the harness's `importprof on`),
//! and the counting is one relaxed load per import call when it is off.
//!
//! The harness's `importprof [reset]` replies with the top imports since
//! the last reset (`reset` starts over without a reply's text).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

/// How many import indexes are counted (the player binds a few hundred).
const SLOTS: usize = 2048;

static ON: AtomicBool = AtomicBool::new(false);
#[allow(clippy::declare_interior_mutable_const)] // the array initializer
const ZERO: AtomicU64 = AtomicU64::new(0);
static CALLS: [AtomicU64; SLOTS] = [ZERO; SLOTS];
static BYTES: [AtomicU64; SLOTS] = [ZERO; SLOTS];

/// Turns the counting on or off.
pub fn set(on: bool) {
    ON.store(on, Ordering::Relaxed);
}

/// Whether the environment asks for the counting.
pub fn init_from_env() {
    if std::env::var_os("FFX_HOST_IMPORT_PROF").is_some_and(|v| v != "0") {
        set(true);
    }
}

/// Whether the counting is on.
#[inline]
pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Counts one call of import `i` that moves `bytes` bytes.
#[inline]
pub fn hit(i: usize, bytes: u32) {
    if i < SLOTS {
        let c = &CALLS[i];
        c.store(c.load(Ordering::Relaxed).wrapping_add(1), Ordering::Relaxed);
        let b = &BYTES[i];
        b.store(
            b.load(Ordering::Relaxed).wrapping_add(u64::from(bytes)),
            Ordering::Relaxed,
        );
    }
}

/// The counts so far as `(index, calls, bytes)`, the most called first,
/// and starts over when `reset`.
pub fn take(reset: bool) -> Vec<(usize, u64, u64)> {
    let mut out = Vec::new();
    for i in 0..SLOTS {
        let (c, b) = if reset {
            (
                CALLS[i].swap(0, Ordering::Relaxed),
                BYTES[i].swap(0, Ordering::Relaxed),
            )
        } else {
            (
                CALLS[i].load(Ordering::Relaxed),
                BYTES[i].load(Ordering::Relaxed),
            )
        };
        if c != 0 {
            out.push((i, c, b));
        }
    }
    out.sort_by_key(|&(_, c, _)| std::cmp::Reverse(c));
    out
}
