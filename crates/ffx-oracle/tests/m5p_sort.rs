//! The game's `std::sort` instantiations (`ffx_system::sort`, 16- and
//! 28-byte records, 28 addresses) against the original machine code, one
//! test per address. Both oracles start alike; the comparator is a small
//! cdecl function (original code on one side, a closure on the other) that
//! logs every `(a, b)` it is asked and compares the first word unsigned,
//! so the diff checks the comparison order, the moves and the records.
//! Keys repeat (ties), the other words are unique tags. Needs
//! `FFX_GAME_DIR`.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss
)]

use std::path::PathBuf;

use ffx_bridge::Mem;
use ffx_oracle::{Conv, Oracle};
use ffx_system::sort::{Algo, SORT16, SORT28, bridge::Sorter};

struct Rng(u32);
impl Rng {
    fn next(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.0 = x;
        x
    }
    fn below(&mut self, n: u32) -> u32 {
        self.next() % n
    }
}

const LOG_BYTES: usize = 0x4_0000;
const MAX_RECORDS: usize = 260;

fn alloc2(a: &mut Oracle, b: &mut Oracle, bytes: &[u8]) -> u32 {
    let x = a.alloc_bytes(bytes).unwrap();
    assert_eq!(b.alloc_bytes(bytes).unwrap(), x);
    x
}

/// `less(a, b)`: log `(a, b)` at `*ctl`, advance it, `*a < *b` unsigned.
fn comparator(ctl: u32) -> Vec<u8> {
    let l = ctl.to_le_bytes();
    let mut c = vec![0x8B, 0x15];
    c.extend(l); // mov edx,[ctl]
    // log the key and tag words of both operands (their addresses differ:
    // the original compares temporaries on its own stack)
    c.extend([0x8B, 0x44, 0x24, 0x04, 0x8B, 0x08, 0x89, 0x0A, 0x8B, 0x48, 0x04, 0x89, 0x4A, 0x04]);
    c.extend([0x8B, 0x44, 0x24, 0x08, 0x8B, 0x08, 0x89, 0x4A, 0x08, 0x8B, 0x48, 0x04, 0x89, 0x4A, 0x0C]);
    c.extend([0x83, 0xC2, 0x10]); // add edx,16
    c.extend([0x89, 0x15]);
    c.extend(l); // mov [ctl],edx
    c.extend([0x8B, 0x44, 0x24, 0x04, 0x8B, 0x4C, 0x24, 0x08]); // eax = a, ecx = b
    c.extend([0x8B, 0x00]); // mov eax,[eax]
    c.extend([0x3B, 0x01]); // cmp eax,[ecx]
    c.extend([0x0F, 0x92, 0xC0]); // setb al
    c.extend([0x0F, 0xB6, 0xC0]); // movzx eax,al
    c.push(0xC3);
    c
}

