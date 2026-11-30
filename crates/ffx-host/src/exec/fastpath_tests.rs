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
pub(super) const DATA: u32 = IMAGE + 0x9000;
/// The import address table, in the data section.
pub(super) const IAT: u32 = DATA + 0x6000;
const IMAGE_SIZE: u32 = 0x1_0000;

/// An executor over a synthetic image with `table`'s ports and `imports`
/// (DLL, name) bound as the loader binds `FFX.exe`'s.
pub(super) fn boot(table: Table, imports: &[(&str, &str)]) -> Exec {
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
    RawMem { image: IMAGE }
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
    const DRIVER: u32 = TEXT + 0x200;
    const CELLS: u32 = DATA + 0x100;

    fn leaf(a: &Args) -> Ret {
        Ret::eax(word(a, 0).wrapping_add(word(a, 1)))
    }

    fn leaf_this(a: &Args) -> Ret {
        Ret::eax(a.ecx.wrapping_add(word(a, 0)))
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

    #[test]
    #[ignore = "a timing: run it alone, in a release build, with --nocapture"]
    fn bench_call_and_memory_paths() {
        let mut e = boot(
            table(),
            &[("KERNEL32.dll", "SetLastError"), ("KERNEL32.dll", "GetLastError")],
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
        assert_eq!(e.call_cdecl(DRIVER, &[1, 4, LEAF, 0]).unwrap(), 1 + 2 + 3 + 4);
        let base = time(&mut e, 0, 4_000_000, 0);
        println!("bench loop_only {base:.2} ns");
        let calls: [(&str, u32, u32); 10] = [
            ("call_port_12_words", 1, LEAF),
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
        let accesses: [(&str, u32); 7] = [
            ("read_u32", 10),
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
