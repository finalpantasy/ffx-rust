//! The executor's call and memory paths on a synthetic image (no
//! `FFX.exe`, no emulator): a micro-benchmark of a call from a routed port
//! and of a scalar game memory access (`bench_*`, ignored: run it in a
//! release build), and the differential tests of the fast paths against
//! the implementations they replaced.
//!
//! ```text
//! cargo test --release -p ffx-host --lib --no-default-features \
//!     exec::fastpath_tests::bench -- --ignored --nocapture
//! ```

use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

use ffx_bridge::{Mem as _, RawMem, route};

use super::{Exec, Shared, Trap};
use crate::arena::Arena;
use crate::image::{Image, Import, Section};
use crate::table::{Args, Conv, Entry, Port, Ret, Table};

/// The synthetic image: one code and one data section.
pub(super) const IMAGE: u32 = ffx_bridge::IMAGE_BASE;
pub(super) const TEXT: u32 = IMAGE + 0x1000;
pub(crate) const DATA: u32 = IMAGE + 0x9000;
/// The import address table, in the data section.
pub(super) const IAT: u32 = DATA + 0x6000;
const IMAGE_SIZE: u32 = 0x1_0000;

/// An executor over a synthetic image with `table`'s ports and `imports`
/// (DLL, name) bound as the loader binds `FFX.exe`'s.
pub(crate) fn boot(table: Table, imports: &[(&str, &str)]) -> Exec {
    let arena = Arc::new(Arena::new().unwrap());
    arena.map(IMAGE, IMAGE_SIZE, "image").unwrap();
    let image = Image {
        base: IMAGE,
        size: IMAGE_SIZE,
        entry: TEXT,
        sections: vec![
            Section {
                name: ".text".into(),
                start: TEXT,
                size: DATA - TEXT,
                code: true,
            },
            Section {
                name: ".data".into(),
                start: DATA,
                size: IMAGE + IMAGE_SIZE - DATA,
                code: false,
            },
        ],
        imports: (0u32..)
            .zip(imports)
            .map(|(i, (dll, name))| Import {
                dll: (*dll).into(),
                name: (*name).into(),
                slot: IAT + 4 * i,
            })
            .collect(),
        x87: ffx_fpu::Sites {
            build: None,
            at: Vec::new(),
        },
    };
    let root = std::env::temp_dir().join("ffx-host-fastpath-tests");
    let files = crate::files::Files::new(&root);
    let shared = Shared::new(arena, image, Vec::new(), table, files).unwrap();
    Exec::new(shared).unwrap()
}

/// The stub of import number `i` (what its IAT slot holds).
pub(super) fn import_stub(e: &Exec, i: u32) -> u32 {
    e.mem().read::<u32>(IAT + 4 * i)
}

pub(super) fn routed(name: &'static str, conv: Conv, words: usize, f: fn(&Args) -> Ret) -> Entry {
    Entry {
        name,
        conv,
        words,
        port: Port::Routed(f),
    }
}

fn mem() -> RawMem {
    RawMem::new(IMAGE)
}

fn word(a: &Args, i: usize) -> u32 {
    a.stack.get(i).copied().unwrap_or(0)
}

mod bench {
    use super::*;

    const LEAF: u32 = TEXT + 0x100;
    const LEAF_THIS: u32 = TEXT + 0x110;
    const LEAF_EXEC: u32 = TEXT + 0x120;
    const TRAP: u32 = TEXT + 0x130;
    const LEAF_SLOTS: u32 = TEXT + 0x140;
    const DRIVER: u32 = TEXT + 0x200;
    const CELLS: u32 = DATA + 0x100;

    fn leaf(a: &Args) -> Ret {
        Ret::eax(word(a, 0).wrapping_add(word(a, 1)))
    }

    fn leaf_this(a: &Args) -> Ret {
        Ret::eax(a.ecx.wrapping_add(word(a, 0)))
    }

    /// As `ported!` makes a shim that takes its caller's slots.
    fn leaf_slots(a: &Args) -> Ret {
        if a.slots == 0
            && let Some(r) = route::with_slots(a, leaf_slots)
        {
            return r;
        }
        Ret::eax(word(a, 0).wrapping_add(mem().read::<u32>(a.slots + 4)))
    }

    fn leaf_exec(_: &mut Exec, a: &Args) -> Ret {
        Ret::eax(word(a, 0).wrapping_add(word(a, 1)))
    }

    fn trap(_: &mut Exec, tag: u32, a: &Args) -> Ret {
        Ret::eax(word(a, 0).wrapping_add(tag))
    }

    /// `driver(case, n, a, b)`: runs case `case` `n` times, as a port's
    /// body would.
    #[allow(clippy::too_many_lines)] // one arm per case
    fn driver(a: &Args) -> Ret {
        let (case, n) = (word(a, 0), word(a, 1));
        let (x, y) = (black_box(word(a, 2)), black_box(word(a, 3)));
        let mut m = mem();
        let mut s = 0u32;
        match case {
            // the loop alone
            0 => {
                for i in 0..n {
                    s = s.wrapping_add(black_box(i));
                }
            }
            // a cdecl port with the twelve words the ports' `call_cdecl` pads to
            1 => {
                for i in 0..n {
                    let w = [i, 1, 2, 3, 4, 5, 0, 0, 0, 0, 0, 0];
                    s = s.wrapping_add(route::cdecl::<u32>(x, &w));
                }
            }
            // ... with the six of `RawMem::call`
            2 => {
                for i in 0..n {
                    s = s.wrapping_add(route::cdecl::<u32>(x, &[i, 1, 2, 3, 4, 5]));
                }
            }
            // ... with exactly its two
            3 => {
                for i in 0..n {
                    s = s.wrapping_add(route::cdecl::<u32>(x, &[i, 1]));
                }
            }
            // ... with none
            4 => {
                for _ in 0..n {
                    s = s.wrapping_add(route::cdecl::<u32>(x, &[]));
                }
            }
            // a thiscall port with one stack word
            5 => {
                for i in 0..n {
                    s = s.wrapping_add(route::thiscall::<u32>(x, i, &[7]));
                }
            }
            // an import with one word, then one with none
            6 => {
                for i in 0..n {
                    route::stdcall::<()>(x, &[i]);
                }
            }
            7 => {
                for _ in 0..n {
                    s = s.wrapping_add(route::stdcall::<u32>(x, &[]));
                }
            }
            // scalar reads and writes of game memory
            10 => {
                for i in 0..n {
                    s = s.wrapping_add(m.read::<u32>(x + ((i & 0x3f) << 2)));
                }
            }
            11 => {
                for i in 0..n {
                    s = s.wrapping_add(u32::from(m.read::<u8>(x + (i & 0xff))));
                }
            }
            12 => {
                let mut f = 0.0f32;
                for i in 0..n {
                    f += m.read::<f32>(x + ((i & 0x3f) << 2));
                }
                s = f.to_bits();
            }
            13 => {
                for i in 0..n {
                    m.write::<u32>(x + ((i & 0x3f) << 2), i ^ y);
                }
            }
            14 => {
                for i in 0..n {
                    let v = m.read::<[f32; 4]>(x + ((i & 0xf) << 4));
                    s = s.wrapping_add(v[0].to_bits() ^ v[3].to_bits());
                }
            }
            15 => {
                for i in 0..n {
                    let v = m.read::<u64>(x + ((i & 0x1f) << 3));
                    #[allow(clippy::cast_possible_truncation)] // a checksum
                    {
                        s = s.wrapping_add(v as u32);
                    }
                }
            }
            // the same words through the router, as every access went
            17 => {
                for i in 0..n {
                    let mut b = [0u8; 64];
                    RawMem::read_routed(x + ((i & 0x3f) << 2), &mut b[..4]);
                    s = s.wrapping_add(u32::from_le_bytes([b[0], b[1], b[2], b[3]]));
                }
            }
            18 => {
                for i in 0..n {
                    let mut b = [0u8; 64];
                    b[..4].copy_from_slice(&(i ^ y).to_le_bytes());
                    RawMem::write_routed(x + ((i & 0x3f) << 2), &b[..4]);
                }
            }
            // the read-modify-write of a counter in a struct
            16 => {
                for i in 0..n {
                    let at = x + ((i & 0x3f) << 2);
                    let v = m.read::<u32>(at);
                    m.write::<u32>(at, v.wrapping_add(y));
                }
            }
            _ => {}
        }
        Ret::eax(s)
    }

    fn table() -> Table {
        let mut t = Table::new();
        t.register(LEAF, routed("leaf", Conv::Cdecl, 2, leaf));
        t.register(LEAF_THIS, routed("leaf_this", Conv::Thiscall, 1, leaf_this));
        t.register(
            LEAF_EXEC,
            Entry {
                name: "leaf_exec",
                conv: Conv::Cdecl,
                words: 2,
                port: Port::Exec(leaf_exec),
            },
        );
        t.register(LEAF_SLOTS, routed("leaf_slots", Conv::Cdecl, 2, leaf_slots));
        t.register(DRIVER, routed("driver", Conv::Cdecl, 4, driver));
        t
    }

