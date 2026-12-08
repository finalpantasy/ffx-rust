//! The ultrawide option's state (`docs/ultrawide.md`): the shape of a wider
//! window and whether this frame is drawn "boxed".
//!
//! The ports read it only when [`Fix::Ultrawide`] is on; with the fix off
//! every function here answers "not wide" and changes nothing, so the
//! unit and oracle tests of a port see the original.

use crate::fixes::{self, Fix};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// The aspect the original draws at: 16:9.
pub const SIXTEEN_NINE: f32 = 16.0 / 9.0;

static BOXED: AtomicBool = AtomicBool::new(false);
/// The UI cameras' aspect last applied (`f32` bits; 0 = none yet).
static UI_ASPECT: AtomicU32 = AtomicU32::new(0);

/// Whether the option is on.
#[inline]
#[must_use]
pub fn on() -> bool {
    fixes::on(Fix::Ultrawide)
}

/// The aspect of a `w` x `h` window when the option is on and the window is
/// wider than 16:9, else `None` (the original's layout).
#[must_use]
pub fn window_aspect(w: u32, h: u32) -> Option<f32> {
    // `w / h > 16 / 9` in integers
    if on() && h != 0 && u64::from(w) * 9 > u64::from(h) * 16 {
        #[allow(clippy::cast_precision_loss)] // window sizes are far below 2^24
        Some(w as f32 / h as f32)
    } else {
        None
    }
}

/// Whether this frame is drawn boxed: the picture is 16:9 and the window
/// shows it with bars (2D screens, movies, the sphere grid, loading
/// screens). Set by the frame's start and the loading screen.
#[must_use]
pub fn boxed() -> bool {
    BOXED.load(Ordering::Relaxed)
}

/// Sets [`boxed`].
pub fn set_boxed(v: bool) {
    BOXED.store(v, Ordering::Relaxed);
}

/// The aspect the UI cameras were last given (`f32` bits), 0 before the
/// first.
#[must_use]
pub fn ui_aspect_bits() -> u32 {
    UI_ASPECT.load(Ordering::Relaxed)
}

/// Records the UI cameras' aspect.
pub fn set_ui_aspect_bits(bits: u32) {
    UI_ASPECT.store(bits, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn off_and_on() {
        // one test: it changes the global bits
        fixes::set(0);
        assert_eq!(window_aspect(3440, 1440), None);
        fixes::set(Fix::Ultrawide.bit());
        set_boxed(false);
        assert_eq!(window_aspect(1920, 1080), None);
        assert_eq!(window_aspect(1280, 1024), None);
        let a = window_aspect(3440, 1440).unwrap();
        assert!((a - 3440.0 / 1440.0).abs() < 1e-6);
        set_boxed(true);
        assert!(boxed());
        set_boxed(false);
        fixes::set(0);
    }
}
