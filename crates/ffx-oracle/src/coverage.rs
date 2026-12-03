//! Parity coverage: which `FFX.exe` functions the oracle tests run
//! (`FFX_ORACLE_COVERAGE=<file>`, docs/porting.md "Coverage").
//!
//! A test compares a Rust port with the original by calling the original's
//! address through [`crate::Oracle::call`] and running the port on a second
//! oracle's memory. The port itself runs as plain Rust, so no dispatch
//! shows which ports a test exercised. What the oracle does see is which
//! original addresses the tests call, and, as an option, which function
//! starts the original's code reached while running them.
//!
//! With `FFX_ORACLE_COVERAGE=<file>` set, the process appends to `<file>`
//! one line per address and kind, the first time that address shows up in
//! the process:
//!
//! ```text
//! D<TAB><test binary><TAB>0x<address><TAB><file>:<line>   a test called this address
//! C<TAB><test binary><TAB>0x<address><TAB><file>:<line>   the harvest host called it for a port
//! E<TAB><test binary><TAB>0x<address><TAB>-               the original entered this function while running
//! ```
//!
//! `<file>:<line>` is where the call is written (`#[track_caller]`). A test
//! file's own `impl Host for ...` makes its callbacks into the original
//! through `Oracle::call` too, and those lines read as `D`; the analysis
//! (`tools/port-coverage.py`) moves a `D` whose line lies inside an
//! `impl ... Host for` block of a test file to the callbacks.
//!
//! Addresses are `ffx.sym` addresses (the image rebased to `0x00400000`).
//! `D` says the original was called by a test, nothing more: the line does
//! not show that the same test also ran the port. A test can call an address
//! for setup (a helper that builds state in the original), and a case whose
//! Rust side is skipped or optional still records its `D`. So the share of
//! ports with a `D` is an upper bound on the share compared with the
//! original, and a `D` is the best cheap evidence that a comparison exists.
//! `E` is a weaker, upper bound: a function the
//! original ran as the callee of another does not mean the port's callee
//! was compared on its own (it was compared inside the caller's result).
//! `E` lines need `FFX_ORACLE_COVERAGE_ENTRY=<file>`, a list of function
//! start addresses (hex, one per line, `#` comments): a block hook over
//! the image checks each executed block against that list, which costs
//! emulation speed, so the list is the ported functions only.
//!
//! Cost: with `FFX_ORACLE_COVERAGE` unset, [`record_call`] is one load of
//! a cached `None` and no hook is installed. Lines go out through one
//! `write` in append mode each, so test binaries running in parallel and
//! tests killed by a time limit leave whole lines.

use std::collections::HashSet;
use std::io::Write;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

/// The `ffx.sym` address of the image's preferred base.
const PREFERRED_BASE: u32 = 0x0040_0000;

/// What a line says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// A test called the address.
    Direct,
    /// The harvest host called the address for a port under test
    /// (`OracleHost`).
    Callback,
    /// The original's code entered the function.
    Entered,
}

impl Kind {
    fn tag(self) -> char {
        match self {
            Self::Direct => 'D',
            Self::Callback => 'C',
            Self::Entered => 'E',
        }
    }
}

/// The run's coverage state.
pub struct Coverage {
    out: PathBuf,
    bin: String,
    seen: Mutex<HashSet<(Kind, u32, &'static str, u32)>>,
    entry: Option<Arc<HashSet<u32>>>,
}

/// The state, once the variables were read (`None`: off).
#[must_use]
pub fn get() -> Option<&'static Coverage> {
    static C: OnceLock<Option<Coverage>> = OnceLock::new();
    C.get_or_init(|| {
        let out = std::env::var_os("FFX_ORACLE_COVERAGE").filter(|v| !v.is_empty())?;
        let bin = std::env::current_exe()
            .ok()
            .and_then(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "?".into());
        let entry = std::env::var_os("FFX_ORACLE_COVERAGE_ENTRY")
            .filter(|v| !v.is_empty())
            .and_then(|p| std::fs::read_to_string(p).ok())
            .map(|t| Arc::new(parse_addresses(&t)));
        Some(Coverage {
            out: out.into(),
            bin,
            seen: Mutex::new(HashSet::new()),
            entry,
        })
    })
    .as_ref()
}

