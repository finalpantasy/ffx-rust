//! Where each game thread is, for the harness's `stacks` command
//! (docs/harness.md, "Two processes"): the host entries it is inside
//! (ports, imports, traps, innermost last) with the `esp` each was entered
//! at. Another thread's Unicorn registers can't be read while it runs, but a
//! thread that waits always waits inside a host entry (an import, a turn of
//! the clock), so the innermost entry's `esp` is where its emulated stack
//! is; the return addresses are found from there.
//!
//! Written by the owning thread on every entry and leave (relaxed stores,
//! no lock); read by the harness thread at any time. A read can see an
//! entry being replaced: a sampling aid, as the hook's `stacks` is.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

/// How many entries of an OS thread [`ENTRIES`] keeps (deeper ones are
/// counted, not kept).
const KEPT: usize = 256;

thread_local! {
    /// This OS thread's host entries (kind in the high word, what in the
    /// low one), innermost last: what [`crate::log::bad_access`] names (the
    /// port that read outside the arena). Plain cells, const-initialized:
    /// no destructor to register, no borrow flag, no growth at an entry
    /// (the `RefCell<Vec>` it was cost all three at every call).
    static ENTRIES: [Cell<u64>; KEPT] = const { [const { Cell::new(0) }; KEPT] };
    /// How many entries are open on this OS thread (kept or not).
    static OPEN: Cell<usize> = const { Cell::new(0) };
}

/// This thread's innermost host entries, innermost first (at most `n`).
#[must_use]
pub fn innermost(n: usize) -> Vec<(Kind, u32)> {
    let open = OPEN.get();
    ENTRIES
        .try_with(|e| {
            (0..open.min(KEPT))
                .rev()
                .take(n)
                .map(|i| {
                    let w = e[i].get();
                    let kind = match w >> 32 {
                        1 => Kind::Port,
                        2 => Kind::Import,
                        _ => Kind::Trap,
                    };
                    #[allow(clippy::cast_possible_truncation)] // the low half
                    (kind, w as u32)
                })
                .collect()
        })
        .unwrap_or_default()
}

/// [`ENTRIES`]' word for an entry.
fn word(kind: Kind, what: u32) -> u64 {
    let k: u64 = match kind {
        Kind::Port => 1,
        Kind::Import => 2,
        Kind::Trap => 3,
    };
    (k << 32) | u64::from(what)
}

/// Host entries kept per thread (deeper ones are counted, not kept).
pub const DEPTH: usize = 16;

/// What a host entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// A port or wrapper of the function table (its address).
    Port,
    /// An import (its index in the bound list).
    Import,
    /// A trap placed at run time (its address).
    Trap,
}

/// What a thread's executor counts on its call and memory paths
/// ([`Spot::count`]; the harness's `calls`): how often each step of a
/// call from Rust runs, to weigh the path's cost per frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum Count {
    /// Calls a routed port made through `ffx_bridge::route` (the
    /// executor's `Router::call`).
    Route,
    /// `Exec::call` entries (from the router or from the host's Rust).
    Call,
    /// ... that reached a `ported!` port.
    PortRouted,
    /// ... a hand-written port.
    PortExec,
    /// ... a hooked port (a chain).
    PortChain,
    /// ... an import's Rust side.
    Import,
    /// ... a trap.
    Trap,
    /// ... a one-instruction leaf.
    Leaf,
    /// Calls whose words were written to the game stack first
    /// (`Exec::on_game_stack`).
    OnStack,
    /// The words so written.
    StackWords,
    /// Game memory reads the router served (`RawMem` in a routed port):
    /// the ones not read in place (`ffx_bridge::route::MemView`), which
    /// are those over a page's end or of an unmapped page.
    Read,
    /// Their bytes.
    ReadBytes,
    /// Game memory writes the router served.
    Write,
    /// Their bytes.
    WriteBytes,
    /// Port frames carved from the game stack (`Router::frame_alloc`).
    Frame,
    /// x87 intrinsic calls (`Router::call_x87`).
    X87,
    /// Calls of a `ported!` port served directly (`FFX_HOST_DIRECT_CALLS`,
    /// `Exec::call_port_direct`), also counted in `Route`, `Call` and
    /// `PortRouted`.
    Direct,
}

