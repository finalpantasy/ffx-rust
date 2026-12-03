//! The game fixes (`docs/fixes.md`): one bit per fix, read by the ports.
//!
//! The bits start at 0 (the original's behavior), so the unit and oracle
//! tests of a port see the original. `ffx_host::fixes::load` sets them once
//! at start from the player's settings; nothing else calls [`set`].
//!
//! A fix inside a ported function reads its flag once at entry and hands
//! the bool to an inner function, so a test calls the inner function with
//! both values and never touches the global:
//!
//! ```ignore
//! pub fn port(m: &mut impl Mem, args: Args) -> u32 {
//!     let fix = ffx_bridge::fixes::on(ffx_bridge::fixes::Fix::BattleOver16Hits);
//!     port_with(m, args, fix)
//! }
//! ```

use std::sync::atomic::{AtomicU64, Ordering};

static BITS: AtomicU64 = AtomicU64::new(0);

/// One game fix. The id (`fixes` table key of
/// `mods/ffx-rust.fixes/settings.default.toml`) is [`Fix::id`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Fix {
    /// `farplane-video`: the Farplane's background movie plays.
    FarplaneVideo,
    /// `battle-over-16-hits`: an action with more than 16 hits no longer
    /// writes past the damage results.
    BattleOver16Hits,
    /// `rumble-graded`: controller rumble strength is graded instead of
    /// wrapping.
    RumbleGraded,
    /// `dpi-aware`: the window has the right pixel size on a scaled display.
    DpiAware,
    /// `keep-display-awake`: the display stays awake during play, as the
    /// game asks.
    KeepDisplayAwake,
    /// `save-write-failure`: a menu save whose file cannot be opened no
    /// longer crashes the game.
    SaveWriteFailure,
    /// `save-atomic-write`: a save or `GameSetting.ini` is written to a
    /// temporary file and moved into place when the game closes it.
    SaveAtomicWrite,
    /// `xinput-slot-order`: the game's pad index follows the connected
    /// controllers, not the `XInput` slot numbers.
    XinputSlotOrder,
    /// `bribe-gil-overflow`: a bribe of 16,777,216 gil or more keeps its
    /// chance instead of wrapping.
    BribeGilOverflow,
    /// `english-text-typos`: typos in the English game text are corrected
    /// as the tables load.
    EnglishTextTypos,
    /// `rng-seed-entropy`: a new game's random numbers start from more than
    /// the 256 seeds the clock's bytes give.
    RngSeedEntropy,
    /// `auto-item-ko-wearer`: Auto-Potion and Auto-Med are not queued for a
    /// wearer the hit knocked out.
    AutoItemKoWearer,
    /// `ultrawide`: a window wider than 16:9 shows more of the 3D world to
    /// the sides (the vertical field of view stays), with the UI kept at
    /// 16:9 in the middle; movies and 2D screens stay 16:9 with bars. Off
    /// by default: a player's option, not a defect of the original
    /// (`docs/ultrawide.md`).
    Ultrawide,
}

impl Fix {
    /// Every fix, in bit order.
    pub const ALL: [Fix; 13] = [
        Fix::FarplaneVideo,
        Fix::BattleOver16Hits,
        Fix::RumbleGraded,
        Fix::DpiAware,
        Fix::KeepDisplayAwake,
        Fix::SaveWriteFailure,
        Fix::SaveAtomicWrite,
        Fix::XinputSlotOrder,
        Fix::BribeGilOverflow,
        Fix::EnglishTextTypos,
        Fix::RngSeedEntropy,
        Fix::AutoItemKoWearer,
        Fix::Ultrawide,
    ];

    /// The id players and `FFX_FIXES` use (the settings key).
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Fix::FarplaneVideo => "farplane-video",
            Fix::BattleOver16Hits => "battle-over-16-hits",
            Fix::RumbleGraded => "rumble-graded",
            Fix::DpiAware => "dpi-aware",
            Fix::KeepDisplayAwake => "keep-display-awake",
            Fix::SaveWriteFailure => "save-write-failure",
            Fix::SaveAtomicWrite => "save-atomic-write",
            Fix::XinputSlotOrder => "xinput-slot-order",
            Fix::BribeGilOverflow => "bribe-gil-overflow",
            Fix::EnglishTextTypos => "english-text-typos",
            Fix::RngSeedEntropy => "rng-seed-entropy",
            Fix::AutoItemKoWearer => "auto-item-ko-wearer",
            Fix::Ultrawide => "ultrawide",
        }
    }

    /// The fix with this id.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Fix> {
        Self::ALL.into_iter().find(|f| f.id() == id)
    }

    /// Its bit.
    #[must_use]
    pub const fn bit(self) -> u64 {
        1 << self as u32
    }
}

/// Whether `f` is on. One relaxed load: read it once at a function's
/// entry, outside its loops.
#[inline]
#[must_use]
pub fn on(f: Fix) -> bool {
    BITS.load(Ordering::Relaxed) & f.bit() != 0
}

/// The bits now.
#[must_use]
pub fn bits() -> u64 {
    BITS.load(Ordering::Relaxed)
}

/// Sets the bits. Only the host's loader calls this, once at start.
pub fn set(bits: u64) {
    BITS.store(bits, Ordering::Relaxed);
}

/// The bits of these fixes.
#[must_use]
pub fn bits_of(fixes: &[Fix]) -> u64 {
    fixes.iter().fold(0, |b, f| b | f.bit())
}

/// The fixes in `bits`, in bit order.
#[must_use]
pub fn fixes_in(bits: u64) -> Vec<Fix> {
    Fix::ALL
        .into_iter()
        .filter(|f| bits & f.bit() != 0)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_and_bits_are_unique() {
        for (i, a) in Fix::ALL.iter().enumerate() {
            assert_eq!(a.bit(), 1 << i, "{}: bit order", a.id());
            assert_eq!(Fix::from_id(a.id()), Some(*a));
            for b in &Fix::ALL[i + 1..] {
                assert_ne!(a.id(), b.id());
            }
        }
        assert!(Fix::ALL.len() <= 64);
        assert_eq!(Fix::from_id("nope"), None);
    }

    // Branches that each add a fix can claim the same bit when merged; the
    // bit is the position in `ALL`, so a clash shows as a repeated id or a
    // count that does not match.
    #[test]
    fn every_bit_in_all_is_distinct() {
        let mut seen = 0u64;
        for f in Fix::ALL {
            assert_eq!(seen & f.bit(), 0, "{}: bit {} used twice", f.id(), f.bit());
            seen |= f.bit();
        }
        assert_eq!(seen.count_ones() as usize, Fix::ALL.len());
        assert_eq!(bits_of(&Fix::ALL), seen);
    }

    #[test]
    fn bits_round_trip() {
        let all = bits_of(&Fix::ALL);
        assert_eq!(fixes_in(all), Fix::ALL);
        assert_eq!(fixes_in(0), []);
        assert_eq!(
            fixes_in(bits_of(&[Fix::DpiAware, Fix::FarplaneVideo])),
            [Fix::FarplaneVideo, Fix::DpiAware]
        );
    }

    // The only test in this crate that touches the global; it restores 0.
    #[test]
    fn set_and_on() {
        assert_eq!(bits(), 0, "starts at the original");
        assert!(!on(Fix::RumbleGraded));
        set(Fix::RumbleGraded.bit());
        assert!(on(Fix::RumbleGraded));
        assert!(!on(Fix::DpiAware));
        set(0);
        assert!(!on(Fix::RumbleGraded));
    }
}
