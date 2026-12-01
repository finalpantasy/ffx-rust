//! `RawMem`'s typed loads and stores against the byte path they replaced
//! ([`crate::read_via_bytes`], [`crate::write_via_bytes`]: what
//! `Mem::read` and `Mem::write` did, through `read_bytes` and
//! `write_bytes`): random and edge accesses on two identical arenas must
//! leave the same memory, return the same bits and make the same calls on
//! the router (the reads and writes it is asked to serve, in order).

#![allow(clippy::cast_possible_truncation, clippy::cast_ptr_alignment)]

use crate::frame::Frame;
use crate::route::{self, Args, Conv, Float, MemView, Raw, Router, Scratch};
use crate::{Mem, RawMem, Value, read_via_bytes, write_via_bytes};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU64, Ordering};

/// The first game address the arena holds.
const BASE: u32 = 0x0010_0000;
/// Pages the arena holds.
const PAGES: usize = 24;
/// Pages inside the arena that are not mapped (reads and writes there go
/// to the router, as does a value over the edge of one).
const HOLES: [usize; 3] = [5, 6, 17];

/// One call the router was asked to serve.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Served {
    Read(u32, usize),
    Write(u32, Vec<u8>),
}

/// An arena of [`PAGES`] pages from [`BASE`] as a router with a view.
struct Env {
    buf: Vec<u8>,
    bitmap: Vec<AtomicU64>,
    log: Vec<Served>,
    view: bool,
}

impl Env {
    fn new(seed: u64, view: bool) -> Self {
        let mut rng = Rng(seed);
        let buf: Vec<u8> = (0..PAGES * 4096).map(|_| rng.next() as u8).collect();
        let bitmap: Vec<AtomicU64> = (0..(1 << 20) / 64).map(|_| AtomicU64::new(0)).collect();
        for p in 0..PAGES {
            if !HOLES.contains(&p) {
                let page = (BASE as usize >> 12) + p;
                bitmap[page / 64].fetch_or(1 << (page % 64), Ordering::Relaxed);
            }
        }
        Self {
            buf,
            bitmap,
            log: Vec::new(),
            view,
        }
    }

    /// The byte the router serves at `addr` when it is not in a mapped page
    /// of the arena: its address mixed up.
    fn outside(addr: u32) -> u8 {
        (addr.wrapping_mul(0x9e37_79b1) >> 13) as u8 ^ 0x5a
    }

    fn mapped(addr: u32) -> Option<usize> {
        let off = addr.checked_sub(BASE)? as usize;
        let page = off >> 12;
        (page < PAGES && !HOLES.contains(&page)).then_some(off)
    }
}

