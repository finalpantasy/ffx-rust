//! The internal resolution scale option (`docs/graphics-options.md`): the
//! percentage of the window size the scene's render targets use.
//!
//! 100 (the start value) is the original: the ports take their own path and
//! nothing changes. `ffx_host::gfx_options::load` sets it once at start.

use std::sync::atomic::{AtomicU32, Ordering};

/// The lowest and highest percentage accepted.
pub const MIN: u32 = 25;
/// See [`MIN`].
pub const MAX: u32 = 400;

static PCT: AtomicU32 = AtomicU32::new(100);

/// The scale in percent (100 = the original).
#[inline]
#[must_use]
pub fn pct() -> u32 {
    PCT.load(Ordering::Relaxed)
}

/// Sets the scale, clamped to [`MIN`]..=[`MAX`]. Only the host's loader calls
/// this, once at start.
pub fn set_pct(v: u32) {
    PCT.store(v.clamp(MIN, MAX), Ordering::Relaxed);
}

/// `n` scaled by `pct` percent, at least 1 and rounded down to even (video
/// and post-process targets like even sizes). 100 returns `n` unchanged.
#[must_use]
pub fn scaled(n: u32, pct: u32) -> u32 {
    if pct == 100 {
        return n;
    }
    let v = (u64::from(n) * u64::from(pct) / 100) as u32;
    (v & !1).max(2)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hundred_is_the_original() {
        for n in [1, 3, 719, 1080, 1921] {
            assert_eq!(scaled(n, 100), n);
        }
        assert_eq!(pct(), 100);
    }

    #[test]
    fn scales_to_even_sizes() {
        assert_eq!(scaled(1080, 200), 2160);
        assert_eq!(scaled(1920, 50), 960);
        assert_eq!(scaled(1081, 50), 540);
        assert_eq!(scaled(1, 25), 2);
    }
}