impl Count {
    /// Every counter with its name in the harness's `calls` reply.
    pub const ALL: [(Self, &'static str); 17] = [
        (Self::Route, "route"),
        (Self::Call, "call"),
        (Self::PortRouted, "port_routed"),
        (Self::PortExec, "port_exec"),
        (Self::PortChain, "port_chain"),
        (Self::Import, "import"),
        (Self::Trap, "trap"),
        (Self::Leaf, "leaf"),
        (Self::OnStack, "on_stack"),
        (Self::StackWords, "stack_words"),
        (Self::Read, "read"),
        (Self::ReadBytes, "read_bytes"),
        (Self::Write, "write"),
        (Self::WriteBytes, "write_bytes"),
        (Self::Frame, "frame"),
        (Self::X87, "x87"),
        (Self::Direct, "direct"),
    ];
}

/// One host entry as read back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Frame {
    /// What it is.
    pub kind: Kind,
    /// Its address or import index.
    pub what: u32,
    /// `esp` at the entry (at the caller's return address).
    pub esp: u32,
}

/// One thread's host entries.
#[derive(Debug)]
pub struct Spot {
    /// The game thread's id.
    pub id: u32,
    /// Its stack region (`start`, `end`).
    pub stack: (u32, u32),
    depth: AtomicU32,
    /// Each entry's kind and what (`kind << 32 | what`), and its `esp`.
    frames: [(AtomicU64, AtomicU32); DEPTH],
    /// `esp` at the last entry, kept after it is left (where a thread that
    /// runs emulated code was last seen).
    last_esp: AtomicU32,
    /// Inside `emu_start` (after the instance's set-up): only then may
    /// another thread stop its emulator (`TerminateThread`, the watchdog).
    pub emulating: AtomicBool,
    /// The call and memory path's counters ([`Count`]), written by the
    /// owning thread alone.
    counts: [AtomicU64; Count::ALL.len()],
}

impl Spot {
    /// Adds `n` to a counter (the owning thread: a load and a store, no
    /// locked instruction).
    #[inline]
    pub fn count(&self, what: Count, n: u64) {
        let c = &self.counts[what as usize];
        c.store(c.load(Ordering::Relaxed).wrapping_add(n), Ordering::Relaxed);
    }

    /// The counters so far, in [`Count::ALL`]'s order (any thread).
    #[must_use]
    pub fn counts(&self) -> [u64; Count::ALL.len()] {
        std::array::from_fn(|i| self.counts[i].load(Ordering::Relaxed))
    }

    /// A thread's spot.
    #[must_use]
    pub fn new(id: u32, stack: (u32, u32)) -> Self {
        Self {
            id,
            stack,
            depth: AtomicU32::new(0),
            frames: std::array::from_fn(|_| (AtomicU64::new(0), AtomicU32::new(0))),
            last_esp: AtomicU32::new(0),
            emulating: AtomicBool::new(false),
            counts: std::array::from_fn(|_| AtomicU64::new(0)),
        }
    }

    /// The owning thread enters a host entry.
    pub fn enter(&self, kind: Kind, what: u32, esp: u32) {
        let d = self.depth.load(Ordering::Relaxed) as usize;
        if let Some(slot) = self.frames.get(d) {
            slot.0.store(word(kind, what), Ordering::Relaxed);
            slot.1.store(esp, Ordering::Relaxed);
        }
        self.last_esp.store(esp, Ordering::Relaxed);
        self.depth
            .store(u32::try_from(d + 1).unwrap_or(u32::MAX), Ordering::Release);
        let open = OPEN.get();
        if open < KEPT {
            ENTRIES.with(|e| e[open].set(word(kind, what)));
        }
        OPEN.set(open + 1);
    }

    /// The owning thread leaves its innermost host entry.
    pub fn leave(&self) {
        let d = self.depth.load(Ordering::Relaxed);
        self.depth.store(d.saturating_sub(1), Ordering::Release);
        OPEN.set(OPEN.get().saturating_sub(1));
    }