    /// The best of several timed runs of a case, in nanoseconds per pass.
    fn time(e: &mut Exec, case: u32, n: u32, x: u32) -> f64 {
        let mut best = f64::MAX;
        for _ in 0..9 {
            let t = Instant::now();
            black_box(e.call_cdecl(DRIVER, &[case, n, x, 3]).unwrap());
            let ns = t.elapsed().as_secs_f64() * 1e9 / f64::from(n);
            best = best.min(ns);
        }
        best
    }

    /// The cost of the pieces of an `Exec::call` of a port, one by one
    /// (ns per pass, the best of nine).
    #[test]
    #[ignore = "a timing: run it alone, in a release build, with --nocapture"]
    #[allow(clippy::many_single_char_names)] // a timing's `n`, `a`, `v`, `e`
    fn bench_call_pieces() {
        use crate::exec::{RegisterX86, spot};
        let mut e = boot(table(), &[]);
        let n = 4_000_000u32;
        let best = |f: &mut dyn FnMut()| {
            let mut best = f64::MAX;
            for _ in 0..9 {
                let t = Instant::now();
                for _ in 0..n {
                    f();
                }
                best = best.min(t.elapsed().as_secs_f64() * 1e9 / f64::from(n));
            }
            best
        };
        let base = best(&mut || {
            black_box(1u32);
        });
        println!("bench piece loop {base:.2} ns");
        let a = black_box(LEAF);
        let v = best(&mut || {
            black_box(e.shared.table.get(black_box(a)));
        });
        println!("bench piece table_get {v:.2} ns");
        let mut hashed = crate::table::AddrMap::<u64>::default();
        let v = best(&mut || {
            *hashed.entry(black_box(a)).or_default() += 1;
        });
        println!("bench piece stats_entry_hashed {v:.2} ns");
        let (_, id) = e.shared.table.get_numbered(a).unwrap();
        let v = best(&mut || {
            e.stats.ports.hit(black_box(id), black_box(a));
        });
        println!("bench piece stats_hit_dense {v:.2} ns");
        let v = best(&mut || {
            black_box(e.halted());
        });
        println!("bench piece halted {v:.2} ns");
        let v = best(&mut || {
            black_box(e.reg(RegisterX86::ESP).ok());
        });
        println!("bench piece reg_esp {v:.2} ns");
        let sp = e.spot.clone();
        let v = best(&mut || {
            sp.enter(spot::Kind::Port, black_box(a), black_box(0x100));
            sp.leave();
        });
        println!("bench piece spot_enter_leave {v:.2} ns");
        let v = best(&mut || {
            sp.count(spot::Count::Call, 1);
            sp.count(spot::Count::PortRouted, 1);
            sp.count(spot::Count::Route, 1);
        });
        println!("bench piece spot_3_counts {v:.2} ns");
        let v = best(&mut || {
            black_box(super::super::watched(black_box("leaf")));
        });
        println!("bench piece watched {v:.2} ns");
        let v = best(&mut || {
            let view = Some(e.shared.arena.view());
            let me: &mut dyn route::Router = &mut e;
            // SAFETY: as `run_port_inner`'s
            let g = unsafe { route::enter_viewed(std::ptr::NonNull::from(me), view) };
            drop(black_box(g));
        });
        println!("bench piece view_enter_drop {v:.2} ns");
        let v = best(&mut || {
            black_box(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || black_box(3u32),
            )))
            .ok();
        });
        println!("bench piece catch_unwind {v:.2} ns");
        let args = Args {
            ecx: 0,
            edx: 0,
            stack: vec![1, 2],
            slots: 0,
        };
        let v = best(&mut || {
            black_box(e.call(black_box(LEAF), Conv::Cdecl, &args).unwrap());
        });
        println!("bench piece exec_call_routed_direct {v:.2} ns");
        let v = best(&mut || {
            black_box(e.call(black_box(LEAF_EXEC), Conv::Cdecl, &args).unwrap());
        });
        println!("bench piece exec_call_exec_direct {v:.2} ns");
        let v = best(&mut || {
            black_box(route::cdecl::<u32>(black_box(LEAF), &[1, 2]));
        });
        println!("bench piece route_cdecl_no_router {v:.2} ns");
    }

    #[test]
    #[ignore = "a timing: run it alone, in a release build, with --nocapture"]
    fn bench_call_and_memory_paths() {
        let mut e = boot(
            table(),
            &[
                ("KERNEL32.dll", "SetLastError"),
                ("KERNEL32.dll", "GetLastError"),
            ],
        );
        e.shared().add_trap(
            TRAP,
            Trap {
                run: trap,
                tag: 1,
                conv: Conv::Cdecl,
                words: 2,
            },
        );
        let (set, get) = (import_stub(&e, 0), import_stub(&e, 1));
        // the imports are the Rust sides
        assert_eq!(e.call_cdecl(DRIVER, &[6, 1, set, 0]).unwrap(), 0);
        assert_eq!(e.call_stdcall(get, &[]).unwrap(), 0);
        assert_eq!(
            e.call_cdecl(DRIVER, &[1, 4, LEAF, 0]).unwrap(),
            1 + 2 + 3 + 4
        );
        let base = time(&mut e, 0, 4_000_000, 0);
        println!("bench loop_only {base:.2} ns");
        let calls: [(&str, u32, u32); 12] = [
            ("call_port_12_words", 1, LEAF),
            ("call_slots_port_12_words", 1, LEAF_SLOTS),
            ("call_slots_port_2_words", 3, LEAF_SLOTS),
            ("call_port_6_words", 2, LEAF),
            ("call_port_2_words", 3, LEAF),
            ("call_port_0_words", 4, LEAF),
            ("call_port_thiscall_1_word", 5, LEAF_THIS),
            ("call_exec_port_12_words", 1, LEAF_EXEC),
            ("call_trap_12_words", 1, TRAP),
            ("call_import_1_word", 6, set),
            ("call_import_0_words", 7, get),
            ("call_port_2_words_again", 3, LEAF),
        ];
        for (name, case, x) in calls {
            let ns = time(&mut e, case, 400_000, x);
            println!("bench {name} {ns:.1} ns");
        }
        // the executor's path as it was (every port's words to the game
        // stack word by word, the arguments cloned), under the same router
        e.reference = true;
        for (name, case, x) in calls {
            let ns = time(&mut e, case, 400_000, x);
            println!("bench reference_{name} {ns:.1} ns");
        }
        e.reference = false;
        // the direct port-to-port path (FFX_HOST_DIRECT_CALLS=1)
        e.shared().set_direct_calls(true);
        for (name, case, x) in calls {
            let ns = time(&mut e, case, 400_000, x);
            println!("bench direct_{name} {ns:.1} ns");
        }
        e.shared().set_direct_calls(false);
        let accesses: [(&str, u32); 9] = [
            ("read_u32", 10),
            ("routed_read_u32", 17),
            ("routed_write_u32", 18),
            ("read_u8", 11),
            ("read_f32", 12),
            ("write_u32", 13),
            ("read_4_f32", 14),
            ("read_u64", 15),
            ("read_then_write_u32", 16),
        ];
        for (name, case) in accesses {
            let ns = time(&mut e, case, 4_000_000, CELLS);
            println!("bench {name} {ns:.2} ns");
        }
        assert!(e.stopped().is_none());
    }
}

/// The fast paths against the paths they replaced, on the same inputs:
/// two executors over identical synthetic images, one with
/// [`Exec::reference`] set (every routed port's words written to the game
/// stack word by word, the arguments cloned), and the in-place memory
/// access against the router's.
mod diff {
    use std::cell::{Cell, RefCell};

    use super::*;
    use crate::exec::{Next, Stop, spot};
    use crate::table::Link;
    use crate::{Error, Result};

    const PLAIN: u32 = TEXT + 0x400;
    const STD: u32 = TEXT + 0x410;
    const THIS: u32 = TEXT + 0x420;
    const FAST: u32 = TEXT + 0x430;
    const FCP: u32 = TEXT + 0x440;
    const SLOTS: u32 = TEXT + 0x450;
    const SLOTS_THIS: u32 = TEXT + 0x460;
    const NEST: u32 = TEXT + 0x470;
    const EXEC_PORT: u32 = TEXT + 0x480;
    const WRAPPED: u32 = TEXT + 0x490;
    const CHAINED: u32 = TEXT + 0x4a0;
    const PANICS: u32 = TEXT + 0x4b0;
    const HALTS: u32 = TEXT + 0x4c0;
    const FRAMES: u32 = TEXT + 0x4d0;
    const TRAP_AT: u32 = TEXT + 0x4e0;
    const SLOTS_HALT: u32 = TEXT + 0x4f0;
    const LEAF_AT: u32 = TEXT + 0x500;
    const MEM_CASE: u32 = TEXT + 0x510;
    const SLOTS_NEST: u32 = TEXT + 0x520;
    /// `jmp [IAT]` (an import thunk) and `jmp PLAIN`.
    const THUNK_IMP: u32 = TEXT + 0x540;
    const THUNK_JMP: u32 = TEXT + 0x550;
    /// Routed ports that call on: `relay(target, words...)`, and one that
    /// first takes all the game stack's room (then calls `a.stack[1]`).
    const RELAY: u32 = TEXT + 0x560;
    const RELAY_FULL: u32 = TEXT + 0x570;
    /// Where the ports write (the data section).
    const OUT: u32 = DATA + 0x400;
    const TEXT_BUF: u32 = DATA + 0x800;
    const FORMAT: u32 = DATA + 0x900;

