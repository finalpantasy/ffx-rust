//! The run's log: accesses outside the arena's regions, counted and the
//! first few kept (a port that reads past a mapping gets zeros, as
//! [`crate::arena::ArenaMem`] promises, and the report names it).

use std::sync::Mutex;

/// A bad access: address, length, whether a write.
pub type Access = (u32, usize, bool);

/// The count and the first bad accesses.
static BAD: Mutex<(u64, Vec<Access>)> = Mutex::new((0, Vec::new()));

/// Records an access outside the mapped regions.
pub fn bad_access(addr: u32, len: usize, write: bool) {
    let first = if let Ok(mut b) = BAD.lock() {
        b.0 += 1;
        let first = b.1.len() < 16;
        if first {
            b.1.push((addr, len, write));
        }
        first
    } else {
        false
    };
    // the first ones as notes too (the harness's `notes`), outside the lock
    if first {
        // the host entries it happened in: the port that made it first
        let syms = crate::report::symbols();
        let inside: Vec<String> = crate::exec::spot::innermost(4)
            .into_iter()
            .map(|(kind, what)| match kind {
                crate::exec::spot::Kind::Import => format!("import {what}"),
                _ => syms.describe(what),
            })
            .collect();
        let inside = if inside.is_empty() {
            String::new()
        } else {
            format!(", in {}", inside.join(" <- "))
        };
        note(&format!(
            "bad access: {} of {len} bytes at {addr:#010x} (outside the arena's regions{inside})",
            if write { "write" } else { "read" }
        ));
        // `FFX_HOST_BAD_ACCESS_TRACE=1`: the Rust stack of each first one
        // on stderr (which port made it)
        if std::env::var_os("FFX_HOST_BAD_ACCESS_TRACE").is_some() {
            eprintln!(
                "bad access at {addr:#010x}:\n{}",
                std::backtrace::Backtrace::force_capture()
            );
        }
    }
}

/// How many bad accesses, and the first ones.
#[must_use]
pub fn bad_accesses() -> (u64, Vec<Access>) {
    BAD.lock().map(|b| b.clone()).unwrap_or_default()
}

/// The count as one line, `bad_accesses: N` (with the first ones when
/// there are any): the report's and the harness's `quit`'s, which
/// `tools/replays/run-all.sh` reads from `ffx-rust.log` (a run with any
/// fails: M5 stage 4's check, docs/harness.md).
#[must_use]
pub fn bad_accesses_line() -> String {
    let (n, first) = bad_accesses();
    if n == 0 {
        return "bad_accesses: 0".into();
    }
    let first: Vec<String> = first
        .iter()
        .map(|&(addr, len, write)| {
            format!(
                "{} {len} at {addr:#010x}",
                if write { "write" } else { "read" }
            )
        })
        .collect();
    format!(
        "bad_accesses: {n} (outside the arena's regions; first: {})",
        first.join(", ")
    )
}

/// Notes of the run (the clock's turns, the libraries' events), for the
/// report: the first [`NOTES`] kept.
static NOTE: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// How many notes are kept.
const NOTES: usize = 400;

/// Adds a note (also to stderr with `FFX_HOST_NOTES=1`).
pub fn note(line: &str) {
    if std::env::var_os("FFX_HOST_NOTES").is_some() {
        eprintln!("{line}");
    }
    keep_recent(line);
    if let Ok(mut n) = NOTE.lock()
        && n.len() < NOTES
    {
        n.push(line.to_owned());
    }
}

/// The last notes, kept in a player's run for the hard-stop report
/// (`crate::hardstop`): the first [`NOTES`] stop there, the last ones are
/// what the report needs.
static RECENT: Mutex<std::collections::VecDeque<String>> =
    Mutex::new(std::collections::VecDeque::new());

fn keep_recent(line: &str) {
    if !crate::hardstop::armed() {
        return;
    }
    if let Ok(mut r) = RECENT.lock() {
        if r.len() >= crate::hardstop::LOG_LINES {
            r.pop_front();
        }
        r.push_back(line.to_owned());
    }
}

/// The last notes of a player's run, oldest first (empty otherwise).
#[must_use]
pub fn recent() -> Vec<String> {
    RECENT
        .lock()
        .map(|r| r.iter().cloned().collect())
        .unwrap_or_default()
}

/// An input note: a note that also reaches stderr without
/// `FFX_HOST_NOTES`, so a player's log tells what the devices did (each
/// caller prints once or a few times).
pub fn note_always(line: &str) {
    if std::env::var_os("FFX_HOST_NOTES").is_none() {
        eprintln!("{line}");
    }
    note(line);
}

/// The hook's log line, as a note: what `crates/ffx-hook` code compiled
/// into this crate (`audio::device`, the hook's `rust_audio_out.rs`) logs.
pub fn log(line: &str) {
    note(line.trim_start());
}

/// The notes so far.
#[must_use]
pub fn notes() -> Vec<String> {
    NOTE.lock().map(|n| n.clone()).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bad_access_line_counts_and_names_the_first() {
        // the counter is process-wide: other tests may have added to it
        let before = bad_accesses().0;
        bad_access(0x7fff_0000, 4, true);
        let line = bad_accesses_line();
        let n: u64 = line
            .strip_prefix("bad_accesses: ")
            .and_then(|r| r.split_whitespace().next())
            .and_then(|n| n.parse().ok())
            .unwrap_or(0);
        assert_eq!(n, before + 1, "{line}");
        if before < 16 {
            assert!(line.contains("write 4 at 0x7fff0000"), "{line}");
        }
    }
}