impl Router for Env {
    fn call(&mut self, _: u32, _: Conv, _: &Args, _: Float) -> Raw {
        Raw::default()
    }
    fn call_x87(&mut self, _: u32, _: &[f64], _: Float) -> f64 {
        0.0
    }
    fn read_bytes(&mut self, addr: u32, out: &mut [u8]) {
        self.log.push(Served::Read(addr, out.len()));
        for (i, b) in out.iter_mut().enumerate() {
            let a = addr.wrapping_add(i as u32);
            *b = Self::mapped(a).map_or_else(|| Self::outside(a), |o| self.buf[o]);
        }
    }
    fn write_bytes(&mut self, addr: u32, data: &[u8]) {
        self.log.push(Served::Write(addr, data.to_vec()));
        for (i, b) in data.iter().enumerate() {
            if let Some(o) = Self::mapped(addr.wrapping_add(i as u32)) {
                self.buf[o] = *b;
            }
        }
    }
    fn scratch(&mut self, _: Scratch) -> u32 {
        0
    }
    fn frame_alloc(&mut self, _: u32) -> u32 {
        0
    }
    fn frame_free(&mut self, _: u32) {}
    fn mem_view(&self) -> Option<MemView> {
        self.view.then(|| {
            // SAFETY: `buf` is the bytes of the mapped pages from `BASE`
            // and `bitmap` marks exactly those; both outlive the router.
            unsafe {
                MemView::new(
                    self.buf.as_ptr().cast_mut().wrapping_sub(BASE as usize),
                    self.bitmap.as_ptr(),
                )
            }
        })
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

/// An address: inside the arena, over a page's edge by 0 to `size` bytes
/// (mapped or not), in a hole, below or above the arena, near 4 GB.
fn address(rng: &mut Rng, size: usize) -> u32 {
    let page = rng.below(PAGES as u64 + 2) as u32;
    let edge = BASE + (page << 12);
    match rng.below(8) {
        0 => edge.wrapping_sub(rng.below(size as u64 + 2) as u32),
        1 => edge
            .wrapping_sub(size as u32 - 1)
            .wrapping_add(rng.below(2) as u32),
        2 => BASE.wrapping_add(rng.below(PAGES as u64 * 4096) as u32),
        3 => BASE.wrapping_sub(rng.below(64) as u32),
        4 => 0xffff_ffff - rng.below(64) as u32,
        5 => rng.below(64) as u32,
        6 => BASE + (HOLES[rng.below(3) as usize] as u32) * 4096 + rng.below(4096) as u32,
        _ => BASE + rng.below(PAGES as u64 * 4096 - size as u64) as u32,
    }
}

/// A value whose bits are random, with the float edge cases mixed in
/// (signed zero, NaNs with payloads, denormals, infinities).
fn value<T: Value>(rng: &mut Rng) -> T {
    let mut bytes = vec![0u8; T::SIZE];
    for b in &mut bytes {
        *b = rng.next() as u8;
    }
    if rng.below(3) == 0 {
        const WORDS: [u32; 10] = [
            0x8000_0000,
            0x0000_0000,
            0x7fc0_0001,
            0xffa0_0000,
            0x0000_0001,
            0x807f_ffff,
            0x7f80_0000,
            0xff80_0000,
            0xffff_ffff,
            0x3f80_0000,
        ];
        for chunk in bytes.chunks_mut(4) {
            let w = WORDS[rng.below(10) as usize].to_le_bytes();
            let n = chunk.len();
            chunk.copy_from_slice(&w[..n]);
        }
    }
    T::from_bytes(&bytes)
}

fn bits<T: Value>(v: T) -> Vec<u8> {
    let mut b = vec![0u8; T::SIZE];
    v.to_bytes(&mut b);
    b
}

/// Runs `n` random reads and writes of `T` on a reference arena (the byte
/// path) and a new one (the typed path) and compares everything.
fn same<T: Value>(seed: u64, view: bool, n: usize) {
    let mut rng = Rng(seed ^ ((T::SIZE as u64) << 32) | 1);
    let mut old = Env::new(7, view);
    let mut new = Env::new(7, view);
    for step in 0..n {
        let addr = address(&mut rng, T::SIZE);
        let write = rng.below(2) == 0;
        let v: T = value(&mut rng);
        let (a, b) = if write {
            {
                let p = NonNull::from(&mut old as &mut dyn Router);
                // SAFETY: `old` outlives the guard and is used only through it.
                let _g = unsafe { route::enter(p) };
                write_via_bytes(&mut RawMem::new(BASE), addr, v);
            }
            {
                let p = NonNull::from(&mut new as &mut dyn Router);
                // SAFETY: as above.
                let _g = unsafe { route::enter(p) };
                RawMem::new(BASE).write(addr, v);
            }
            (Vec::new(), Vec::new())
        } else {
            let a = {
                let p = NonNull::from(&mut old as &mut dyn Router);
                // SAFETY: as above.
                let _g = unsafe { route::enter(p) };
                bits(read_via_bytes::<T, _>(&RawMem::new(BASE), addr))
            };
            let b = {
                let p = NonNull::from(&mut new as &mut dyn Router);
                // SAFETY: as above.
                let _g = unsafe { route::enter(p) };
                bits(RawMem::new(BASE).read::<T>(addr))
            };
            (a, b)
        };
        assert_eq!(
            a,
            b,
            "{} bytes at {addr:#x}, step {step}, write {write}",
            T::SIZE
        );
        assert_eq!(
            old.log,
            new.log,
            "{} bytes at {addr:#x}, step {step}",
            T::SIZE
        );
    }
    assert_eq!(old.buf, new.buf, "{} byte values, memory", T::SIZE);
    assert_eq!(old.log, new.log, "{} byte values, calls", T::SIZE);
}

fn every_type(seed: u64, view: bool, n: usize) {
    same::<u8>(seed, view, n);
    same::<i8>(seed, view, n);
    same::<u16>(seed, view, n);
    same::<i16>(seed, view, n);
    same::<u32>(seed, view, n);
    same::<i32>(seed, view, n);
    same::<u64>(seed, view, n);
    same::<i64>(seed, view, n);
    same::<f32>(seed, view, n);
    same::<f64>(seed, view, n);
    same::<[u8; 3]>(seed, view, n);
    same::<[u16; 3]>(seed, view, n);
    same::<[u32; 2]>(seed, view, n);
    same::<[f32; 2]>(seed, view, n);
    same::<[f32; 3]>(seed, view, n);
    same::<[f32; 4]>(seed, view, n);
    same::<[u32; 4]>(seed, view, n);
    same::<[f32; 12]>(seed, view, n);
    same::<[u32; 16]>(seed, view, n);
    same::<[f32; 16]>(seed, view, n);
    same::<[u32; 24]>(seed, view, n);
    same::<[u8; 100]>(seed, view, n);
    same::<[[f32; 4]; 4]>(seed, view, n);
    same::<[[u32; 4]; 8]>(seed, view, n);
}

#[test]
fn typed_access_matches_the_byte_path() {
    for seed in 1..=4 {
        every_type(seed, true, 6000);
    }
}

#[test]
fn typed_access_without_a_view_goes_to_the_router() {
    every_type(9, false, 600);
}

#[test]
fn typed_access_without_a_router_reads_zero_and_drops_writes() {
    let mut m = RawMem::new(BASE);
    assert_eq!(m.read::<u32>(BASE), 0);
    assert_eq!(m.read::<[f32; 16]>(BASE + 100), [0.0; 16]);
    m.write(BASE, 5u32);
    assert_eq!(m.read::<u32>(BASE), 0);
}

#[test]
fn a_word_is_loaded_where_it_is_each_time() {
    // the wait loops' contract: a word the game's other threads write is
    // loaded from the arena on every read
    let mut env = Env::new(3, true);
    let p = NonNull::from(&mut env as &mut dyn Router);
    // SAFETY: `env` outlives the guard and is used only through it.
    let _g = unsafe { route::enter(p) };
    let m = RawMem::new(BASE);
    let at = BASE + 0x40;
    for v in [0u32, 1, 0xdead_beef] {
        // SAFETY: the router is entered above; only this thread uses `env`.
        let env = unsafe { &mut *p.as_ptr().cast::<Env>() };
        env.buf[0x40..0x44].copy_from_slice(&v.to_le_bytes());
        assert_eq!(m.read::<u32>(at), v);
    }
}

/// Where the test's frames sit and how long they are.
const FRAME_AT: u32 = 0xffff_ff80;
const FRAME_LEN: usize = 0x80;

/// An address for the frame tests: in, over the edges of and around the
/// frame, else as [`address`].
fn framed_address(rng: &mut Rng, size: usize) -> u32 {
    match rng.below(4) {
        0 => FRAME_AT.wrapping_add(rng.below(FRAME_LEN as u64) as u32),
        1 => FRAME_AT.wrapping_sub(rng.below(size as u64 + 1) as u32),
        2 => FRAME_AT
            .wrapping_add(FRAME_LEN as u32)
            .wrapping_sub(rng.below(size as u64 + 1) as u32),
        _ => address(rng, size),
    }
}

/// [`same`] through a [`Frame`] over the game's memory.
fn same_framed<T: Value>(seed: u64, n: usize) {
    let mut rng = Rng(seed ^ ((T::SIZE as u64) << 32) | 1);
    let mut old = Env::new(7, true);
    let mut new = Env::new(7, true);
    let mut ma = {
        let p = NonNull::from(&mut old as &mut dyn Router);
        // SAFETY: `old` outlives the guard and is used only through it.
        let _g = unsafe { route::enter(p) };
        RawMem::new(BASE)
    };
    let mut mb = {
        let p = NonNull::from(&mut new as &mut dyn Router);
        // SAFETY: as above.
        let _g = unsafe { route::enter(p) };
        RawMem::new(BASE)
    };
    let mut fa = Frame::new(&mut ma, FRAME_AT, FRAME_LEN);
    let mut fb = Frame::new(&mut mb, FRAME_AT, FRAME_LEN);
    for step in 0..n {
        let addr = framed_address(&mut rng, T::SIZE);
        let write = rng.below(2) == 0;
        let v: T = value(&mut rng);
        let (a, b) = {
            let pa = NonNull::from(&mut old as &mut dyn Router);
            // SAFETY: as above.
            let ga = unsafe { route::enter(pa) };
            let a = if write {
                write_via_bytes(&mut fa, addr, v);
                Vec::new()
            } else {
                bits(read_via_bytes::<T, _>(&fa, addr))
            };
            drop(ga);
            let pb = NonNull::from(&mut new as &mut dyn Router);
            // SAFETY: as above.
            let _gb = unsafe { route::enter(pb) };
            let b = if write {
                fb.write(addr, v);
                Vec::new()
            } else {
                bits(fb.read::<T>(addr))
            };
            (a, b)
        };
        assert_eq!(
            a,
            b,
            "{} bytes at {addr:#x}, step {step}, write {write}",
            T::SIZE
        );
        assert_eq!(
            old.log,
            new.log,
            "{} bytes at {addr:#x}, step {step}",
            T::SIZE
        );
    }
    let pa = NonNull::from(&mut old as &mut dyn Router);
    // SAFETY: as above.
    let ga = unsafe { route::enter(pa) };
    let ba = read_via_bytes::<[u8; FRAME_LEN], _>(&fa, FRAME_AT);
    drop(ga);
    let pb = NonNull::from(&mut new as &mut dyn Router);
    // SAFETY: as above.
    let _gb = unsafe { route::enter(pb) };
    let bb = fb.read::<[u8; FRAME_LEN]>(FRAME_AT);
    assert_eq!(ba, bb, "{} byte values, frame", T::SIZE);
    assert_eq!(old.buf, new.buf, "{} byte values, memory", T::SIZE);
    assert_eq!(old.log, new.log, "{} byte values, calls", T::SIZE);
}

#[test]
fn a_frames_typed_access_matches_the_byte_path() {
    for seed in 1..=3 {
        same_framed::<u8>(seed, 3000);
        same_framed::<u16>(seed, 3000);
        same_framed::<u32>(seed, 3000);
        same_framed::<i32>(seed, 3000);
        same_framed::<u64>(seed, 3000);
        same_framed::<f32>(seed, 3000);
        same_framed::<f64>(seed, 3000);
        same_framed::<[f32; 3]>(seed, 3000);
        same_framed::<[f32; 4]>(seed, 3000);
        same_framed::<[u32; 16]>(seed, 3000);
        same_framed::<[u32; 24]>(seed, 3000);
        same_framed::<[u8; 100]>(seed, 3000);
    }
}