    /// What a port saw, for the comparison.
    #[derive(Debug, Clone, PartialEq)]
    enum Seen {
        /// A port's arguments as its shim decodes them.
        Port {
            id: u32,
            ecx: u32,
            edx: u32,
            stack: Vec<u32>,
        },
        /// A shim that takes its caller's slots: the address (only for a
        /// call from the test itself: under other ports the old path's
        /// stack is deeper by its words), the words read there and the
        /// word under them, and whether its store there read back.
        Slots {
            id: u32,
            at: Option<u32>,
            words: Vec<u32>,
            under: u32,
            aligned: bool,
            stored: bool,
        },
        /// A port's frames: zeroed, aligned, apart, kept over calls.
        Frame {
            zeroed: bool,
            aligned: bool,
            apart: bool,
            kept: bool,
            scratch: bool,
        },
        /// A hook or wrapper ran.
        Hook(u32, u32),
    }

    thread_local! {
        static LOG: RefCell<Vec<Seen>> = const { RefCell::new(Vec::new()) };
        static DEPTH: Cell<u32> = const { Cell::new(0) };
        /// `SetLastError`, `GetLastError`, `wsprintfA`.
        static STUBS: Cell<[u32; 3]> = const { Cell::new([0; 3]) };
        /// The memory cases' buffer.
        static BYTES: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
        /// Whether [`pair`]'s fast executor has the direct port-to-port
        /// calls on (`FFX_HOST_DIRECT_CALLS`): the `direct_` tests set it
        /// and run a test of the pair again.
        static DIRECT_PAIR: Cell<bool> = const { Cell::new(false) };
    }

    fn log(s: Seen) {
        LOG.with(|l| l.borrow_mut().push(s));
    }

    /// One more port on this thread until dropped.
    struct Deeper;

    impl Deeper {
        fn new() -> (Self, u32) {
            let d = DEPTH.with(|d| d.replace(d.get() + 1));
            (Self, d)
        }
    }

    impl Drop for Deeper {
        fn drop(&mut self) {
            DEPTH.with(|d| d.set(d.get() - 1));
        }
    }

    fn sum(a: &Args) -> u32 {
        a.stack
            .iter()
            .fold(a.ecx ^ a.edx.rotate_left(7), |s, w| s.rotate_left(5) ^ w)
    }

    fn seen(id: u32, a: &Args) -> u32 {
        log(Seen::Port {
            id,
            ecx: a.ecx,
            edx: a.edx,
            stack: a.stack.clone(),
        });
        sum(a) ^ id
    }

    fn plain(a: &Args) -> Ret {
        let _d = Deeper::new();
        Ret::eax(seen(PLAIN, a))
    }

    fn stdcall_port(a: &Args) -> Ret {
        let _d = Deeper::new();
        let s = seen(STD, a);
        Ret::u64(u64::from(s) << 32 | u64::from(!s))
    }

    fn this(a: &Args) -> Ret {
        let _d = Deeper::new();
        Ret::st0(f64::from(seen(THIS, a)) + 0.25)
    }

    fn fast(a: &Args) -> Ret {
        let _d = Deeper::new();
        let s = seen(FAST, a);
        mem().write(OUT + 0x40, s);
        Ret::VOID
    }

    fn fcp(a: &Args) -> Ret {
        let _d = Deeper::new();
        Ret::eax(seen(FCP, a))
    }

    /// What `ported!` makes of a `; slots` shim: from Rust, the words on
    /// the game stack first.
    fn takes_slots(id: u32, a: &Args, run: fn(&Args) -> Ret) -> Ret {
        if a.slots == 0
            && let Some(r) = route::with_slots(a, run)
        {
            return r;
        }
        let (_d, depth) = Deeper::new();
        let mut m = mem();
        let words: Vec<u32> = (0u32..)
            .zip(&a.stack)
            .map(|(i, _)| m.read(a.slots + 4 * i))
            .collect();
        // the original stores into its own first argument slot
        let stored = if a.stack.is_empty() {
            true
        } else {
            m.write(a.slots, !a.stack[0]);
            m.read::<u32>(a.slots) == !a.stack[0]
        };
        log(Seen::Slots {
            id,
            at: (depth == 0).then_some(a.slots),
            words,
            under: m.read(a.slots.wrapping_sub(4)),
            aligned: a.slots % 4 == 0 && a.slots != 0,
            stored,
        });
        Ret::eax(seen(id, a))
    }

    fn slots(a: &Args) -> Ret {
        takes_slots(SLOTS, a, slots)
    }

    fn slots_this(a: &Args) -> Ret {
        takes_slots(SLOTS_THIS, a, slots_this)
    }

    /// A slots shim whose callee ends the thread: it is unwound with its
    /// words on the game stack.
    fn slots_halt(a: &Args) -> Ret {
        if a.slots == 0
            && let Some(r) = route::with_slots(a, slots_halt)
        {
            return r;
        }
        let _d = Deeper::new();
        seen(SLOTS_HALT, a);
        let frame = route::with(|r| r.frame_alloc(0x20)).unwrap_or(0);
        mem().write(frame, 1u32);
        let r = route::cdecl::<u32>(HALTS, &[1, 2, 3]);
        // not reached: the call unwinds
        log(Seen::Hook(SLOTS_HALT, r));
        Ret::eax(r)
    }

    /// A slots shim that calls on with its words on the game stack: itself
    /// (`a.stack[0]` deep), another slots shim and a plain port. Each
    /// nested call takes and returns the executor's kept buffers under
    /// this one's; its own words must be where they were after.
    fn slots_nest(a: &Args) -> Ret {
        if a.slots == 0
            && let Some(r) = route::with_slots(a, slots_nest)
        {
            return r;
        }
        let _d = Deeper::new();
        let read = |a: &Args| -> Vec<u32> {
            let mut m = mem();
            (0u32..)
                .zip(&a.stack)
                .map(|(i, _)| m.read(a.slots + 4 * i))
                .collect()
        };
        let before = read(a);
        let mut r = seen(SLOTS_NEST, a);
        if a.stack[0] > 0 {
            let w = [a.stack[0] - 1, a.stack[1].rotate_left(3) ^ r, 5, 6];
            r ^= route::cdecl::<u32>(SLOTS_NEST, &w);
        }
        r ^= route::cdecl::<u32>(SLOTS, &[r, 2, 3]);
        r ^= route::cdecl::<u32>(PLAIN, &[r, 1]);
        let kept = before == a.stack && read(a) == before;
        log(Seen::Hook(SLOTS_NEST, u32::from(kept)));
        Ret::eax(r)
    }

    fn exec_port(e: &mut Exec, a: &Args) -> Ret {
        log(Seen::Hook(EXEC_PORT, a.slots.min(1)));
        let inner = e.call_cdecl(PLAIN, &[sum(a), 9]).unwrap_or(0xbad);
        let s = e.call_cdecl(SLOTS, &[inner, 8, 7]).unwrap_or(0xbad);
        Ret::eax(inner ^ s)
    }

    fn halts(e: &mut Exec, _: &Args) -> Ret {
        e.end(Stop::Returned);
        Ret::eax(5)
    }

    fn relay(a: &Args) -> Ret {
        let _d = Deeper::new();
        seen(RELAY, a);
        let r = route::cdecl::<u32>(word(a, 0), a.stack.get(1..).unwrap_or(&[]));
        log(Seen::Hook(RELAY, r));
        Ret::eax(r)
    }

    fn relay_full(a: &Args) -> Ret {
        let _d = Deeper::new();
        seen(RELAY_FULL, a);
        // frames down to the last of the stack's room, which a slots
        // shim's words then do not fit in
        let mut frame = 0;
        for size in [0x1000, 0x10] {
            while let Some(f) = route::with(|r| r.frame_alloc(size)).filter(|&f| f != 0) {
                frame = f;
            }
        }
        let r = route::cdecl::<u32>(word(a, 1), &[1, 2, 3]);
        log(Seen::Hook(RELAY_FULL, r ^ frame));
        Ret::eax(r)
    }

    fn panics(a: &Args) -> Ret {
        let _d = Deeper::new();
        seen(PANICS, a);
        panic!("a port's bug");
    }

    fn trap(e: &mut Exec, tag: u32, a: &Args) -> Ret {
        log(Seen::Hook(TRAP_AT, tag));
        let inner = e.call_cdecl(PLAIN, &[sum(a)]).unwrap_or(0xbad);
        Ret::eax(inner ^ tag)
    }

    /// The wrapper over [`WRAPPED`]: its original is the port under it.
    fn wrapper(e: &mut Exec, a: &Args) -> Ret {
        log(Seen::Hook(WRAPPED, a.slots.min(1)));
        let mut b = a.clone();
        b.stack.push(0x77);
        b.slots = 0;
        e.call_original(WRAPPED, Conv::Cdecl, &b)
            .unwrap_or(Ret::eax(0xbad))
    }

    fn wrapped(a: &Args) -> Ret {
        let _d = Deeper::new();
        Ret::eax(seen(WRAPPED, a))
    }

