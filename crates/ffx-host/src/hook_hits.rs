//! Play coverage: which ported functions the game enters, and how often
//! (`FFX_HOST_HOOK_HITS=<file>`, docs/porting.md "Coverage").
//!
//! The function table ([`crate::table`]) numbers every port. With the
//! variable set, `Table::port_ids` also makes one process-wide array of
//! atomic counters, one per number, and every [`PortHits`](crate::table::PortHits)
//! (each thread's executor has its own) adds to it next to its own plain
//! count. The array is written to `<file>` as `address<TAB>name<TAB>calls`
//! lines (ports with at least one entry, sorted by address) every
//! two seconds while it changes, by [`flush`] when the harness `quit`s or
//! the program ends, and before a platform's `process::exit`, so a run killed by
//! its time budget leaves the counts of its last two seconds.
//!
//! Cost: with the variable unset no array exists, and the count in
//! `PortHits::hit` is one test of an `Option` that is `None`. Set, it is
//! one relaxed `fetch_add` per port entry, on a counter shared by all
//! threads.
//!
//! What it counts: entries through the table, that is, calls the game's
//! code (Unicorn or Rust) made to the original's address. A port that
//! another port calls as Rust, without the address, is not counted
//! (the same limit as `FFX_HOOK_HITS` in the hook, docs/harness.md).

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// The environment variable that turns the counting on.
pub const ENV: &str = "FFX_HOST_HOOK_HITS";

/// The process-wide counts, by the table's dense number.
pub type Live = Arc<[AtomicU64]>;

/// The counters and what to call them.
struct Registry {
    live: Live,
    addrs: Vec<u32>,
    names: Vec<&'static str>,
    out: PathBuf,
}

static REGISTRY: OnceLock<Registry> = OnceLock::new();

/// Where the counts go: the `FFX_HOST_HOOK_HITS` file (empty: off; `1`:
/// `ffx-rust.hits.tsv` in the current folder, as `FFX_HOST_PROFILE=1` does
/// for the profile, so replays running side by side each have their own).
#[must_use]
pub fn path() -> Option<&'static Path> {
    static PATH: OnceLock<Option<PathBuf>> = OnceLock::new();
    PATH.get_or_init(|| from_env(std::env::var_os(ENV)?.to_str()?))
        .as_deref()
}

fn from_env(v: &str) -> Option<PathBuf> {
    match v {
        "" => None,
        "1" => Some("ffx-rust.hits.tsv".into()),
        p => Some(p.into()),
    }
}

/// Whether the counting is on.
#[must_use]
pub fn enabled() -> bool {
    path().is_some()
}

