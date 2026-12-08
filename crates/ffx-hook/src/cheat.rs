//! Developer cheats on `FFX.exe` (docs/harness.md, "Developer cheats"):
//! the shared [`ffx_cheat`] over the hooked game's own memory and code, the
//! same lines `ffx-rust`'s harness and replays run.

use std::sync::atomic::Ordering;

use ffx_bridge::RawMem;

/// The hooked game as [`ffx_cheat`] sees it; used on the main thread
/// between two updates.
pub(crate) struct HookGame;

impl ffx_cheat::Game for HookGame {
    type M<'a> = RawMem;

    fn mem(&self) -> RawMem {
        #[allow(clippy::cast_possible_truncation)] // a 32-bit process
        RawMem::new(crate::GAME_BASE.load(Ordering::Acquire) as u32)
    }

    fn call(&mut self, sym: u32, args: &[u32]) -> Result<u32, String> {
        // SAFETY: a cheat's call into the game, on the main thread between
        // two updates, as the harness's `call`.
        Ok(unsafe { crate::harness::call(crate::rebase(sym), args) })
    }

    fn leave_title(&mut self) -> Result<(), String> {
        Err("cheat warp from the title: loadsave or devsave first".into())
    }
}