    /// A hook on [`CHAINED`].
    fn link(e: &mut Exec, a: &Args, next: Next) -> Ret {
        log(Seen::Hook(CHAINED, a.slots.min(1)));
        let mut b = a.clone();
        if let Some(w) = b.stack.first_mut() {
            *w ^= 0x5555;
        }
        let r = next.call(e, &b);
        Ret::eax(r.eax.wrapping_add(1))
    }

    fn chained(a: &Args) -> Ret {
        takes_slots(CHAINED, a, chained)
    }

    /// Frames on the game stack around calls: `frames(seed, leak)`.
    fn frames(a: &Args) -> Ret {
        let _d = Deeper::new();
        let s = seen(FRAMES, a);
        let mut m = mem();
        let f1 = route::with(|r| r.frame_alloc(0x30)).unwrap_or(0);
        let zero1 = (0..0x30 / 4).all(|i| m.read::<u32>(f1 + 4 * i) == 0);
        m.write(f1, s);
        m.write(f1 + 0x2c, !s);
        let r1 = route::cdecl::<u32>(SLOTS, &[f1 & 0xf, s, 3]);
        let f2 = route::with(|r| r.frame_alloc(0x44)).unwrap_or(0);
        let zero2 = (0..0x44 / 4).all(|i| m.read::<u32>(f2 + 4 * i) == 0);
        m.write(f2, r1);
        let r2 = route::cdecl::<u32>(PLAIN, &[1, 2, 3, r1]);
        route::stdcall::<()>(STUBS.get()[0], &[r2]);
        let scratch = route::scratch(route::Scratch::Shim).unwrap_or(0);
        m.write(scratch + 0x10, r2);
        log(Seen::Frame {
            zeroed: zero1 && zero2,
            aligned: f1 != 0 && f2 != 0 && f1 % 16 == 0 && f2 % 16 == 0,
            apart: f2 + 0x44 <= f1,
            kept: m.read::<u32>(f1) == s
                && m.read::<u32>(f1 + 0x2c) == !s
                && m.read::<u32>(f2) == r1,
            scratch: scratch != 0 && m.read::<u32>(scratch + 0x10) == r2,
        });
        if a.stack.get(1) != Some(&1) {
            route::with(|r| r.frame_free(f2));
            route::with(|r| r.frame_free(f1));
        }
        Ret::eax(r1 ^ r2)
    }

    /// The word counts a call is tried with.
    const COUNTS: [u32; 18] = [
        0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 16, 40, 100,
    ];

    fn words(n: u32, seed: u32) -> Vec<u32> {
        (0..n)
            .map(|i| seed.wrapping_mul(0x9e37_79b9).wrapping_add(i * 0x0101_0101))
            .collect()
    }

    /// `nest(depth, seed)`: every kind of callee, by every convention,
    /// with every count; then itself one level down.
    fn nest(a: &Args) -> Ret {
        let _d = Deeper::new();
        seen(NEST, a);
        let (depth, seed) = (word(a, 0), word(a, 1));
        let [set, get, wsprintf] = STUBS.get();
        let mut m = mem();
        let mut s = seed;
        for n in COUNTS {
            let w = words(n, seed ^ n);
            s ^= route::cdecl::<u32>(PLAIN, &w);
            let q = route::stdcall::<u64>(STD, &w);
            #[allow(clippy::cast_possible_truncation)] // both halves
            {
                s ^= (q as u32) ^ ((q >> 32) as u32).rotate_left(3);
            }
            s ^= route::thiscall::<f64>(THIS, seed, &w)
                .to_bits()
                .count_ones();
            s ^= route::thiscall::<f32>(THIS, seed, &w).to_bits();
            route::fastcall::<()>(FAST, &w);
            s ^= m.read::<u32>(OUT + 0x40);
            s ^= route::caller_pops::<u32>(FCP, &w);
            s ^= route::cdecl::<u32>(SLOTS, &w);
            s ^= route::thiscall::<u32>(SLOTS_THIS, n, &w);
        }
        s ^= route::cdecl::<u32>(EXEC_PORT, &[seed, depth]);
        s ^= route::cdecl::<u32>(TRAP_AT, &[seed, 2]);
        s ^= route::thiscall::<u32>(LEAF_AT, s, &[]);
        s ^= route::cdecl::<u32>(WRAPPED, &[s, 1]);
        s ^= route::cdecl::<u32>(CHAINED, &[s, 2, 3]);
        route::stdcall::<()>(set, &[s]);
        s ^= route::stdcall::<u32>(get, &[]).rotate_left(9);
        // a varargs import: it reads its words through `slots`
        let at = TEXT_BUF + 0x20 * depth;
        s ^= route::cdecl::<u32>(wsprintf, &[at, FORMAT, s, depth, 0x1234_5678]);
        s ^= route::cdecl::<u32>(FRAMES, &[s, depth & 1]);
        if depth > 0 {
            s ^= route::cdecl::<u32>(NEST, &[depth - 1, s]);
        }
        m.write(OUT + 4 * depth, s);
        Ret::eax(s)
    }

    fn bytes(seed: u32, len: usize) -> Vec<u8> {
        let mut x = seed | 1;
        (0..len)
            .map(|_| {
                x ^= x << 13;
                x ^= x >> 17;
                x ^= x << 5;
                x.to_le_bytes()[1]
            })
            .collect()
    }

    /// One memory access inside a routed port: `(op, addr, len, seed)`.
    /// 0 and 1 read `len` bytes in place and through the router; 2 and 3
    /// write them; 4 and 5 read and write the typed values at `addr`.
    fn mem_case(a: &Args) -> Ret {
        let (op, addr, len, seed) = (word(a, 0), word(a, 1), word(a, 2) as usize, word(a, 3));
        let mut m = mem();
        let mut out = vec![0xaau8; len];
        match op {
            0 => m.read_bytes(addr, &mut out),
            1 => RawMem::read_routed(addr, &mut out),
            2 => m.write_bytes(addr, &bytes(seed, len)),
            3 => RawMem::write_routed(addr, &bytes(seed, len)),
            4 => {
                out.clear();
                out.push(m.read::<u8>(addr));
                out.push(m.read::<i8>(addr).cast_unsigned());
                out.extend(m.read::<u16>(addr).to_le_bytes());
                out.extend(m.read::<i16>(addr).to_le_bytes());
                out.extend(m.read::<u32>(addr).to_le_bytes());
                out.extend(m.read::<i32>(addr).to_le_bytes());
                out.extend(m.read::<u64>(addr).to_le_bytes());
                out.extend(m.read::<i64>(addr).to_le_bytes());
                out.extend(m.read::<f32>(addr).to_bits().to_le_bytes());
                out.extend(m.read::<f64>(addr).to_bits().to_le_bytes());
                for v in m.read::<[f32; 4]>(addr) {
                    out.extend(v.to_bits().to_le_bytes());
                }
                for v in m.read::<[u32; 16]>(addr) {
                    out.extend(v.to_le_bytes());
                }
                out.extend(m.read::<[u8; 3]>(addr));
            }
            5 => {
                let b = bytes(seed, 64);
                let w = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
                match len {
                    1 => m.write::<u8>(addr, b[0]),
                    2 => m.write::<u16>(addr, u16::from_le_bytes([b[0], b[1]])),
                    3 => m.write::<[u8; 3]>(addr, [b[0], b[1], b[2]]),
                    4 => m.write::<f32>(addr, f32::from_bits(w(0))),
                    8 => m.write::<f64>(
                        addr,
                        f64::from_bits(u64::from(w(4)) << 32 | u64::from(w(0))),
                    ),
                    16 => {
                        m.write::<[f32; 4]>(addr, std::array::from_fn(|i| f32::from_bits(w(4 * i))))
                    }
                    _ => m.write::<[u32; 16]>(addr, std::array::from_fn(|i| w(4 * i))),
                }
            }
            _ => {}
        }
        BYTES.with(|b| *b.borrow_mut() = out);
        Ret::VOID
    }

    fn table() -> Table {
        let mut t = Table::new();
        t.register(PLAIN, routed("plain", Conv::Cdecl, 2, plain));
        t.register(STD, routed("std", Conv::Stdcall, 3, stdcall_port));
        t.register(THIS, routed("this", Conv::Thiscall, 1, this));
        t.register(FAST, routed("fast", Conv::Fastcall, 2, fast));
        t.register(FCP, routed("fcp", Conv::FastcallCallerPops, 1, fcp));
        t.register(SLOTS, routed("slots", Conv::Cdecl, 3, slots));
        t.register(
            SLOTS_THIS,
            routed("slots_this", Conv::Thiscall, 2, slots_this),
        );
        t.register(SLOTS_HALT, routed("slots_halt", Conv::Cdecl, 2, slots_halt));
        t.register(NEST, routed("nest", Conv::Cdecl, 2, nest));
        t.register(SLOTS_NEST, routed("slots_nest", Conv::Cdecl, 4, slots_nest));
        t.register(FRAMES, routed("frames", Conv::Cdecl, 2, frames));
        t.register(PANICS, routed("panics", Conv::Cdecl, 0, panics));
        t.register(RELAY, routed("relay", Conv::Cdecl, 4, relay));
        t.register(RELAY_FULL, routed("relay_full", Conv::Cdecl, 2, relay_full));
        t.register(MEM_CASE, routed("mem_case", Conv::Cdecl, 4, mem_case));
        let exec = |name, f| Entry {
            name,
            conv: Conv::Cdecl,
            words: 2,
            port: Port::Exec(f),
        };
        t.register(EXEC_PORT, exec("exec_port", exec_port));
        t.register(HALTS, exec("halts", halts));
        t.register(WRAPPED, routed("wrapped", Conv::Cdecl, 3, wrapped));
        t.wrap(WRAPPED, exec("wrapper", wrapper), &[]);
        t.register(CHAINED, routed("chained", Conv::Cdecl, 3, chained));
        assert!(t.chain(CHAINED, Link::Rust(link)));
        t
    }