/// The addresses of a list: hex numbers (`0x` optional), one per line,
/// `#` starting a comment; lines that do not read are skipped.
#[must_use]
pub fn parse_addresses(text: &str) -> HashSet<u32> {
    text.lines()
        .filter_map(|l| {
            let t = l.split('#').next()?.split_whitespace().next()?;
            u32::from_str_radix(t.strip_prefix("0x").unwrap_or(t), 16).ok()
        })
        .collect()
}

/// A line of the file.
#[must_use]
pub fn format_line(kind: Kind, bin: &str, sym: u32, file: &str, line: u32) -> String {
    let at = if line == 0 {
        "-".to_string()
    } else {
        format!("{file}:{line}")
    };
    format!("{}\t{bin}\t{sym:#010x}\t{at}\n", kind.tag())
}

/// An address of the running image as the `ffx.sym` address.
#[must_use]
pub fn sym(addr: u32, image_base: u32) -> u32 {
    addr.wrapping_sub(image_base).wrapping_add(PREFERRED_BASE)
}

impl Coverage {
    /// Notes `sym` once per process, kind and call site (`line` 0: none).
    pub fn record(&self, kind: Kind, sym: u32, file: &'static str, line: u32) {
        let Ok(mut seen) = self.seen.lock() else {
            return;
        };
        if !seen.insert((kind, sym, file, line)) {
            return;
        }
        drop(seen);
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.out)
        {
            let _ = f.write_all(format_line(kind, &self.bin, sym, file, line).as_bytes());
        }
    }

    /// The function starts to watch while running ([`Kind::Entered`]).
    #[must_use]
    pub fn entry(&self) -> Option<Arc<HashSet<u32>>> {
        self.entry.clone()
    }
}

/// `kind` called `addr` (rebased, as [`crate::Oracle::call`] takes it) on
/// an image loaded at `image_base`, from `at`.
pub fn record_call(
    kind: Kind,
    addr: u32,
    image_base: u32,
    at: &'static std::panic::Location<'static>,
) {
    if let Some(c) = get() {
        c.record(kind, sym(addr, image_base), at.file(), at.line());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_parse_with_comments_and_noise() {
        let t = "0x0079a0c0 MsCheckRange\n# a comment\n  00401000\n\nnot hex\n0x00500000 # tail\n";
        let s = parse_addresses(t);
        assert_eq!(s.len(), 3);
        assert!(s.contains(&0x0079_a0c0) && s.contains(&0x0040_1000) && s.contains(&0x0050_0000));
    }

    #[test]
    fn lines_have_a_tag_the_binary_and_the_address() {
        assert_eq!(
            format_line(Kind::Direct, "battle", 0x0079_a0c0, "tests/battle.rs", 12),
            "D\tbattle\t0x0079a0c0\ttests/battle.rs:12\n"
        );
        assert_eq!(
            format_line(Kind::Entered, "m5", 0x0040_1000, "", 0),
            "E\tm5\t0x00401000\t-\n"
        );
        assert_eq!(
            format_line(Kind::Callback, "m5", 0x0040_1000, "src/harvest.rs", 608),
            "C\tm5\t0x00401000\tsrc/harvest.rs:608\n"
        );
    }

    #[test]
    fn a_relocated_image_maps_back_to_symbol_addresses() {
        assert_eq!(sym(0x0040_1000, 0x0040_0000), 0x0040_1000);
        assert_eq!(sym(0x1030_1000, 0x1030_0000), 0x0040_1000);
    }

    #[test]
    fn each_address_is_written_once_per_kind_and_call_site() {
        let dir = std::env::temp_dir().join(format!("ffx-oracle-cov-{}", std::process::id()));
        let _ = std::fs::remove_file(&dir);
        let c = Coverage {
            out: dir.clone(),
            bin: "t".into(),
            seen: Mutex::new(HashSet::new()),
            entry: None,
        };
        c.record(Kind::Direct, 0x0040_1000, "a.rs", 1);
        c.record(Kind::Direct, 0x0040_1000, "a.rs", 1);
        c.record(Kind::Direct, 0x0040_1000, "a.rs", 2);
        c.record(Kind::Entered, 0x0040_1000, "", 0);
        c.record(Kind::Direct, 0x0040_2000, "a.rs", 1);
        let text = std::fs::read_to_string(&dir).expect("written");
        let _ = std::fs::remove_file(&dir);
        assert_eq!(
            text,
            "D\tt\t0x00401000\ta.rs:1\nD\tt\t0x00401000\ta.rs:2\nE\tt\t0x00401000\t-\nD\tt\t0x00402000\ta.rs:1\n"
        );
    }
}