fn run(addr: u32, algo: Algo, size: u32, seed: u32) {
    let Some(dir) = std::env::var_os("FFX_GAME_DIR").map(PathBuf::from) else {
        eprintln!("FFX_GAME_DIR is not set; skipping");
        return;
    };
    let exe = dir.join("FFX.exe");
    let (mut a, mut b) = (Oracle::load(&exe).unwrap(), Oracle::load(&exe).unwrap());
    let arr = alloc2(&mut a, &mut b, &vec![0; MAX_RECORDS * size as usize]);
    let valbuf = alloc2(&mut a, &mut b, &[0; 32]);
    let destbuf = alloc2(&mut a, &mut b, &[0; 32]);
    let result = alloc2(&mut a, &mut b, &[0; 16]);
    let logbuf = alloc2(&mut a, &mut b, &vec![0; LOG_BYTES]);
    let ctl = alloc2(&mut a, &mut b, &[0; 16]);
    let code = comparator(ctl);
    let less = a.alloc_code(&code).unwrap();
    b.alloc_code(&code).unwrap();
    let scratch = b.stack_range().start + 0x400;
    let target = a.rebase(addr);
    let mut rng = Rng(seed ^ addr);
    let (mut ca, mut cb) = (0u32, 0u32);
    let _ = (&mut ca, &mut cb);
    for case in 0..70u32 {
        let s = size;
        // records and their count
        let n: u32 = match algo {
            Algo::Sort | Algo::StdSort => match case % 5 {
                0 => rng.below(8),
                1 => 30 + rng.below(6),
                _ => 33 + rng.below(220),
            },
            Algo::Partition => 3 + rng.below(if case % 2 == 0 { 40 } else { 200 }),
            Algo::Median => 3 + rng.below(120),
            Algo::Med3 => 3 + rng.below(6),
            Algo::AdjustHeap | Algo::PushHeap | Algo::PopHeapTo | Algo::PopHeap => 1 + rng.below(60),
            Algo::InsertionSort | Algo::MakeHeap | Algo::SortHeap => rng.below(60),
        };
        let keys = [2, 3, 10, 1000, u32::MAX][(case % 5) as usize];
        let sorted = case % 7 == 0; // ascending or descending runs
        let mut bytes = vec![0u8; (n.max(1) * s) as usize];
        for i in 0..n.max(1) {
            let key = if sorted {
                if case % 2 == 0 { i } else { n - i }
            } else {
                rng.below(keys)
            };
            let rec = &mut bytes[(i * s) as usize..((i + 1) * s) as usize];
            rec[..4].copy_from_slice(&key.to_le_bytes());
            for w in 1..(s / 4) {
                let tag = (case << 16) | (i << 4) | w;
                rec[(w * 4) as usize..(w * 4 + 4) as usize].copy_from_slice(&tag.to_le_bytes());
            }
        }
        let mut val = vec![0u8; 32];
        val[..4].copy_from_slice(&rng.below(keys).to_le_bytes());
        for w in 1..8 {
            val[w * 4..w * 4 + 4].copy_from_slice(&(0xabcd_0000u32 | w as u32).to_le_bytes());
        }
        for o in [&mut a, &mut b] {
            o.write(arr, &bytes).unwrap();
            o.write(valbuf, &val).unwrap();
            o.write(destbuf, &[0x5a; 32]).unwrap();
            o.write(result, &[0xa5; 16]).unwrap();
            o.write(logbuf, &vec![0; LOG_BYTES]).unwrap();
            o.write(ctl, &logbuf.to_le_bytes()).unwrap();
        }
        let first = arr;
        let last = arr + n * s;
        let rec = |i: u32| arr + i * s;
        // the original's words and the port's call
        let (args, port): (Vec<u32>, Box<dyn FnOnce(&mut Oracle) -> u32>);
        let mut sorter = |b: &mut Oracle| {
            let less_fn = move |m: &mut Oracle, x: u32, y: u32| -> bool {
                let p: u32 = Mem::read(&*m, ctl);
                let (kx, tx): (u32, u32) = (Mem::read(&*m, x), Mem::read(&*m, x + 4));
                let (ky, ty): (u32, u32) = (Mem::read(&*m, y), Mem::read(&*m, y + 4));
                Mem::write(m, p, [kx, tx, ky, ty]);
                Mem::write(m, ctl, p + 16);
                kx < ky
            };
            let _ = b;
            Sorter { size: s, tmp: scratch, less: less_fn }
        };
        match algo {
            Algo::AdjustHeap => {
                let hole = rng.below(n);
                args = vec![first, hole, n, valbuf, less];
                port = Box::new(move |m| {
                    sorter(m).adjust_heap(m, first, hole as i32, n as i32, valbuf);
                    0
                });
            }
            Algo::InsertionSort => {
                args = vec![first, last, less];
                port = Box::new(move |m| {
                    sorter(m).insertion_sort(m, first, last);
                    0
                });
            }
            Algo::MakeHeap => {
                args = vec![first, last, less];
                port = Box::new(move |m| {
                    sorter(m).make_heap(m, first, last);
                    0
                });
            }
            Algo::Med3 => {
                let (x, y, z) = (rec(rng.below(n)), rec(rng.below(n)), rec(rng.below(n)));
                args = vec![x, y, z, less];
                port = Box::new(move |m| {
                    sorter(m).med3(m, x, y, z);
                    0
                });
            }
            Algo::Median => {
                let (mid, lastinc) = (rec(n / 2), rec(n - 1));
                args = vec![first, mid, lastinc, less];
                port = Box::new(move |m| {
                    sorter(m).median(m, first, mid, lastinc);
                    0
                });
            }
            Algo::PopHeapTo => {
                args = vec![first, last, destbuf, valbuf, less];
                port = Box::new(move |m| {
                    sorter(m).pop_heap_to(m, first, last, destbuf, valbuf);
                    0
                });
            }
            Algo::PopHeap => {
                args = vec![first, last, less];
                port = Box::new(move |m| {
                    sorter(m).pop_heap(m, first, last);
                    0
                });
            }
            Algo::PushHeap => {
                let hole = rng.below(n);
                args = vec![first, hole, 0, valbuf, less];
                port = Box::new(move |m| {
                    sorter(m).push_heap(m, first, hole as i32, 0, valbuf);
                    0
                });
            }
            Algo::Sort => {
                let ideal = [n, 0, 1, 2 * n, 3 + n / 3][(case % 5) as usize];
                args = vec![first, last, ideal, less];
                port = Box::new(move |m| {
                    sorter(m).sort(m, first, last, ideal as i32);
                    0
                });
            }
            Algo::SortHeap => {
                args = vec![first, last, less];
                port = Box::new(move |m| {
                    sorter(m).sort_heap(m, first, last);
                    0
                });
            }
            Algo::StdSort => {
                args = vec![first, last, less];
                port = Box::new(move |m| {
                    sorter(m).std_sort(m, first, last);
                    0
                });
            }
            Algo::Partition => {
                let mut v = vec![result];
                v.extend([first, last, less]);
                args = v;
                port = Box::new(move |m| {
                    let (lo, hi) = sorter(m).partition(m, first, last);
                    Mem::write(m, result, [lo, hi]);
                    result
                });
            }
        }
        let want = a
            .call(target, Conv::Cdecl, &args)
            .unwrap_or_else(|e| panic!("{addr:#x} case {case}: {e}"))
            .eax;
        let got = port(&mut b);
        if algo == Algo::Partition {
            assert_eq!(want, got, "{addr:#x} case {case} eax");
        }
        let d = a.diff(&mut b).unwrap();
        assert!(
            d.is_empty(),
            "{addr:#x} {algo:?} case {case} n={n}: {} bytes differ, first {:x?}",
            d.len(),
            &d[..d.len().min(4)]
        );
        a.clear_dirty();
        b.clear_dirty();
    }
}