    /// A pair of executors over identical images: the fast paths and the
    /// reference.
    fn pair() -> [Exec; 2] {
        let make = |reference: bool| {
            let mut e = boot(
                table(),
                &[
                    ("KERNEL32.dll", "SetLastError"),
                    ("KERNEL32.dll", "GetLastError"),
                    ("USER32.dll", "wsprintfA"),
                    // (the name again, as a DLL's import of it is)
                    ("KERNEL32.dll", "GetLastError"),
                ],
            );
            e.reference = reference;
            e.shared().set_direct_calls(!reference && DIRECT_PAIR.get());
            e.shared().add_trap(
                TRAP_AT,
                Trap {
                    run: trap,
                    tag: 0x31,
                    conv: Conv::Cdecl,
                    words: 2,
                },
            );
            // `mov eax, ecx; ret`: a one-instruction leaf
            e.arena().fill(LEAF_AT, &[0x8b, 0xc1, 0xc3]);
            e.arena().fill(FORMAT, b"%d %x %08X.\0");
            let mut thunk = vec![0xff, 0x25];
            thunk.extend_from_slice(&IAT.to_le_bytes());
            e.arena().fill(THUNK_IMP, &thunk);
            let mut jmp = vec![0xe9];
            jmp.extend_from_slice(&PLAIN.wrapping_sub(THUNK_JMP + 5).to_le_bytes());
            e.arena().fill(THUNK_JMP, &jmp);
            e
        };
        [make(false), make(true)]
    }

    /// Everything of an executor a call can change, but the game stack
    /// under `esp`.
    #[derive(Debug, PartialEq)]
    struct State {
        esp: u32,
        frames: usize,
        entries: usize,
        stopped: Option<String>,
        ports: Vec<(u32, u64)>,
        imports: Vec<(String, u64)>,
        /// The spot's counters but the stack words: the same calls, reads
        /// and writes
        counts: [u64; spot::Count::ALL.len()],
        leaf_calls: u64,
        last_error: u32,
        image: Vec<u8>,
        stack_above: Vec<u8>,
        scratch: [u32; 4],
    }

    fn state(e: &Exec) -> State {
        let esp = e.esp().unwrap();
        let mut ports: Vec<(u32, u64)> = e.stats.ports.iter().map(|(&a, &n)| (a, n)).collect();
        ports.sort_unstable();
        State {
            esp,
            frames: e.frames.len(),
            entries: e.spot.frames().0.len(),
            stopped: e.stopped().map(ToString::to_string),
            ports,
            imports: e
                .stats
                .imports
                .iter()
                .map(|(k, &n)| (k.clone(), n))
                .collect(),
            counts: {
                // (but the words the reference writes to the game stack
                // for every port, which the fast path does for the slots
                // shims alone; the frames a test then carves until the
                // stack is out, which depend on where `esp` stands)
                let mut c = e.spot.counts();
                c[spot::Count::OnStack as usize] = 0;
                c[spot::Count::StackWords as usize] = 0;
                c[spot::Count::Frame as usize] = 0;
                // (and the calls the direct path served, which only it counts)
                c[spot::Count::Direct as usize] = 0;
                c
            },
            leaf_calls: e.stats.leaf_calls,
            last_error: e.crt.last_error,
            image: e.arena().slice(IMAGE, IMAGE_SIZE).unwrap().to_vec(),
            stack_above: e
                .arena()
                .slice(esp, e.stack.1 - esp)
                .map(<[u8]>::to_vec)
                .unwrap_or_default(),
            scratch: e.scratch,
        }
    }

    type Outcome = (std::result::Result<Ret, String>, Vec<Seen>, State);

    /// Runs `f` on both executors; what each returned, what its ports
    /// saw and what it left.
    fn both(pair: &mut [Exec; 2], f: impl Fn(&mut Exec) -> Result<Ret>) -> [Outcome; 2] {
        let run = |e: &mut Exec| {
            STUBS.set([import_stub(e, 0), import_stub(e, 1), import_stub(e, 2)]);
            LOG.with(|l| l.borrow_mut().clear());
            DEPTH.set(0);
            let r = f(e).map_err(|e: Error| e.to_string());
            (r, LOG.with(|l| l.take()), state(e))
        };
        let [new, old] = pair;
        [run(new), run(old)]
    }

    fn same(pair: &mut [Exec; 2], what: &str, f: impl Fn(&mut Exec) -> Result<Ret>) -> Outcome {
        let [new, old] = both(pair, f);
        assert_eq!(new.0, old.0, "{what}: the result");
        assert_eq!(new.1, old.1, "{what}: what the ports saw");
        assert_eq!(new.2, old.2, "{what}: the state after");
        new
    }

    fn args(ecx: u32, edx: u32, stack: Vec<u32>) -> Args {
        Args {
            ecx,
            edx,
            stack,
            slots: 0,
        }
    }

    #[test]
    fn every_convention_and_count_matches_the_reference() {
        let mut pair = pair();
        let callees = [
            (PLAIN, Conv::Cdecl),
            (STD, Conv::Stdcall),
            (THIS, Conv::Thiscall),
            (FAST, Conv::Fastcall),
            (FCP, Conv::FastcallCallerPops),
            (SLOTS, Conv::Cdecl),
            (SLOTS_THIS, Conv::Thiscall),
            (EXEC_PORT, Conv::Cdecl),
            (TRAP_AT, Conv::Cdecl),
            (LEAF_AT, Conv::Thiscall),
            (WRAPPED, Conv::Cdecl),
            (CHAINED, Conv::Cdecl),
        ];
        let mut ports = 0;
        for (addr, conv) in callees {
            for n in COUNTS {
                let a = args(0x1111 * n, !n, words(n, addr ^ n));
                let (r, seen, _) = same(&mut pair, &format!("{addr:#x} with {n} words"), |e| {
                    e.call(addr, conv, &a)
                });
                assert!(r.is_ok(), "{addr:#x} with {n} words: {r:?}");
                ports += seen.len();
            }
        }
        assert!(ports >= 11 * COUNTS.len(), "the ports ran ({ports})");
        // a slots shim called by the test itself got the same address, and
        // its words were there
        let a = args(0, 0, vec![5, 6, 7]);
        let (_, seen, _) = same(&mut pair, "slots", |e| e.call(SLOTS, Conv::Cdecl, &a));
        let Seen::Slots {
            at: Some(at),
            words,
            under,
            aligned: true,
            stored: true,
            ..
        } = &seen[0]
        else {
            panic!("{seen:?}");
        };
        assert_eq!(words, &[5, 6, 7]);
        assert_eq!(*under, pair[0].sentinel);
        assert!(*at > pair[0].stack.0 && *at < pair[0].stack.1);
        assert!(pair.iter().all(|e| e.stopped().is_none()));
    }

    #[test]
    fn imports_match_the_reference() {
        let mut pair = pair();
        for n in [1u32, 5, 0xffff_ffff] {
            let _ = same(&mut pair, "SetLastError", |e| {
                let set = import_stub(e, 0);
                e.call(set, Conv::Stdcall, &args(0, 0, vec![n]))
            });
            let (r, ..) = same(&mut pair, "GetLastError", |e| {
                let get = import_stub(e, 1);
                e.call(get, Conv::Stdcall, &args(0, 0, Vec::new()))
            });
            assert_eq!(r.unwrap().eax, n);
        }
        // the varargs import reads its words through `slots`
        let (r, _, s) = same(&mut pair, "wsprintfA", |e| {
            let f = import_stub(e, 2);
            e.call(
                f,
                Conv::Cdecl,
                &args(0, 0, vec![TEXT_BUF, FORMAT, 42, 0xbeef, 0x1234]),
            )
        });
        let text = &s.image[(TEXT_BUF - IMAGE) as usize..][..17];
        assert_eq!(text, b"42 beef 00001234.");
        assert_eq!(r.unwrap().eax, 17);
    }

