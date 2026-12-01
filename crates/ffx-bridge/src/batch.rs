//! Blocks of words for the loops the originals run one word at a time.
//!
//! Each helper does what its word-by-word loop did, in whole reads and
//! writes: the same bytes end up in memory and the same bytes are read.
//! They do so for every address, so a loop whose source and destination
//! overlap (where reading all first is not the loop's order) is run word
//! by word as before; only a source and destination that are the same
//! bytes or share none take the block path.

use crate::Mem;

/// Whether `len` bytes at `a` and at `b` are the same bytes or share none
/// (addresses wrap at 4 GB): then reading a block and writing a block
/// equals reading and writing word by word.
#[inline]
#[must_use]
pub fn same_or_apart(a: u32, b: u32, len: u32) -> bool {
    a == b || (a.wrapping_sub(b) >= len && b.wrapping_sub(a) >= len)
}

/// A float's bits as `fld dword` / `fstp dword` leave them: a signalling
/// NaN comes out quiet, every other value as it was ([`crate::x87::store`] of
/// [`crate::x87::load`], without the `f64` in between).
#[inline]
#[must_use]
pub fn rounded(v: u32) -> u32 {
    if v & 0x7f80_0000 == 0x7f80_0000 && v & 0x007f_ffff != 0 {
        v | 0x0040_0000
    } else {
        v
    }
}

/// `for w in 0..N { write(dst + 4 w, store(load(read(src + 4 w)))) }`:
/// `N` words copied through the x87 (`fld dword` / `fstp dword`: a
/// signalling NaN comes out quiet).
///
/// # Panics
/// Never; `N` is at most a few hundred words in the callers.
#[inline]
#[allow(clippy::cast_possible_truncation)] // N is a small word count
pub fn copy_rounded<const N: usize>(m: &mut impl Mem, dst: u32, src: u32) {
    if same_or_apart(dst, src, 4 * N as u32) {
        let w: [u32; N] = m.read(src);
        m.write(dst, w.map(rounded));
    } else {
        for i in 0..N as u32 {
            let v: u32 = m.read(src.wrapping_add(4 * i));
            m.write(dst.wrapping_add(4 * i), rounded(v));
        }
    }
}

/// `for w in 0..N { write(dst + 4 w, read(src + 4 w)) }`: `N` words copied
/// as they are.
#[inline]
#[allow(clippy::cast_possible_truncation)] // N is a small word count
pub fn copy_words<const N: usize>(m: &mut impl Mem, dst: u32, src: u32) {
    if same_or_apart(dst, src, 4 * N as u32) {
        let w: [u32; N] = m.read(src);
        m.write(dst, w);
    } else {
        for i in 0..N as u32 {
            let v: u32 = m.read(src.wrapping_add(4 * i));
            m.write(dst.wrapping_add(4 * i), v);
        }
    }
}

/// `for i in (0..bytes).step_by(4) { write(dst + i, 0u32) }`: `bytes` (a
/// multiple of 4) zeroed, 64 bytes a write.
#[inline]
pub fn zero_words(m: &mut impl Mem, dst: u32, bytes: u32) {
    let mut at = 0u32;
    while bytes - at >= 64 {
        m.write(dst.wrapping_add(at), [0u32; 16]);
        at += 64;
    }
    while at < bytes {
        m.write(dst.wrapping_add(at), 0u32);
        at += 4;
    }
}

#[cfg(test)]
#[allow(clippy::pedantic)]
mod tests {
    use super::*;
    use crate::{VecMem, x87};

    const BASE: u32 = 0x1000;
    const LEN: usize = 0x400;

