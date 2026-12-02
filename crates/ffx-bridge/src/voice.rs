//! The voice language (`docs/voice-language.md`): which language the
//! game's voices, sound effects and movies play in, apart from the text.
//!
//! `FFX.exe` derives all of them from the localization manager's first word
//! (`LocalizationManager_Initialize` `0x006db090`: 0 Japanese, 1 Western,
//! 3 Korean and Chinese), while the text reads the game language at `+4`.
//! A player who wants English text and Japanese voices sets the voice
//! language to Japanese; the ports that choose a voice, sound effect or
//! movie folder read [`audio_kind`] instead of the word. Nothing else
//! changes, so the text, the menus and the saves stay as they were.
//!
//! The value starts as [`Voice::Follow`] (the original's behavior, so the
//! unit and oracle tests of a port see the original). `ffx_host::voice`
//! sets it once at start; nothing else calls [`set`].
//!
//! A port that reads it does so once at its entry and hands the bool to an
//! inner function, so a test calls the inner function with both values and
//! never touches the global.

use std::sync::atomic::{AtomicBool, Ordering};

static JAPANESE: AtomicBool = AtomicBool::new(false);

/// The voice language setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Voice {
    /// The voices follow the text language, as in the original.
    #[default]
    Follow,
    /// Japanese voices, sound effects and movies.
    Japanese,
}

impl Voice {
    /// The setting's id in `GameSetting.ini` (`VoiceLanguage=`) and
    /// `FFX_VOICE_LANGUAGE`.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Voice::Follow => "follow",
            Voice::Japanese => "jp",
        }
    }

    /// The setting with this id (case does not matter; `ja` and `japanese`
    /// count as `jp`, `text` and an empty value as `follow`).
    #[must_use]
    pub fn from_id(id: &str) -> Option<Voice> {
        match id.trim().to_ascii_lowercase().as_str() {
            "" | "follow" | "text" | "default" => Some(Voice::Follow),
            "jp" | "ja" | "japanese" => Some(Voice::Japanese),
            _ => None,
        }
    }
}

/// Whether the voices are Japanese whatever the text. One relaxed load:
/// read it once at a function's entry.
#[inline]
#[must_use]
pub fn japanese() -> bool {
    JAPANESE.load(Ordering::Relaxed)
}

/// The setting now.
#[must_use]
pub fn get() -> Voice {
    if japanese() {
        Voice::Japanese
    } else {
        Voice::Follow
    }
}

/// Sets the voice language. Only the host's loader calls this, once at
/// start.
pub fn set(v: Voice) {
    JAPANESE.store(v == Voice::Japanese, Ordering::Relaxed);
}

/// The localization word (`LocalizationManager +0`) the voices, sound
/// effects and movies see: with `japanese` set, the Western words 1 and 2
/// (which pick `Voice/US/`, `SFX/US/` and the US movie list) become 0, the
/// Japanese word; the others (0, and 3 for Korean and Chinese, which are
/// Japanese-voiced already) stay.
#[inline]
#[must_use]
pub fn audio_kind(kind: u32, japanese: bool) -> u32 {
    if japanese && matches!(kind, 1 | 2) {
        0
    } else {
        kind
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_western_words_change() {
        for kind in [0, 3, 4, 5, 9, 0xff] {
            assert_eq!(audio_kind(kind, true), kind);
        }
        for kind in [1, 2] {
            assert_eq!(audio_kind(kind, true), 0);
        }
        for kind in 0..8 {
            assert_eq!(audio_kind(kind, false), kind);
        }
    }

    #[test]
    fn ids_round_trip() {
        for v in [Voice::Follow, Voice::Japanese] {
            assert_eq!(Voice::from_id(v.id()), Some(v));
        }
        assert_eq!(Voice::from_id(" JP "), Some(Voice::Japanese));
        assert_eq!(Voice::from_id(""), Some(Voice::Follow));
        assert_eq!(Voice::from_id("en"), None);
    }

    // The only test in this crate that touches the global; it restores it.
    #[test]
    fn set_and_get() {
        assert_eq!(get(), Voice::Follow);
        set(Voice::Japanese);
        assert!(japanese());
        assert_eq!(get(), Voice::Japanese);
        set(Voice::Follow);
        assert!(!japanese());
    }
}