    /// Calls through an import thunk and through a jump thunk, the first
    /// time (resolved) and the later ones (read back from the executor's
    /// cache), against the reference, which resolves every time.
    #[test]
    fn thunked_calls_match_the_reference() {
        let mut pair = pair();
        for round in 0..4u32 {
            for n in [3u32, 0x8000_0001] {
                let _ = same(&mut pair, "thunk to SetLastError", |e| {
                    e.call(THUNK_IMP, Conv::Stdcall, &args(0, 0, vec![n ^ round]))
                });
                let (r, ..) = same(&mut pair, "GetLastError", |e| {
                    let get = import_stub(e, 1);
                    e.call(get, Conv::Stdcall, &args(0, 0, Vec::new()))
                });
                assert_eq!(r.unwrap().eax, n ^ round);
                let (r, seen, _) = same(&mut pair, "thunk to plain", |e| {
                    e.call(THUNK_JMP, Conv::Cdecl, &args(0, 0, vec![n, round]))
                });
                assert!(r.is_ok());
                assert_ne!(seen.len(), 0);
            }
        }
        // the stub itself and the thunk's target, called directly
        let _ = same(&mut pair, "plain", |e| {
            e.call(PLAIN, Conv::Cdecl, &args(0, 0, vec![1, 2]))
        });
        // the fast pair cached the thunked ones
        assert!(pair[0].resolved.contains_key(&THUNK_IMP));
        assert!(pair[0].resolved.contains_key(&THUNK_JMP));
        assert!(pair[1].resolved.is_empty());
    }

    #[test]
    fn nested_calls_match_the_reference() {
        let mut pair = pair();
        for (depth, seed) in [(0, 1), (1, 0xdead_beef), (4, 7)] {
            let (r, seen, _) = same(&mut pair, &format!("nest {depth}"), |e| {
                e.call(NEST, Conv::Cdecl, &args(0, 0, vec![depth, seed]))
            });
            assert!(r.is_ok());
            assert!(seen.len() > 100 * (depth as usize + 1));
            // every slots shim found its words on the stack
            for s in &seen {
                if let Seen::Slots {
                    aligned, stored, ..
                } = s
                {
                    assert!(aligned & stored, "{s:?}");
                }
                if let Seen::Frame {
                    zeroed,
                    aligned,
                    apart,
                    kept,
                    scratch,
                } = s
                {
                    assert!(zeroed & aligned & apart & kept & scratch, "{s:?}");
                }
            }
        }
        // the frames one port leaked were released
        assert_eq!(pair[0].frames.len(), 0);
        assert!(pair.iter().all(|e| e.stopped().is_none()));
    }

    #[test]
    fn a_slots_shim_that_calls_on_keeps_its_words() {
        let mut pair = pair();
        // (deeper than the buffers the executor keeps, too)
        for depth in [0u32, 1, 5, 40] {
            let esp = pair[0].esp().unwrap();
            let (r, seen, state) = same(&mut pair, &format!("slots nest {depth}"), |e| {
                e.call(
                    SLOTS_NEST,
                    Conv::Cdecl,
                    &args(0, 0, vec![depth, 0x1357_9bdf, 5, 6]),
                )
            });
            assert!(r.is_ok());
            let kept: Vec<u32> = seen
                .iter()
                .filter_map(|s| match s {
                    Seen::Hook(SLOTS_NEST, kept) => Some(*kept),
                    _ => None,
                })
                .collect();
            assert_eq!(kept, vec![1; depth as usize + 1], "depth {depth}");
            assert_eq!(state.esp, esp, "depth {depth}");
            assert_eq!(pair[0].esp().unwrap(), esp);
            // the kept buffers: no more than the limit, and each its own
            let spare = &pair[0].spare_words;
            assert!(spare.len() <= super::super::SPARE_WORDS);
            let mut at: Vec<*const u32> = spare
                .iter()
                .filter(|v| v.capacity() > 0)
                .map(|v| v.as_ptr())
                .collect();
            let n = at.len();
            at.sort_unstable();
            at.dedup();
            assert_eq!(at.len(), n, "depth {depth}: a buffer kept twice");
            assert!(n > 0);
        }
        assert!(pair.iter().all(|e| e.stopped().is_none()));
    }

    #[test]
    #[allow(clippy::cast_possible_truncation)] // small test values
    fn frames_are_cleared_in_place_as_before() {
        use ffx_bridge::route::Router;
        let mut pair = pair();
        // (over the static block of zeros, too)
        for len in [1u32, 0x10, 0x30, 0x44, 0xff0, 0x1000, 0x1001, 0x2400] {
            let mut got = Vec::new();
            for e in &mut pair {
                let esp = e.esp().unwrap();
                let dirt: Vec<u8> = (0..0x3000u32).map(|i| (i as u8) | 1).collect();
                e.arena().write_bytes(esp - 0x3000, &dirt);
                let at = e.frame_alloc(len);
                assert_ne!(at, 0, "len {len}");
                let bytes = e.arena().slice(at, esp - at).unwrap().to_vec();
                assert!(bytes.iter().all(|&b| b == 0), "len {len}: cleared");
                let below = e.arena().slice(at - 0x10, 0x10).unwrap().to_vec();
                got.push((
                    esp - at,
                    esp - e.esp().unwrap(),
                    e.frames.len(),
                    bytes.len(),
                    below,
                ));
                e.frame_free(at);
                assert_eq!(e.esp().unwrap(), esp, "len {len}: released");
                assert_eq!(e.frames.len(), 0);
            }
            assert_eq!(got[0], got[1], "len {len}");
        }
    }

    #[test]
    fn word_calls_match_the_reference() {
        let mut pair = pair();
        for n in COUNTS {
            for std in [false, true] {
                let _ = same(&mut pair, &format!("{n} words, stdcall {std}"), |e| {
                    let w = words(n, 0x51ed);
                    let r = if std {
                        e.call_stdcall(STD, &w)
                    } else {
                        e.call_cdecl(PLAIN, &w)
                    };
                    r.map(Ret::eax)
                });
            }
        }
        // a port that makes word calls of its own, under one
        let _ = same(&mut pair, "nested", |e| {
            e.call_cdecl(EXEC_PORT, &[3, 4]).map(Ret::eax)
        });
        assert!(pair[0].spare_words.len() <= super::super::SPARE_WORDS);
        assert!(pair.iter().all(|e| e.stopped().is_none()));
    }

    #[test]
    #[allow(clippy::cast_possible_truncation)] // small test values
    fn the_resumable_thread_is_found_as_before() {
        use super::super::{ThreadInfo, waits_for_resume};
        let info = |handle: u32, started: bool, done: bool| ThreadInfo {
            id: handle,
            handle,
            entry: 0,
            param: 0,
            via: "test",
            started,
            outcome: done.then(|| "ended".to_string()),
            at: std::time::Duration::ZERO,
            stats: None,
            trace: Vec::new(),
        };
        let mut x = 0x1234_5678_u32;
        let mut next = move || {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            x
        };
        for round in 0..200 {
            let n = (next() % 40) as usize;
            let list: Vec<ThreadInfo> = (0..n as u32)
                .map(|i| {
                    let r = next();
                    info(4 * (i + 1), r & 1 != 0, r & 2 != 0)
                })
                .collect();
            for handle in (0..=4 * n as u32 + 8).step_by(4) {
                let old = list
                    .iter()
                    .any(|i| i.handle == handle && !i.started && i.outcome.is_none());
                assert_eq!(
                    waits_for_resume(&list, handle),
                    old,
                    "round {round}, {handle}"
                );
            }
        }
    }

    #[test]
    fn a_call_from_the_game_matches_the_reference() {
        // `slots` given (the words where a caller in the game pushed
        // them): neither path writes them again
        let mut pair = pair();
        for addr in [PLAIN, SLOTS, WRAPPED, CHAINED] {
            let _ = same(&mut pair, "from the game", |e| {
                let at = e.esp().unwrap() - 0x200;
                let w = [3u32, 4, 5];
                assert!(e.arena().write_words(at, &w));
                let a = Args {
                    ecx: 1,
                    edx: 2,
                    stack: w.to_vec(),
                    slots: at,
                };
                e.call(addr, Conv::Cdecl, &a)
            });
        }
    }

    #[test]
    fn a_stop_under_a_port_matches_the_reference() {
        let mut pair = pair();
        // the callee of a slots shim ends the thread: the shim is unwound
        // with its words on the stack, and `esp` comes back
        let before = pair[0].esp().unwrap();
        let (r, seen, s) = same(&mut pair, "halt", |e| {
            e.call(SLOTS_HALT, Conv::Cdecl, &args(0, 0, vec![1, 2]))
        });
        assert_eq!(r, Err(Error::Stopped.to_string()));
        assert_eq!(seen.len(), 1);
        assert_eq!((s.esp, s.frames, s.entries), (before, 0, 0));
        assert_eq!(s.stopped.as_deref(), Some("returned"));
        // and every call after it is refused alike
        let (r, ..) = same(&mut pair, "after", |e| {
            e.call(PLAIN, Conv::Cdecl, &args(0, 0, vec![1]))
        });
        assert_eq!(r, Err(Error::Stopped.to_string()));
    }

    #[test]
    fn a_panic_in_a_port_matches_the_reference() {
        let mut pair = pair();
        let (r, _, s) = same(&mut pair, "panic", |e| {
            e.call(PANICS, Conv::Cdecl, &args(0, 0, vec![1, 2, 3]))
        });
        assert_eq!(r, Err(Error::Stopped.to_string()));
        assert!(
            s.stopped
                .unwrap()
                .contains("port panics panicked: a port's bug")
        );
    }