    struct Rng(u64);
    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
        /// A word: random bits, with float edge cases (signed zero,
        /// signalling and quiet NaNs, denormals, infinities).
        fn word(&mut self) -> u32 {
            let r = self.next();
            let v = (r >> 8) as u32;
            match r % 8 {
                0 => 0x8000_0000,
                1 => 0x7fa0_0001 | (v & 0x8000_0000),
                2 => v & 0x807f_ffff,
                3 => 0x7f80_0000 | (v & 0x8000_0000),
                4 => 0x7fc0_0000 | (v & 0x803f_ffff),
                _ => v,
            }
        }
    }

    fn memory(rng: &mut Rng) -> VecMem {
        let mut m = VecMem::new(BASE, LEN);
        for w in m.bytes.chunks_mut(4) {
            w.copy_from_slice(&rng.word().to_le_bytes());
        }
        m
    }

    /// An offset into the memory, a word-aligned one mostly.
    fn offset(rng: &mut Rng, span: usize) -> u32 {
        let o = (rng.next() as usize) % (LEN - span);
        let o = if rng.next() & 3 == 0 { o } else { o & !3 };
        BASE + o as u32
    }

    fn old_copy_rounded(m: &mut VecMem, dst: u32, src: u32, n: u32) {
        for i in 0..n {
            let v: u32 = m.read(src + 4 * i);
            m.write(dst + 4 * i, x87::store(x87::load(v)));
        }
    }

    fn old_copy_words(m: &mut VecMem, dst: u32, src: u32, n: u32) {
        for i in 0..n {
            let v: u32 = m.read(src + 4 * i);
            m.write(dst + 4 * i, v);
        }
    }

    #[test]
    fn rounded_is_the_x87_round_trip() {
        let mut rng = Rng(0x0dd_ba11_cafe_f00d);
        let check = |v: u32| assert_eq!(rounded(v), x87::store(x87::load(v)), "{v:#x}");
        // every exponent and sign with edge fractions, then random words
        for sign in [0u32, 0x8000_0000] {
            for exp in 0..=0xffu32 {
                for frac in [0, 1, 2, 0x3f_ffff, 0x40_0000, 0x40_0001, 0x7f_ffff] {
                    check(sign | exp << 23 | frac);
                }
            }
        }
        for _ in 0..1_000_000 {
            check(rng.word());
            check(rng.next() as u32);
        }
    }

    #[test]
    fn copy_rounded_equals_the_word_loop() {
        let mut rng = Rng(0x9e37_79b9_7f4a_7c15);
        for step in 0..20_000 {
            let mut a = memory(&mut rng);
            let mut b = a.clone();
            // the same address, close ones (overlapping, unaligned too)
            // and far ones
            let src = offset(&mut rng, 64);
            let dst = match rng.next() % 4 {
                0 => src,
                1 => src.wrapping_add((rng.next() % 129) as u32).wrapping_sub(64),
                _ => offset(&mut rng, 64),
            };
            if dst < BASE || dst as usize + 64 > BASE as usize + LEN {
                continue;
            }
            old_copy_rounded(&mut a, dst, src, 16);
            copy_rounded::<16>(&mut b, dst, src);
            assert_eq!(
                a.bytes, b.bytes,
                "16 words {src:#x} to {dst:#x}, step {step}"
            );
            old_copy_rounded(&mut a, dst, src, 3);
            copy_rounded::<3>(&mut b, dst, src);
            assert_eq!(
                a.bytes, b.bytes,
                "3 words {src:#x} to {dst:#x}, step {step}"
            );
        }
    }

    #[test]
    fn copy_words_equals_the_word_loop() {
        let mut rng = Rng(0x2545_f491_4f6c_dd1d);
        for step in 0..20_000 {
            let mut a = memory(&mut rng);
            let mut b = a.clone();
            let src = offset(&mut rng, 64);
            let dst = match rng.next() % 4 {
                0 => src,
                1 => src.wrapping_add((rng.next() % 129) as u32).wrapping_sub(64),
                _ => offset(&mut rng, 64),
            };
            if dst < BASE || dst as usize + 64 > BASE as usize + LEN {
                continue;
            }
            old_copy_words(&mut a, dst, src, 16);
            copy_words::<16>(&mut b, dst, src);
            assert_eq!(
                a.bytes, b.bytes,
                "16 words {src:#x} to {dst:#x}, step {step}"
            );
        }
    }

    #[test]
    fn zero_words_equals_the_word_loop() {
        let mut rng = Rng(0x1234_5678_9abc_def1);
        for bytes in (0..=300u32).step_by(4) {
            for _ in 0..20 {
                let mut a = memory(&mut rng);
                let mut b = a.clone();
                let dst = offset(&mut rng, 304);
                for i in (0..bytes).step_by(4) {
                    a.write(dst + i, 0u32);
                }
                zero_words(&mut b, dst, bytes);
                assert_eq!(a.bytes, b.bytes, "{bytes} bytes at {dst:#x}");
            }
        }
    }

    #[test]
    fn apart_is_modular() {
        assert!(same_or_apart(0x100, 0x100, 64));
        assert!(same_or_apart(0x100, 0x140, 64));
        assert!(!same_or_apart(0x100, 0x13c, 64));
        assert!(!same_or_apart(0x13c, 0x100, 64));
        // across the 4 GB wrap
        assert!(!same_or_apart(0xffff_fff0, 0x10, 64));
        assert!(same_or_apart(0xffff_ffc0, 0, 64));
    }
}
