//! Developer cheats in `ffx-rust` (docs/harness.md, "Developer cheats"):
//! the shared [`ffx_cheat`] over the emulated game. The hook's harness runs
//! the same cheats on `FFX.exe`.

pub use ffx_cheat::Cheat;

use crate::exec::Exec;

/// The emulated game as [`ffx_cheat`] sees it.
pub(crate) struct HostGame<'e>(pub(crate) &'e mut Exec);

impl ffx_cheat::Game for HostGame<'_> {
    type M<'a>
        = crate::arena::ArenaRef<'a>
    where
        Self: 'a;

    fn mem(&self) -> Self::M<'_> {
        self.0.mem()
    }

    fn call(&mut self, sym: u32, args: &[u32]) -> Result<u32, String> {
        self.0.call_cdecl(sym, args).map_err(|err| err.to_string())
    }

    fn leave_title(&mut self) -> Result<(), String> {
        crate::harness::leave_title(self.0)
    }
}

/// Runs a cheat on the main thread at a frame boundary.
///
/// # Errors
/// As [`ffx_cheat::run`].
pub fn run(e: &mut Exec, cheat: &Cheat) -> Result<String, String> {
    ffx_cheat::run(&mut HostGame(e), cheat)
}