    /// A port that calls on through the router (the call `Exec::call`'s
    /// quick path takes) finds the callee end the thread, panic, fail for
    /// want of stack, or return, as the reference does.
    #[test]
    fn calls_through_the_router_end_as_the_reference_does() {
        let mut pair = pair();
        // normal, a hooked one, a trap, an import and an Exec port under it
        for target in [PLAIN, SLOTS, CHAINED, EXEC_PORT, TRAP_AT, WRAPPED] {
            let (r, seen, _) = same(&mut pair, "relay", |e| {
                e.call(RELAY, Conv::Cdecl, &args(0, 0, vec![target, 4, 5, 6]))
            });
            assert!(r.is_ok());
            assert!(seen.len() >= 3, "{target:#x}: {seen:?}");
        }
        // a panic under it: the nested port's stop, then the unwinds
        let (r, _, s) = same(&mut pair, "relay panics", |e| {
            e.call(RELAY, Conv::Cdecl, &args(0, 0, vec![PANICS, 1]))
        });
        assert_eq!(r, Err(Error::Stopped.to_string()));
        assert!(
            s.stopped
                .unwrap()
                .contains("port panics panicked: a port's bug")
        );
        let mut pair = self::pair();
        // the callee ends the thread
        let before = pair[0].esp().unwrap();
        let (r, _, s) = same(&mut pair, "relay halts", |e| {
            e.call(RELAY, Conv::Cdecl, &args(0, 0, vec![HALTS, 1, 2]))
        });
        assert_eq!(r, Err(Error::Stopped.to_string()));
        assert_eq!((s.esp, s.frames, s.entries), (before, 0, 0));
        assert_eq!(s.stopped.as_deref(), Some("returned"));
        // and the callee is a slots shim with no room for its words
        let mut pair = self::pair();
        let (r, _, s) = same(&mut pair, "relay full", |e| {
            e.call(RELAY_FULL, Conv::Cdecl, &args(0, 0, vec![0, SLOTS]))
        });
        // (as before: the failure of the shim's slots returns the call
        // with the thread still running; the same on both paths)
        assert_eq!(r, Ok(Ret::VOID));
        assert_eq!(s.stopped, None);
    }

    /// `Router::call` called directly, nothing having entered the
    /// thread's router (as the integration tests do), runs the port with
    /// this executor entered, as the reference does: the port's write
    /// reaches the game's memory.
    #[test]
    fn a_direct_router_call_enters_the_router() {
        use ffx_bridge::route::{Float, Router};
        let mut pair = pair();
        let (r, seen, s) = same(&mut pair, "direct", |e| {
            assert!(!route::active());
            let raw = Router::call(
                e,
                FAST,
                Conv::Fastcall,
                &args(7, 9, vec![1, 2]),
                Float::None,
            );
            Ok(Ret::eax(raw.eax))
        });
        assert!(r.is_ok());
        assert_eq!(seen.len(), 1);
        let out = (OUT + 0x40 - IMAGE) as usize;
        assert_ne!(s.image[out..out + 4], [0; 4]);
        // and a port that calls on through it, as the same
        let (r, seen, _) = same(&mut pair, "direct relay", |e| {
            let raw = Router::call(
                e,
                RELAY,
                Conv::Cdecl,
                &args(0, 0, vec![PLAIN, 4, 5, 6]),
                Float::None,
            );
            Ok(Ret::eax(raw.eax))
        });
        assert!(r.is_ok());
        assert!(seen.len() >= 3, "{seen:?}");
    }

    /// Runs `test` again with the direct port-to-port calls on in the
    /// pair's fast executor (the reference executor never takes them): the
    /// same results, calls seen, counters and state after as the reference.
    fn with_direct(test: fn()) {
        DIRECT_PAIR.set(true);
        test();
        DIRECT_PAIR.set(false);
    }

    #[test]
    fn direct_every_convention_and_count_matches_the_reference() {
        with_direct(every_convention_and_count_matches_the_reference);
    }

    #[test]
    fn direct_imports_match_the_reference() {
        with_direct(imports_match_the_reference);
    }

    #[test]
    fn direct_thunked_calls_match_the_reference() {
        with_direct(thunked_calls_match_the_reference);
    }

    #[test]
    fn direct_nested_calls_match_the_reference() {
        with_direct(nested_calls_match_the_reference);
    }

    #[test]
    fn direct_a_slots_shim_that_calls_on_keeps_its_words() {
        with_direct(a_slots_shim_that_calls_on_keeps_its_words);
    }

    #[test]
    fn direct_frames_are_cleared_in_place_as_before() {
        with_direct(frames_are_cleared_in_place_as_before);
    }

    #[test]
    fn direct_word_calls_match_the_reference() {
        with_direct(word_calls_match_the_reference);
    }

    #[test]
    fn direct_a_call_from_the_game_matches_the_reference() {
        with_direct(a_call_from_the_game_matches_the_reference);
    }

    #[test]
    fn direct_a_stop_under_a_port_matches_the_reference() {
        with_direct(a_stop_under_a_port_matches_the_reference);
    }

    #[test]
    fn direct_a_panic_in_a_port_matches_the_reference() {
        with_direct(a_panic_in_a_port_matches_the_reference);
    }

    #[test]
    fn direct_calls_through_the_router_end_as_the_reference_does() {
        with_direct(calls_through_the_router_end_as_the_reference_does);
    }

    #[test]
    fn direct_a_direct_router_call_enters_the_router() {
        with_direct(a_direct_router_call_enters_the_router);
    }

    #[test]
    fn direct_an_import_of_the_same_name_counts_once() {
        with_direct(an_import_of_the_same_name_counts_once);
    }

    #[test]
    fn direct_a_full_game_stack_fails_the_calls_that_need_it() {
        with_direct(a_full_game_stack_fails_the_calls_that_need_it);
    }

    /// The direct path serves a plain port and leaves a hooked address, a
    /// wrapper, a hand-written port, a trap and an import to the router: a
    /// hook on a target (a mod's, [`Link`]) still sees every call, and so
    /// does the wrapper; the counter of the calls served directly counts
    /// the plain ports alone. Compared with the reference executor, so the
    /// hook's effects (what it saw, the result it changed) are the same.
    #[test]
    fn a_hooked_target_is_still_routed() {
        DIRECT_PAIR.set(true);
        let mut pair = pair();
        let direct = |e: &Exec| e.spot.counts()[spot::Count::Direct as usize];
        let mut served = Vec::new();
        for (target, plain) in [
            (PLAIN, true),
            (SLOTS, true),
            (CHAINED, false),
            (WRAPPED, false),
            (EXEC_PORT, false),
            (TRAP_AT, false),
        ] {
            let before = direct(&pair[0]);
            let (r, seen, _) = same(&mut pair, "relay", |e| {
                e.call(RELAY, Conv::Cdecl, &args(0, 0, vec![target, 4, 5, 6]))
            });
            assert!(r.is_ok());
            // (RELAY is called by the test itself, the router has no
            // direct call for it; the call it makes is the one counted)
            let n = direct(&pair[0]) - before;
            served.push((target, n));
            if plain {
                assert!(n >= 1, "{target:#x} was not served directly");
            } else {
                assert_eq!(n, 0, "{target:#x} must stay on the router");
            }
            if target == CHAINED {
                assert!(
                    seen.iter()
                        .any(|s| matches!(s, Seen::Hook(a, _) if *a == CHAINED)),
                    "the hook on {target:#x} saw the call: {seen:?}"
                );
            }
            if target == WRAPPED {
                assert!(
                    seen.iter()
                        .any(|s| matches!(s, Seen::Hook(a, _) if *a == WRAPPED)),
                    "the wrapper at {target:#x} saw the call: {seen:?}"
                );
            }
        }
        // the direct path is off for the reference executor and for a
        // fast one with the switch off
        assert_eq!(direct(&pair[1]), 0);
        let mut off = self::pair();
        pair_off(&mut off);
        let before = direct(&off[0]);
        let _ = same(&mut off, "relay off", |e| {
            e.call(RELAY, Conv::Cdecl, &args(0, 0, vec![PLAIN, 4, 5, 6]))
        });
        assert_eq!(direct(&off[0]), before);
        DIRECT_PAIR.set(false);
        assert_eq!(served.len(), 6);
    }

    /// Turns the fast executor's direct calls off (a pair made with them on).
    fn pair_off(p: &mut [Exec; 2]) {
        p[0].shared().set_direct_calls(false);
    }

    /// An import of one name at two indexes (`FFX.exe`'s and a DLL's)
    /// is one count, as the map by name had it.
    #[test]
    fn an_import_of_the_same_name_counts_once() {
        let mut pair = pair();
        for _ in 0..3 {
            for i in [1u32, 3] {
                let _ = same(&mut pair, "GetLastError", |e| {
                    let get = import_stub(e, i);
                    e.call(get, Conv::Stdcall, &args(0, 0, Vec::new()))
                });
            }
        }
        for e in &pair {
            assert_eq!(e.stats.imports["KERNEL32.dll!GetLastError"], 6);
            assert_eq!(e.stats.imports.len(), 1);
        }
    }