    /// The entries now, outermost first, and how many more were too deep
    /// to keep.
    #[must_use]
    pub fn frames(&self) -> (Vec<Frame>, usize) {
        let d = self.depth.load(Ordering::Acquire) as usize;
        let kept = d.min(DEPTH);
        let frames = self.frames[..kept]
            .iter()
            .map(|(w, esp)| {
                let p = w.load(Ordering::Relaxed);
                let kind = match p >> 32 {
                    1 => Kind::Port,
                    2 => Kind::Import,
                    _ => Kind::Trap,
                };
                #[allow(clippy::cast_possible_truncation)] // the low half
                Frame {
                    kind,
                    what: p as u32,
                    esp: esp.load(Ordering::Relaxed),
                }
            })
            .collect();
        (frames, d - kept)
    }

    /// `esp` at the last entry.
    #[must_use]
    pub fn last_esp(&self) -> u32 {
        self.last_esp.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the entries were when they were a `RefCell<Vec>`: the model
    /// the cells are held against, over random entries and leaves.
    #[test]
    fn innermost_matches_a_vec() {
        let s = Spot::new(1, (0, 0x1000));
        let mut model: Vec<(Kind, u32)> = Vec::new();
        let mut peak = 0;
        let mut x = 0x2545_f491_u32;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x
        };
        // (deep enough to pass what is kept: the innermost then are the
        // deepest kept ones)
        for step in 0..6000 {
            let up = if model.len() < 40 || (step / 1500) % 2 == 0 && model.len() < 400 {
                next() % 4 != 0
            } else {
                next() % 4 == 0
            };
            if up {
                let kind = [Kind::Port, Kind::Import, Kind::Trap][(next() % 3) as usize];
                let what = next();
                s.enter(kind, what, 0);
                model.push((kind, what));
            } else {
                s.leave();
                model.pop();
            }
            peak = peak.max(model.len());
            if step % 7 == 0 {
                for n in [0, 1, 3, 8, 1000] {
                    let kept = &model[..model.len().min(KEPT)];
                    let want: Vec<_> = kept.iter().rev().take(n).copied().collect();
                    assert_eq!(innermost(n), want, "step {step}, n {n}");
                }
            }
        }
        assert!(peak > KEPT);
        while model.pop().is_some() {
            s.leave();
        }
        assert_eq!(innermost(5), Vec::new());
    }

    #[test]
    fn entries_nest_and_unpack() {
        let s = Spot::new(0x1004, (0x0300_0000, 0x0320_0000));
        s.enter(Kind::Port, 0x0042_f520, 0x031f_ff00);
        s.enter(Kind::Import, 17, 0x031f_fe00);
        let (f, more) = s.frames();
        assert_eq!(more, 0);
        assert_eq!(
            f,
            vec![
                Frame {
                    kind: Kind::Port,
                    what: 0x0042_f520,
                    esp: 0x031f_ff00
                },
                Frame {
                    kind: Kind::Import,
                    what: 17,
                    esp: 0x031f_fe00
                },
            ]
        );
        s.leave();
        assert_eq!(s.frames().0.len(), 1);
        assert_eq!(s.last_esp(), 0x031f_fe00);
        s.leave();
        s.leave();
        assert_eq!(s.frames().0, Vec::new());
    }

    #[test]
    fn too_deep_entries_are_counted() {
        let s = Spot::new(1, (0, 0x1000));
        for i in 0..u32::try_from(DEPTH).unwrap() + 3 {
            s.enter(Kind::Trap, i, 0x800 - i);
        }
        let (f, more) = s.frames();
        assert_eq!((f.len(), more), (DEPTH, 3));
        for _ in 0..3 {
            s.leave();
        }
        assert_eq!(s.frames(), (f, 0));
    }

    #[test]
    fn the_thread_knows_its_innermost_entries() {
        let s = Spot::new(2, (0, 0x1000));
        let before = innermost(8).len();
        s.enter(Kind::Port, 0x0040_1000, 0x100);
        s.enter(Kind::Import, 7, 0xf0);
        let got = innermost(2);
        assert_eq!(got, vec![(Kind::Import, 7), (Kind::Port, 0x0040_1000)]);
        s.leave();
        assert_eq!(innermost(1), vec![(Kind::Port, 0x0040_1000)]);
        s.leave();
        assert_eq!(innermost(8).len(), before);
    }
}