macro_rules! sort_tests {
    ($($name:ident: $tbl:ident[$i:expr], $size:expr;)*) => {$(
        #[test]
        fn $name() {
            let (addr, algo) = $tbl[$i];
            run(addr, algo, $size, 0x9e37_79b9);
        }
    )*};
}

sort_tests! {
    m5p_sort16_00: SORT16[0], 16; m5p_sort16_01: SORT16[1], 16; m5p_sort16_02: SORT16[2], 16;
    m5p_sort16_03: SORT16[3], 16; m5p_sort16_04: SORT16[4], 16; m5p_sort16_05: SORT16[5], 16;
    m5p_sort16_06: SORT16[6], 16; m5p_sort16_07: SORT16[7], 16; m5p_sort16_08: SORT16[8], 16;
    m5p_sort16_09: SORT16[9], 16; m5p_sort16_10: SORT16[10], 16; m5p_sort16_11: SORT16[11], 16;
    m5p_sort16_12: SORT16[12], 16; m5p_sort16_13: SORT16[13], 16;
    m5p_sort28_00: SORT28[0], 28; m5p_sort28_01: SORT28[1], 28; m5p_sort28_02: SORT28[2], 28;
    m5p_sort28_03: SORT28[3], 28; m5p_sort28_04: SORT28[4], 28; m5p_sort28_05: SORT28[5], 28;
    m5p_sort28_06: SORT28[6], 28; m5p_sort28_07: SORT28[7], 28; m5p_sort28_08: SORT28[8], 28;
    m5p_sort28_09: SORT28[9], 28; m5p_sort28_10: SORT28[10], 28; m5p_sort28_11: SORT28[11], 28;
    m5p_sort28_12: SORT28[12], 28; m5p_sort28_13: SORT28[13], 28;
}