    #[test]
    fn a_full_game_stack_fails_the_calls_that_need_it() {
        let mut pair = pair();
        // (the lowest `esp` a call from Rust may leave: a page above the
        // stack's start)
        for e in &mut pair {
            let low = e.stack.0 + 0x1040;
            e.set_esp(low).unwrap();
        }
        // a slots shim and an import with words need the stack: both
        // paths fail alike, and nothing runs
        let (r, seen, _) = same(&mut pair, "slots", |e| {
            e.call(SLOTS, Conv::Cdecl, &args(0, 0, vec![1, 2, 3]))
        });
        assert!(r.unwrap_err().contains("stack"), "a stack overflow");
        assert!(seen.is_empty());
        // (a hooked one: the hook runs, its end does not)
        let (r, seen, _) = same(&mut pair, "chained", |e| {
            e.call(CHAINED, Conv::Cdecl, &args(0, 0, vec![1, 2, 3]))
        });
        assert_eq!((r.unwrap().eax, seen.len()), (1, 1));
        // The one difference, by design: a port that takes no slots no
        // longer needs room for its words, so it runs where the reference
        // refused the call.
        let [new, old] = both(&mut pair, |e| {
            e.call(PLAIN, Conv::Cdecl, &args(0, 0, vec![1, 2]))
        });
        assert!(old.0.is_err() && old.1.is_empty());
        assert_eq!(new.0.unwrap().eax, sum(&args(0, 0, vec![1, 2])) ^ PLAIN);
        assert_eq!(new.1.len(), 1);
        assert!(pair.iter().all(|e| e.stopped().is_none()));
        // an import's failure ends the thread, in both
        let (r, _, s) = same(&mut pair, "import", |e| {
            let set = import_stub(e, 0);
            e.call(set, Conv::Stdcall, &args(0, 0, vec![9]))
        });
        assert_eq!(r, Err(Error::Stopped.to_string()));
        assert!(s.stopped.unwrap().contains("stack overflow"));
    }

    /// One [`mem_case`]: the bytes it left in [`BYTES`], how many accesses
    /// the router served, and whether a bad access was counted.
    fn case(e: &mut Exec, op: u32, addr: u32, len: usize, seed: u32) -> (Vec<u8>, u64, bool) {
        use super::super::spot::Count;
        let served = |e: &Exec| {
            let c = e.spot.counts();
            c[Count::Read as usize] + c[Count::Write as usize]
        };
        let (before, bad) = (served(e), crate::log::bad_accesses().0);
        let len = u32::try_from(len).unwrap();
        e.call_cdecl(MEM_CASE, &[op, addr, len, seed]).unwrap();
        (
            BYTES.with(|b| b.take()),
            served(e) - before,
            crate::log::bad_accesses().0 > bad,
        )
    }

    /// The mapped test memory: three pages, then the address space's last
    /// page.
    const LOW: u32 = 0x5000_0000;
    const LOW_SIZE: u32 = 0x3000;
    const LAST: u32 = 0xffff_f000;

    fn snapshot(e: &Exec) -> Vec<u8> {
        let mut v = e.arena().slice(LOW, LOW_SIZE).unwrap().to_vec();
        v.extend_from_slice(e.arena().slice(LAST, 0x1000).unwrap());
        v
    }

    fn restore(e: &Exec, v: &[u8]) {
        e.arena().fill(LOW, &v[..LOW_SIZE as usize]);
        e.arena().fill(LAST, &v[LOW_SIZE as usize..]);
    }

    #[test]
    fn memory_in_place_matches_the_router() {
        let mut e = boot(table(), &[]);
        e.arena().map(LOW, LOW_SIZE, "test low").unwrap();
        e.arena().map(LAST, 0x1000, "test last").unwrap();
        let start = bytes(0x1234_5678, (LOW_SIZE + 0x1000) as usize);
        restore(&e, &start);
        let addrs = [
            LOW,
            LOW + 1,
            LOW + 3,
            LOW + 0xff0,
            LOW + 0xff8,
            LOW + 0xffc,
            LOW + 0xffd,
            LOW + 0xfff,
            LOW + 0x1000,
            LOW + 0x1ffe,
            LOW + 0x2f00,
            LOW + 0x2fc0,
            LOW + 0x2ff8,
            LOW + 0x2ffc,
            LOW + 0x2ffd,
            LOW + 0x2fff,
            // unmapped: after the region, before it, the null page
            LOW + 0x3000,
            LOW - 1,
            LOW - 4,
            LOW - 0x40,
            0,
            0x10,
            0x7fff_fffe,
            // the last page and the end of the address space
            LAST - 2,
            LAST,
            LAST + 0xfc0,
            LAST + 0xff8,
            LAST + 0xffc,
            LAST + 0xffd,
            LAST + 0xfff,
        ];
        let lens = [
            0usize, 1, 2, 3, 4, 5, 7, 8, 9, 16, 63, 64, 65, 100, 0x1000, 0x1001, 0x2000,
        ];
        let mapped = |e: &Exec, addr: u32, len: usize| e.arena().is_mapped(addr, len);
        let one_page = |addr: u32, len: usize| len > 0 && (addr as usize & 0xfff) + len <= 0x1000;
        let mut fast = 0;
        for (i, &addr) in addrs.iter().enumerate() {
            for &len in &lens {
                let what = format!("{len} bytes at {addr:#010x}");
                let ok = mapped(&e, addr, len);
                // reads
                let (new, served, bad) = case(&mut e, 0, addr, len, 0);
                let (old, old_served, old_bad) = case(&mut e, 1, addr, len, 0);
                assert_eq!(new, old, "read {what}");
                assert_eq!(old_served, 1, "read {what}: the router's");
                assert_eq!(
                    served,
                    u64::from(!(ok && one_page(addr, len))),
                    "read {what}"
                );
                // (the count is the process's: other tests may add to it)
                assert!(ok || (bad && old_bad), "read {what}: a bad access each");
                if ok && len > 0 {
                    let at = (addr - if addr >= LAST { LAST - LOW_SIZE } else { LOW }) as usize;
                    assert_eq!(new, start[at..at + len], "read {what}: the bytes");
                } else {
                    assert!(new.iter().all(|&b| b == 0), "read {what}: zeros");
                }
                fast += u64::from(served == 0);
                // writes: the same bytes land, or none
                let seed = u32::try_from(i * 131 + len).unwrap();
                let (_, served, bad) = case(&mut e, 2, addr, len, seed);
                let after_new = snapshot(&e);
                restore(&e, &start);
                let (_, old_served, old_bad) = case(&mut e, 3, addr, len, seed);
                let after_old = snapshot(&e);
                restore(&e, &start);
                assert!(after_new == after_old, "write {what}");
                assert_eq!(old_served, 1, "write {what}: the router's");
                assert_eq!(
                    served,
                    u64::from(!(ok && one_page(addr, len))),
                    "write {what}"
                );
                assert!(ok || (bad && old_bad), "write {what}: a bad access each");
                let mut want = start.clone();
                if ok && len > 0 {
                    let at = (addr - if addr >= LAST { LAST - LOW_SIZE } else { LOW }) as usize;
                    want[at..at + len].copy_from_slice(&bytes(seed, len));
                }
                assert!(after_new == want, "write {what}: the bytes");
            }
        }
        assert!(fast > 100, "the in-place path was taken ({fast})");
        // the typed reads and writes: each value's bytes as the router's
        for &addr in &addrs {
            let what = format!("values at {addr:#010x}");
            let (new, ..) = case(&mut e, 4, addr, 0, 0);
            let mut want = Vec::new();
            for n in [1usize, 1, 2, 2, 4, 4, 8, 8, 4, 8, 16, 64, 3] {
                want.extend(case(&mut e, 1, addr, n, 0).0);
            }
            assert_eq!(new, want, "{what}");
            for len in [1usize, 2, 3, 4, 8, 16, 64] {
                let seed = addr ^ u32::try_from(len).unwrap();
                case(&mut e, 5, addr, len, seed);
                let typed = snapshot(&e);
                restore(&e, &start);
                case(&mut e, 3, addr, len, seed);
                assert!(typed == snapshot(&e), "write {len} of {what}");
                restore(&e, &start);
            }
        }
        assert!(e.stopped().is_none());
    }

    #[test]
    fn a_thread_without_a_router_reads_zeros() {
        // no port runs: no router, no view
        let mut m = mem();
        m.write(DATA, 7u32);
        assert_eq!(m.read::<u32>(DATA), 0);
        assert_eq!(m.read::<[u8; 16]>(IMAGE), [0; 16]);
        assert!(!route::active());
    }

    #[test]
    fn the_view_follows_the_entered_router() {
        // two executors in turn on one thread: each port reads its own
        // arena, and nothing is left set after
        let mut a = boot(table(), &[]);
        let mut b = boot(table(), &[]);
        a.arena().fill(DATA + 0x700, &1u32.to_le_bytes());
        b.arena().fill(DATA + 0x700, &2u32.to_le_bytes());
        for _ in 0..3 {
            assert_eq!(case(&mut a, 0, DATA + 0x700, 4, 0).0, [1, 0, 0, 0]);
            assert_eq!(case(&mut b, 0, DATA + 0x700, 4, 0).0, [2, 0, 0, 0]);
        }
        assert_eq!(mem().read::<u32>(DATA + 0x700), 0);
    }
}