/// Makes the counters for a table's ports (`addrs` by dense number,
/// `names` alongside) and starts the writer thread. Only the first table
/// of the process registers; a later one (tools, tests) gets none, so its
/// counts stay its own.
#[must_use]
pub fn register(addrs: &[u32], names: &[&'static str]) -> Option<Live> {
    let out = path()?.to_path_buf();
    let live: Live = (0..addrs.len()).map(|_| AtomicU64::new(0)).collect();
    let reg = Registry {
        live: live.clone(),
        addrs: addrs.to_vec(),
        names: names.to_vec(),
        out,
    };
    if REGISTRY.set(reg).is_err() {
        return None;
    }
    let _ = std::thread::Builder::new()
        .name("ffx-host hook hits".into())
        .spawn(|| {
            let mut last = 0u64;
            loop {
                std::thread::sleep(Duration::from_secs(2));
                let Some(r) = REGISTRY.get() else { return };
                let total: u64 = r.live.iter().map(|n| n.load(Ordering::Relaxed)).sum();
                if total != last {
                    last = total;
                    write(r);
                }
            }
        });
    Some(live)
}

/// The file's text: a header, then `address`, `name`, `calls` for each
/// port with a count, sorted by address.
#[must_use]
pub fn render(rows: &[(u32, &str, u64)]) -> String {
    let mut rows: Vec<_> = rows.iter().filter(|r| r.2 != 0).collect();
    rows.sort_unstable_by_key(|r| r.0);
    let mut out = String::from("address\tname\tcalls\n");
    for (addr, name, n) in rows {
        let _ = writeln!(out, "{addr:#010x}\t{name}\t{n}");
    }
    out
}

/// Parses [`render`]'s text back: `(address, name, calls)`; lines that do
/// not read are skipped.
#[must_use]
pub fn parse(text: &str) -> Vec<(u32, String, u64)> {
    text.lines()
        .filter_map(|l| {
            let mut f = l.split('\t');
            let addr = f.next()?.strip_prefix("0x")?;
            let addr = u32::from_str_radix(addr, 16).ok()?;
            let name = f.next()?.to_string();
            let n = f.next()?.parse().ok()?;
            Some((addr, name, n))
        })
        .collect()
}

/// Writes `text` to `out` through a temporary file, so a reader never
/// sees half of it. The writer thread and the exit-time [`flush`] can come
/// here together; the lock keeps them off the same temporary file (without
/// it, one rename takes the file from under the other's).
fn write_file(out: &Path, text: &str) -> std::io::Result<()> {
    static LOCK: Mutex<()> = Mutex::new(());
    let _held = LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let tmp = out.with_extension("part");
    std::fs::write(&tmp, text).and_then(|()| std::fs::rename(&tmp, out))
}

fn write(r: &Registry) {
    let rows: Vec<(u32, &str, u64)> = r
        .addrs
        .iter()
        .zip(&r.names)
        .zip(r.live.iter())
        .map(|((&a, &name), n)| (a, name, n.load(Ordering::Relaxed)))
        .collect();
    if write_file(&r.out, &render(&rows)).is_err() {
        eprintln!("hook-hits: cannot write {}", r.out.display());
    }
}

/// Writes the counts now (a no-op with the variable unset).
pub fn flush() {
    if let Some(r) = REGISTRY.get() {
        write(r);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::table::{Args, Conv, Entry, Port, Ret, Table};

    #[test]
    fn render_lists_only_ports_with_counts_in_address_order() {
        let text = render(&[
            (0x0050_0000, "b", 7),
            (0x0040_0010, "a", 1),
            (0x0060_0000, "z", 0),
        ]);
        assert_eq!(
            text,
            "address\tname\tcalls\n0x00400010\ta\t1\n0x00500000\tb\t7\n"
        );
    }

    #[test]
    fn the_variable_names_a_file_or_one_for_the_default() {
        assert_eq!(from_env(""), None);
        assert_eq!(from_env("1"), Some("ffx-rust.hits.tsv".into()));
        assert_eq!(from_env("out/a.tsv"), Some("out/a.tsv".into()));
    }

    #[test]
    fn parse_reads_what_render_wrote() {
        let rows = [(0x0040_0010, "a", 1), (0x0050_0000, "b", u64::MAX)];
        let back = parse(&render(&rows));
        assert_eq!(
            back,
            vec![
                (0x0040_0010, "a".to_string(), 1),
                (0x0050_0000, "b".to_string(), u64::MAX)
            ]
        );
        assert_eq!(
            parse("address\tname\tcalls\ngarbage\n0xzz\tx\t1\n"),
            Vec::new()
        );
    }

    /// Two writers (the 2-second thread and the exit flush) never fail on
    /// the shared temporary file.
    #[test]
    fn concurrent_writes_to_one_file_all_succeed() {
        let dir = std::env::temp_dir().join(format!("ffx-hook-hits-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let out = dir.join("hits.tsv");
        let text = render(&[(0x0040_0010, "a", 1)]);
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let (out, text) = (out.clone(), text.clone());
                std::thread::spawn(move || (0..200).all(|_| write_file(&out, &text).is_ok()))
            })
            .collect();
        for t in threads {
            assert!(t.join().unwrap(), "a concurrent write failed");
        }
        assert_eq!(std::fs::read_to_string(&out).unwrap(), text);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn nothing(_: &Args) -> Ret {
        Ret::VOID
    }

    /// The live counters follow `PortHits` exactly: `hit` and `enter` count
    /// there, `add` (merging a finished thread's counts in) does not, so
    /// nothing is counted twice.
    #[test]
    fn live_counts_follow_entries_and_not_merges() {
        let mut t = Table::new();
        for a in [0x0040_1000, 0x0040_2000] {
            t.register(
                a,
                Entry {
                    name: "p",
                    conv: Conv::Cdecl,
                    words: 0,
                    port: Port::Routed(nothing),
                },
            );
        }
        let mut ids = t.port_ids();
        let live: Live = (0..2).map(|_| AtomicU64::new(0)).collect();
        Arc::get_mut(&mut ids).expect("sole owner").live = Some(live.clone());
        let mut h = crate::table::PortHits::new(ids);
        h.hit(0, 0x0040_1000);
        h.hit(0, 0x0040_1000);
        h.enter(0x0040_2000);
        h.add(0x0040_2000, 5);
        assert_eq!(live[0].load(Ordering::Relaxed), 2);
        assert_eq!(live[1].load(Ordering::Relaxed), 1);
        assert_eq!(h.get(&0x0040_2000), Some(&6));
        // a clone (a thread's stats merged elsewhere) shares the counters
        let mut c = h.clone();
        c.hit(0, 0x0040_1000);
        assert_eq!(live[0].load(Ordering::Relaxed), 3);
    }

    #[test]
    fn no_live_counters_when_the_mode_is_off() {
        let mut t = Table::new();
        t.register(
            0x0040_1000,
            Entry {
                name: "p",
                conv: Conv::Cdecl,
                words: 0,
                port: Port::Routed(nothing),
            },
        );
        let mut h = crate::table::PortHits::new(t.port_ids());
        h.hit(0, 0x0040_1000);
        assert_eq!(h.get(&0x0040_1000), Some(&1));
    }
}
