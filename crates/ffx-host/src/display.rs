//! The game's two window-level platform questions, as `FFX.exe` asks them
//! (`Phyre_PFramework_PWindowWin32Base_WndProc` `0x00625130`,
//! `applyScreenMode` `0x0062bf00`, `restoreDisplay` `0x006270a0`):
//!
//! - **The quit question.** Alt+F4 (`WM_SYSKEYDOWN`, `VK_F4`, context bit)
//!   makes the procedure show `MessageBoxA(hwnd, string 0x78ac, caption,
//!   MB_OKCANCEL | MB_ICONEXCLAMATION)` between `NotifySuspend` and
//!   `NotifyResume`; `IDOK` goes to `DefWindowProcA`, which sends
//!   `WM_CLOSE`, any other answer is swallowed. The title-bar close button
//!   sends `WM_CLOSE` with no question in the original.
//! - **Full screen.** `applyScreenMode` calls `ChangeDisplaySettingsA`:
//!   mode 1 with a `DEVMODEA` (`dmFields` bits per pixel, width, height;
//!   32 bits) and `CDS_FULLSCREEN`, modes 0 and 2 with no mode and
//!   `CDS_RESET`; `WM_CLOSE` first undoes it (`restoreDisplay`:
//!   `ChangeDisplaySettingsA(0, 0)` when the window is full screen).
//!
//! The display mode belongs to the whole session, not to a desktop: a
//! harness or hidden-desktop run would change the player's real screen, so
//! only a player's run ([`crate::player::is_run`]) outside the harness's
//! background mode really asks Windows; every other run notes what it
//! would have done and answers success. This file is the decisions; the
//! Windows calls are in `platform/windows.rs`.

use std::sync::atomic::{AtomicBool, Ordering};

/// `CDS_FULLSCREEN`: the mode lasts as long as the process.
pub const CDS_FULLSCREEN: u32 = 0x4;
/// `IDOK`.
pub const IDOK: i32 = 1;
/// `IDCANCEL`.
pub const IDCANCEL: i32 = 2;
/// `DEVMODEA` is 0x9c bytes (`dmSize` of the game's frame).
pub const DEVMODE_SIZE: usize = 0x9c;

/// What `ChangeDisplaySettingsA(mode, flags)` asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeRequest {
    /// No mode: the registry's (`restoreDisplay`, windowed and borderless).
    Registry { flags: u32 },
    /// A new mode of `width` x `height` pixels at `bits` per pixel.
    Set {
        width: u32,
        height: u32,
        bits: u32,
        flags: u32,
    },
}

fn word(dm: &[u8], at: usize) -> u32 {
    dm.get(at..at + 4)
        .map_or(0, |b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

/// Reads the game's call: `dm` is the `DEVMODEA` it passed (`None` for a
/// null pointer).
#[must_use]
pub fn parse_mode(dm: Option<&[u8]>, flags: u32) -> ModeRequest {
    match dm {
        None => ModeRequest::Registry { flags },
        Some(b) => ModeRequest::Set {
            bits: word(b, 0x68),
            width: word(b, 0x6c),
            height: word(b, 0x70),
            flags,
        },
    }
}

impl ModeRequest {
    /// The line the notes carry.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Registry { flags } => format!("ChangeDisplaySettingsA(registry mode, {flags:#x})"),
            Self::Set {
                width,
                height,
                bits,
                flags,
            } => format!("ChangeDisplaySettingsA({width}x{height}x{bits}, {flags:#x})"),
        }
    }
}

/// Whether the call goes to Windows: a player's run, not the harness's
/// background mode.
#[must_use]
pub fn really_change(player_run: bool, background: bool) -> bool {
    player_run && !background
}

/// Set while a mode of the game's own is in force, so `WM_CLOSE` knows
/// whether `restoreDisplay` has anything to undo.
static CHANGED: AtomicBool = AtomicBool::new(false);

/// Notes the outcome of a call: a set mode that succeeded is in force, the
/// registry's is not.
pub fn record(req: &ModeRequest, applied: bool) {
    CHANGED.store(applied && matches!(req, ModeRequest::Set { .. }), Ordering::Relaxed);
}

/// Whether the game's mode is in force.
#[must_use]
pub fn changed() -> bool {
    CHANGED.load(Ordering::Relaxed)
}

/// The answer to the game's message box when nobody can click it (the
/// harness's background mode): `FFX_HOST_MESSAGEBOX_ANSWER` `cancel` or
/// `ok` (the default, as the harness's hook answers).
#[must_use]
pub fn scripted_answer(var: Option<&str>) -> i32 {
    match var.map(str::to_ascii_lowercase).as_deref() {
        Some("cancel") => IDCANCEL,
        _ => IDOK,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn devmode(w: u32, h: u32, bits: u32) -> Vec<u8> {
        let mut b = vec![0u8; DEVMODE_SIZE];
        b[0x68..0x6c].copy_from_slice(&bits.to_le_bytes());
        b[0x6c..0x70].copy_from_slice(&w.to_le_bytes());
        b[0x70..0x74].copy_from_slice(&h.to_le_bytes());
        b
    }

    #[test]
    fn full_screen_call_reads_the_devmode_the_game_builds() {
        let dm = devmode(1920, 1080, 32);
        let r = parse_mode(Some(&dm), CDS_FULLSCREEN);
        assert_eq!(
            r,
            ModeRequest::Set {
                width: 1920,
                height: 1080,
                bits: 32,
                flags: 4
            }
        );
        assert_eq!(r.describe(), "ChangeDisplaySettingsA(1920x1080x32, 0x4)");
    }

    #[test]
    fn windowed_and_restore_calls_have_no_mode() {
        assert_eq!(
            parse_mode(None, 0x4000_0000),
            ModeRequest::Registry { flags: 0x4000_0000 }
        );
    }

    #[test]
    fn only_a_players_foreground_run_changes_the_display() {
        assert!(really_change(true, false));
        assert!(!really_change(true, true));
        assert!(!really_change(false, false));
        assert!(!really_change(false, true));
    }

    #[test]
    fn restore_has_work_only_after_a_set_mode_that_worked() {
        let set = parse_mode(Some(&devmode(1280, 720, 32)), CDS_FULLSCREEN);
        record(&set, false);
        assert!(!changed());
        record(&set, true);
        assert!(changed());
        record(&parse_mode(None, 0), true);
        assert!(!changed());
    }

    #[test]
    fn the_scripted_answer_is_ok_unless_cancel_is_asked() {
        assert_eq!(scripted_answer(None), IDOK);
        assert_eq!(scripted_answer(Some("Cancel")), IDCANCEL);
        assert_eq!(scripted_answer(Some("x")), IDOK);
    }
}
