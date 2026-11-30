//! A sampling profiler for the headless boot (m5-perf1; docs/host.md,
//! "Speed"): no `perf` on the development machine, so the run samples
//! itself. `FFX_HOST_SAMPLE=<prefix>` turns it on ([`start`]); [`Sampler::finish`]
//! writes two TSV files:
//!
//! - `<prefix>.entries.tsv`: every 1 ms of wall time, each game thread's
//!   host entries ([`crate::exec::spot`]): `self` counts the innermost
//!   entry, `incl` every entry on the chain once. Where the threads are,
//!   waiting or not, by port, import and trap.
//! - `<prefix>.pc.tsv` (Linux): every 1 ms of CPU time (`ITIMER_PROF`),
//!   the interrupted instruction's address, as an offset into the object
//!   that holds it (`tools/host-profile.py` names them with `nm`). Where
//!   the CPU goes, function by function, the executor's own code included.
//!   `FFX_HOST_SAMPLE_MAIN=1` keeps only the main thread's samples (the
//!   thread that started the sampler), the one the frame rate waits on;
//!   `FFX_HOST_SAMPLE_THREAD=<id>` one game thread's ([`thread_started`]).
//!
//! With the sampler on, every game thread notes its CPU time as it ends
//! (`sample: thread ... used ... s of CPU`).
//!
//! Under the harness (`ffx-rust` with `FFX_HARNESS`) the program starts
//! the sampler at the boot ([`start_global`]); the harness's `sample
//! reset` starts the window over (the counts, and each thread's CPU time
//! from there), `sample stop <name>` writes the files under `<prefix>.<name>`
//! and starts a new window (`quit` writes `<prefix>`), with a
//! `<prefix>.cpu.tsv` of each host thread's CPU time over the window, with
//! the updates and flips it saw: the time an update and a flip cost,
//! without the limiter's waits.
//!
//! A development aid only: nothing samples unless the variable is set.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::exec::Shared;
use crate::exec::spot::Kind;

/// Host-entry samples: (kind, what) -> (self, inclusive).
type Counts = HashMap<(u8, u32), (u64, u64)>;

/// The sampler [`start_global`] started.
static RUNNING: std::sync::Mutex<Option<Sampler>> = std::sync::Mutex::new(None);
/// The host-entry counts so far (the loop's, readable at any time).
static ENTRY_COUNTS: std::sync::Mutex<Option<Counts>> = std::sync::Mutex::new(None);
/// At the window's start: each host thread's CPU time, the updates, the
/// flips and the wall time.
static WINDOW: std::sync::Mutex<Option<Window>> = std::sync::Mutex::new(None);

#[derive(Debug)]
struct Window {
    cpu: HashMap<u32, (String, Duration)>,
    updates: u32,
    flips: u32,
    at: std::time::Instant,
}

impl Window {
    fn now(shared: &Shared) -> Self {
        Self {
            cpu: threads_cpu(),
            updates: shared.clock.frame(),
            flips: shared.clock.flips(),
            at: std::time::Instant::now(),
        }
    }
}

/// Each host thread's name and CPU time (user + system), from
/// `/proc/self/task` (Linux; empty elsewhere).
fn threads_cpu() -> HashMap<u32, (String, Duration)> {
    let mut out = HashMap::new();
    #[cfg(all(windows, target_arch = "x86_64"))]
    for (game, t) in pc::threads_cpu() {
        out.insert(game, (format!("game thread {game:#x}"), t));
    }
    let Ok(dir) = std::fs::read_dir("/proc/self/task") else {
        return out;
    };
    for t in dir.flatten() {
        let Some(tid) = t.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(stat) = std::fs::read_to_string(t.path().join("stat")) else {
            continue;
        };
        // `pid (comm) state ...`: utime and stime are fields 14 and 15
        let Some((head, rest)) = stat.rsplit_once(')') else {
            continue;
        };
        let comm = head.split_once('(').map_or("", |(_, c)| c).to_string();
        let f: Vec<&str> = rest.split_whitespace().collect();
        let ticks = |i: usize| f.get(i).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0);
        // fields after the comm start at 3 (state): utime 14 -> index 11
        let ticks = ticks(11) + ticks(12);
        out.insert(tid, (comm, Duration::from_millis(ticks * 10)));
    }
    out
}

/// [`start`], kept until [`finish_global`] (`ffx-rust` under the
/// harness, whose `quit` ends the process); the window starts now.
pub fn start_global(shared: &Arc<Shared>) {
    if let Some(s) = start(shared)
        && let Ok(mut r) = RUNNING.lock()
    {
        *r = Some(s);
        if let Ok(mut w) = WINDOW.lock() {
            *w = Some(Window::now(shared));
        }
    }
}

/// The harness's `sample reset`: the counts start over, and the window.
pub fn reset(shared: &Shared) -> bool {
    if RUNNING.lock().map_or(true, |r| r.is_none()) {
        return false;
    }
    if let Ok(mut c) = ENTRY_COUNTS.lock() {
        *c = None;
    }
    pc::reset();
    if let Ok(mut w) = WINDOW.lock() {
        *w = Some(Window::now(shared));
    }
    true
}

/// The harness's `sample stop [name]`: the window's files under
/// `<prefix>.<name>` (the window's CPU times too), then a new window.
/// False when no sampler runs.
pub fn stop_window(shared: &Shared, name: &str) -> bool {
    let prefix = match RUNNING.lock() {
        Ok(r) => match r.as_ref() {
            Some(s) => format!("{}.{name}", s.prefix),
            None => return false,
        },
        Err(_) => return false,
    };
    write_window(shared, &prefix);
    write_files(shared, &prefix);
    reset(shared)
}

/// `quit`: [`Sampler::finish`] of the sampler [`start_global`] started,
/// with the window's CPU times. False when none runs.
pub fn finish_global(shared: &Shared) -> bool {
    let Some(s) = RUNNING.lock().ok().and_then(|mut r| r.take()) else {
        return false;
    };
    write_window(shared, &s.prefix);
    s.finish(shared);
    true
}

/// `<prefix>.cpu.tsv`: each host thread's CPU time since the window
/// started, per update and per flip.
fn write_window(shared: &Shared, prefix: &str) {
    if let Some(w) = WINDOW.lock().ok().and_then(|mut w| w.take()) {
        let end = Window::now(shared);
        let updates = end.updates.saturating_sub(w.updates);
        let flips = end.flips.saturating_sub(w.flips);
        let wall = end.at.duration_since(w.at).as_secs_f64();
        let mut rows: Vec<(u32, String, f64)> = end
            .cpu
            .iter()
            .map(|(tid, (name, t))| {
                let before = w.cpu.get(tid).map_or(Duration::ZERO, |b| b.1);
                (*tid, name.clone(), t.saturating_sub(before).as_secs_f64())
            })
            .filter(|r| r.2 > 0.0)
            .collect();
        rows.sort_by(|a, b| b.2.total_cmp(&a.2));
        let per = |n: u32, t: f64| {
            if n == 0 {
                0.0
            } else {
                1000.0 * t / f64::from(n)
            }
        };
        let mut out = format!(
            "# window: {updates} updates, {flips} flips in {wall:.3} s of wall time ({:.2} updates/s)\n# tid\tname\tcpu s\tms per update\tms per flip\n",
            if wall > 0.0 {
                f64::from(updates) / wall
            } else {
                0.0
            }
        );
        for (tid, name, t) in rows {
            let _ = writeln!(
                out,
                "{tid}\t{name}\t{t:.3}\t{:.2}\t{:.2}",
                per(updates, t),
                per(flips, t)
            );
        }
        eprint!("{out}");
        let _ = std::fs::write(format!("{prefix}.cpu.tsv"), out);
    }
}

/// `<prefix>.entries.tsv` and `<prefix>.pc.tsv` from the counts so far.
fn write_files(shared: &Shared, prefix: &str) {
    let counts = ENTRY_COUNTS
        .lock()
        .ok()
        .and_then(|c| c.clone())
        .unwrap_or_default();
    let mut rows: Vec<_> = counts.into_iter().collect();
    rows.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(b.1.1.cmp(&a.1.1)));
    let mut out = String::from("# kind\twhat\tname\tself\tincl\n");
    for ((k, what), (own, incl)) in rows {
        let (kind, name) = match k {
            1 => ("port", shared.port_name(what).unwrap_or("").to_string()),
            2 => (
                "import",
                shared.import_name(what as usize).unwrap_or("").to_string(),
            ),
            3 => ("trap", String::new()),
            _ => ("none", format!("thread {what:#x} outside host entries")),
        };
        let _ = writeln!(out, "{kind}\t{what:#010x}\t{name}\t{own}\t{incl}");
    }
    let _ = std::fs::write(format!("{prefix}.entries.tsv"), out);
    if let Some(pcs) = pc::report() {
        // Linux: instruction addresses; Windows: whole stacks
        let name = if cfg!(windows) { "stacks" } else { "pc" };
        let roles = format!(
            "# main {:#x} render {:#x}\n",
            crate::exec::MAIN_THREAD,
            shared.clock.render_thread()
        );
        let _ = std::fs::write(format!("{prefix}.{name}.tsv"), roles + &pcs);
    }
}

/// A running sampler ([`start`]).
#[derive(Debug)]
pub struct Sampler {
    prefix: String,
    done: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// Starts sampling when `FFX_HOST_SAMPLE` is set.
#[must_use]
pub fn start(shared: &Arc<Shared>) -> Option<Sampler> {
    let prefix = std::env::var("FFX_HOST_SAMPLE").ok()?;
    let done = Arc::new(AtomicBool::new(false));
    let weak = Arc::downgrade(shared);
    let stop = Arc::clone(&done);
    let thread = std::thread::Builder::new()
        .name("ffx-sample".into())
        .spawn(move || entries(&weak, &stop))
        .ok();
    pc::start();
    Some(Sampler {
        prefix,
        done,
        thread,
    })
}

/// The calling thread's CPU time so far, when sampling (Linux): the
/// game threads note theirs as they end, the main thread at
/// [`Sampler::finish`].
#[must_use]
pub fn thread_cpu() -> Option<Duration> {
    std::env::var_os("FFX_HOST_SAMPLE")?;
    pc::thread_cpu()
}

/// A game thread starts on this host thread: with
/// `FFX_HOST_SAMPLE_THREAD=<id>` (hex, `0x1014`) the CPU sampler keeps only
/// that thread's samples.
pub fn thread_started(id: u32) {
    #[cfg(all(windows, target_arch = "x86_64"))]
    if std::env::var_os("FFX_HOST_SAMPLE").is_some() {
        pc::register(id);
    }
    let Ok(want) = std::env::var("FFX_HOST_SAMPLE_THREAD") else {
        return;
    };
    if u32::from_str_radix(want.trim_start_matches("0x"), 16) == Ok(id) {
        pc::only_this_thread();
    }
}

/// The host-entry sampler's loop: (kind, what) -> (self, inclusive).
fn entries(shared: &std::sync::Weak<Shared>, done: &AtomicBool) {
    // the threads the CPU sampler keeps (all, the main one, or one)
    let only: Option<u32> = if std::env::var("FFX_HOST_SAMPLE_MAIN").is_ok_and(|v| v == "1") {
        Some(crate::exec::MAIN_THREAD)
    } else {
        std::env::var("FFX_HOST_SAMPLE_THREAD")
            .ok()
            .and_then(|v| u32::from_str_radix(v.trim_start_matches("0x"), 16).ok())
    };
    while !done.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(1));
        let Some(s) = shared.upgrade() else { break };
        let spots = s.spots.lock().map(|l| l.clone()).unwrap_or_default();
        drop(s);
        let Ok(mut guard) = ENTRY_COUNTS.lock() else {
            break;
        };
        let counts = guard.get_or_insert_with(Counts::new);
        for spot in spots {
            if only.is_some_and(|id| id != spot.id) {
                continue;
            }
            let (frames, _) = spot.frames();
            let Some(inner) = frames.last() else {
                counts.entry((0, spot.id)).or_default().0 += 1;
                continue;
            };
            counts.entry((kind(inner.kind), inner.what)).or_default().0 += 1;
            let mut seen: Vec<(u8, u32)> = Vec::with_capacity(frames.len());
            for f in &frames {
                let k = (kind(f.kind), f.what);
                if !seen.contains(&k) {
                    seen.push(k);
                    counts.entry(k).or_default().1 += 1;
                }
            }
        }
    }
}

fn kind(k: Kind) -> u8 {
    match k {
        Kind::Port => 1,
        Kind::Import => 2,
        Kind::Trap => 3,
    }
}

impl Sampler {
    /// Stops sampling and writes the files (names from `shared`).
    pub fn finish(mut self, shared: &Shared) {
        if let Some(t) = thread_cpu() {
            eprintln!("sample: main thread used {:.2} s of CPU", t.as_secs_f64());
        }
        self.done.store(true, Ordering::Relaxed);
        pc::stop();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
        write_files(shared, &self.prefix);
    }
}

/// The CPU-time sampler: `SIGPROF` records the interrupted `rip` in a
/// lock-free table.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
mod pc {
    use std::fmt::Write as _;
    use std::sync::atomic::{AtomicU64, Ordering};

    const SLOTS: usize = 1 << 18;
    static KEYS: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];
    static COUNTS: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];
    static LOST: AtomicU64 = AtomicU64::new(0);
    /// Only this thread's samples (`FFX_HOST_SAMPLE_MAIN=1`: the thread
    /// that started the sampler, the game's main thread), else 0: all.
    static ONLY: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(0);
    /// (address, the word at `rsp`) pairs: for a leaf function (libc's
    /// `memcpy`, `memset`) the word is its caller's return address.
    static PAIR_KEYS: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];
    static PAIR_RIP: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];
    static PAIR_RET: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];
    static PAIR_COUNTS: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];

    /// Counts `key` in `keys`/`counts`; the slot, or `None` when full.
    fn count(keys: &[AtomicU64; SLOTS], counts: &[AtomicU64; SLOTS], key: u64) -> Option<usize> {
        #[allow(clippy::cast_possible_truncation)] // a hash
        let mut i = (key.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 46) as usize % SLOTS;
        for _ in 0..64 {
            let k = keys[i].load(Ordering::Relaxed);
            if k == key
                || (k == 0
                    && keys[i]
                        .compare_exchange(0, key, Ordering::Relaxed, Ordering::Relaxed)
                        .map_or_else(|now| now == key, |_| true))
            {
                counts[i].fetch_add(1, Ordering::Relaxed);
                return Some(i);
            }
            i = (i + 1) % SLOTS;
        }
        None
    }

    extern "C" fn on_prof(_: i32, _: *mut libc::siginfo_t, ctx: *mut libc::c_void) {
        // SAFETY: the kernel hands a SA_SIGINFO handler its ucontext; the
        // interrupted thread's `rsp` points into its (mapped) stack.
        #[allow(clippy::cast_sign_loss)] // a register's bits
        let (rip, ret) = unsafe {
            let uc = ctx.cast::<libc::ucontext_t>();
            let g = &(*uc).uc_mcontext.gregs;
            let rsp = g[libc::REG_RSP as usize] as u64;
            let ret = if rsp == 0 {
                0
            } else {
                (rsp as *const u64).read_volatile()
            };
            (g[libc::REG_RIP as usize] as u64, ret)
        };
        if rip == 0 {
            return;
        }
        let only = ONLY.load(Ordering::Relaxed);
        // SAFETY: gettid is async-signal-safe.
        if only != 0 && unsafe { libc::syscall(libc::SYS_gettid) } != only {
            return;
        }
        if count(&KEYS, &COUNTS, rip).is_none() {
            LOST.fetch_add(1, Ordering::Relaxed);
        }
        let pair = (rip ^ ret.rotate_left(29)).max(1);
        if let Some(i) = count(&PAIR_KEYS, &PAIR_COUNTS, pair) {
            PAIR_RIP[i].store(rip, Ordering::Relaxed);
            PAIR_RET[i].store(ret, Ordering::Relaxed);
        }
    }

    fn timer(us: i64) {
        let t = libc::itimerval {
            it_interval: libc::timeval {
                tv_sec: 0,
                tv_usec: us,
            },
            it_value: libc::timeval {
                tv_sec: 0,
                tv_usec: us,
            },
        };
        // SAFETY: plain system calls.
        unsafe {
            libc::setitimer(libc::ITIMER_PROF, &raw const t, std::ptr::null_mut());
        }
    }

    pub(super) fn start() {
        if std::env::var("FFX_HOST_SAMPLE_MAIN").is_ok_and(|v| v == "1") {
            only_this_thread();
        }
        // SAFETY: installs a handler that only touches atomics.
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = on_prof as *const () as usize;
            sa.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
            libc::sigemptyset(&raw mut sa.sa_mask);
            libc::sigaction(libc::SIGPROF, &raw const sa, std::ptr::null_mut());
        }
        timer(1000);
    }

    pub(super) fn stop() {
        timer(0);
    }

    /// The counts start over (a sample racing the reset may survive).
    pub(super) fn reset() {
        for t in [&KEYS, &COUNTS, &PAIR_KEYS, &PAIR_COUNTS] {
            for a in t {
                a.store(0, Ordering::Relaxed);
            }
        }
        LOST.store(0, Ordering::Relaxed);
    }

    pub(super) fn only_this_thread() {
        // SAFETY: a plain system call.
        ONLY.store(
            unsafe { libc::syscall(libc::SYS_gettid) },
            Ordering::Relaxed,
        );
    }

    pub(super) fn thread_cpu() -> Option<std::time::Duration> {
        let mut t = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // SAFETY: a plain system call into a local.
        let ok = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &raw mut t) } == 0;
        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)] // 0..1e9 ns
        ok.then(|| std::time::Duration::new(t.tv_sec as u64, t.tv_nsec as u32))
    }

    /// The object holding `addr`, the offset into it and the nearest
    /// exported symbol.
    fn place(addr: u64) -> (String, u64, String) {
        let text = |p: *const libc::c_char| {
            if p.is_null() {
                String::new()
            } else {
                // SAFETY: dladdr hands NUL-terminated names.
                unsafe { std::ffi::CStr::from_ptr(p) }
                    .to_string_lossy()
                    .into_owned()
            }
        };
        // SAFETY: dladdr only reads the loader's tables.
        unsafe {
            let mut info: libc::Dl_info = std::mem::zeroed();
            if libc::dladdr(addr as *const libc::c_void, &raw mut info) == 0 {
                (String::from("?"), addr, String::new())
            } else {
                (
                    text(info.dli_fname),
                    addr - info.dli_fbase as u64,
                    text(info.dli_sname),
                )
            }
        }
    }

    /// `object\toffset\tsymbol\tcount` rows, most samples first; then,
    /// after a `# pairs` line, `object\toffset\tsymbol\tret object\tret
    /// offset\tcount` rows.
    #[allow(clippy::unnecessary_wraps)] // None off Linux
    pub(super) fn report() -> Option<String> {
        let mut rows: Vec<(u64, u64)> = (0..SLOTS)
            .filter_map(|i| {
                let k = KEYS[i].load(Ordering::Relaxed);
                (k != 0).then(|| (k, COUNTS[i].load(Ordering::Relaxed)))
            })
            .collect();
        rows.sort_by_key(|r| std::cmp::Reverse(r.1));
        let mut out = format!(
            "# object\toffset\tsymbol\tcount (lost {})\n",
            LOST.load(Ordering::Relaxed)
        );
        for (rip, n) in rows {
            let (obj, off, sym) = place(rip);
            let _ = writeln!(out, "{obj}\t{off:#x}\t{sym}\t{n}");
        }
        let mut pairs: Vec<(u64, u64, u64)> = (0..SLOTS)
            .filter(|&i| PAIR_KEYS[i].load(Ordering::Relaxed) != 0)
            .map(|i| {
                (
                    PAIR_RIP[i].load(Ordering::Relaxed),
                    PAIR_RET[i].load(Ordering::Relaxed),
                    PAIR_COUNTS[i].load(Ordering::Relaxed),
                )
            })
            .collect();
        pairs.sort_by_key(|r| std::cmp::Reverse(r.2));
        out.push_str("# pairs\n");
        for (rip, ret, n) in pairs.into_iter().take(20_000) {
            let (obj, off, sym) = place(rip);
            let (robj, roff, _) = place(ret);
            let _ = writeln!(out, "{obj}\t{off:#x}\t{sym}\t{robj}\t{roff:#x}\t{n}");
        }
        Some(out)
    }
}

/// The stack sampler on Windows: every `FFX_HOST_SAMPLE_US` microseconds
/// of wall time (default 1000) each game thread is suspended, its stack
/// walked from the thread's context (`RtlVirtualUnwind`) and resumed.
/// `<prefix>.stacks.tsv` holds one line per sample, weighted by the wall
/// time since the tick before, so the weights of a thread add up to the
/// window: where the wall time goes, waits included, with the callers
/// (`tools/host-stacks.py` names the frames from the PDB and the DLLs'
/// exports).
///
/// While a thread is suspended the sampler only reads its context and
/// copies its stack (256 KB at most, from the stack pointer up) into a
/// buffer it already has; the thread is resumed before the walk, which
/// reads the copy. `RtlLookupFunctionEntry` takes ntdll's function-table
/// lock, and a thread suspended while it holds that lock for writing (a
/// module load, a JIT registering its tables: the mods' .NET runtime)
/// would otherwise hang the process. A development aid only.
#[cfg(all(windows, target_arch = "x86_64"))]
mod pc {
    use std::collections::HashMap;
    use std::fmt::Write as _;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Diagnostics::Debug::{
        CONTEXT, CONTEXT_CONTROL_AMD64, CONTEXT_INTEGER_AMD64, GetThreadContext,
        RtlLookupFunctionEntry, RtlVirtualUnwind, UNW_FLAG_NHANDLER,
    };
    use windows_sys::Win32::System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
        GetModuleFileNameW, GetModuleHandleExW,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentThreadId, GetCurrentThreadStackLimits, GetThreadTimes, OpenThread, ResumeThread,
        SuspendThread, THREAD_GET_CONTEXT, THREAD_QUERY_INFORMATION, THREAD_SUSPEND_RESUME,
    };

    /// Frames kept per sample (innermost first).
    const DEPTH: usize = 96;
    /// Bytes of a suspended thread's stack copied for the walk, from its
    /// stack pointer up (a deeper stack's outer frames are not walked).
    const STACK_COPY: usize = 256 * 1024;
    /// Zeroed bytes kept after the copy: an unwind of the last copied
    /// frame reads its saved registers there, not past the buffer.
    const STACK_SLACK: usize = 64 * 1024;

    /// A game thread the sampler walks: its game id, its handle (as an
    /// integer: kept for the process's life) and its stack's bounds.
    #[derive(Debug, Clone, Copy)]
    struct Thread {
        game: u32,
        handle: usize,
        stack: (usize, usize),
    }

    static THREADS: Mutex<Vec<Thread>> = Mutex::new(Vec::new());
    /// The samples: `game id, weight in µs, n, n frames` each.
    static SAMPLES: Mutex<Vec<u64>> = Mutex::new(Vec::new());
    static DONE: AtomicBool = AtomicBool::new(false);
    /// The one game thread to keep (0: all).
    static ONLY: AtomicU32 = AtomicU32::new(0);
    static LOOP: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);

    /// `CONTEXT` wants 16-byte alignment.
    #[repr(C, align(16))]
    struct Aligned(CONTEXT);

    /// Notes the calling thread as game thread `game`.
    pub(super) fn register(game: u32) {
        let (mut low, mut high) = (0usize, 0usize);
        // SAFETY: plain Win32 calls on the calling thread; the out
        // pointers are live locals.
        let handle = unsafe {
            GetCurrentThreadStackLimits(&raw mut low, &raw mut high);
            OpenThread(
                THREAD_SUSPEND_RESUME | THREAD_GET_CONTEXT | THREAD_QUERY_INFORMATION,
                0,
                GetCurrentThreadId(),
            )
        };
        if handle.is_null() {
            return;
        }
        if let Ok(mut t) = THREADS.lock() {
            t.push(Thread {
                game,
                handle: handle as usize,
                stack: (low, high),
            });
        }
    }

    pub(super) fn start() {
        register(crate::exec::MAIN_THREAD);
        if std::env::var("FFX_HOST_SAMPLE_MAIN").is_ok_and(|v| v == "1") {
            ONLY.store(crate::exec::MAIN_THREAD, Ordering::Relaxed);
        } else if let Some(id) = std::env::var("FFX_HOST_SAMPLE_THREAD")
            .ok()
            .and_then(|v| u32::from_str_radix(v.trim_start_matches("0x"), 16).ok())
        {
            ONLY.store(id, Ordering::Relaxed);
        }
        let period = std::env::var("FFX_HOST_SAMPLE_US")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .map_or(1000, |us| us.clamp(100, 1_000_000));
        DONE.store(false, Ordering::Relaxed);
        let spawned = std::thread::Builder::new()
            .name("ffx-stack-sample".into())
            .spawn(move || run(Duration::from_micros(period)));
        if let (Ok(h), Ok(mut l)) = (spawned, LOOP.lock()) {
            *l = Some(h);
        }
    }

    pub(super) fn stop() {
        DONE.store(true, Ordering::Relaxed);
        if let Some(h) = LOOP.lock().ok().and_then(|mut l| l.take()) {
            let _ = h.join();
        }
    }

    pub(super) fn reset() {
        if let Ok(mut s) = SAMPLES.lock() {
            s.clear();
        }
    }

    pub(super) fn only_this_thread() {}

    fn run(period: Duration) {
        let mut ctx = Box::new(Aligned(
            // SAFETY: `CONTEXT` is plain data; all zeros is a valid value.
            unsafe { std::mem::zeroed() },
        ));
        let mut frames = [0u64; DEPTH];
        let mut copy = vec![0u8; STACK_COPY + STACK_SLACK];
        let mut threads: Vec<Thread> = Vec::new();
        let mut tick: Vec<u64> = Vec::new();
        let mut last = Instant::now();
        while !DONE.load(Ordering::Relaxed) {
            std::thread::sleep(period);
            let now = Instant::now();
            let weight = u64::try_from(now.duration_since(last).as_micros()).unwrap_or(u64::MAX);
            last = now;
            threads.clear();
            if let Ok(t) = THREADS.lock() {
                threads.extend_from_slice(&t);
            }
            let only = ONLY.load(Ordering::Relaxed);
            tick.clear();
            tick.reserve(threads.len() * (DEPTH + 3));
            for t in &threads {
                if only != 0 && t.game != only {
                    continue;
                }
                let handle = t.handle as *mut std::ffi::c_void;
                // SAFETY: the handle is ours and stays open. Between the
                // suspend and the resume this thread only reads the
                // context and copies the stack into `copy` (allocated
                // before): it takes no lock and calls nothing that does,
                // so it cannot wait on something the suspended thread
                // holds. The unwind tables are read after the resume:
                // `RtlLookupFunctionEntry` takes ntdll's function-table
                // lock, which a thread suspended while it registers a
                // JIT's tables (the mods' .NET runtime) would hold for
                // good. The copied range is inside the thread's stack.
                let (got, len) = unsafe {
                    if SuspendThread(handle) == u32::MAX {
                        continue;
                    }
                    ctx.0.ContextFlags = CONTEXT_CONTROL_AMD64 | CONTEXT_INTEGER_AMD64;
                    let got = GetThreadContext(handle, &raw mut ctx.0) != 0;
                    let mut len = 0;
                    if got {
                        #[allow(clippy::cast_possible_truncation)] // 64-bit target
                        let sp = ctx.0.Rsp as usize;
                        if sp >= t.stack.0 && sp < t.stack.1 && sp.is_multiple_of(8) {
                            len = (t.stack.1 - sp).min(STACK_COPY);
                            std::ptr::copy_nonoverlapping(sp as *const u8, copy.as_mut_ptr(), len);
                        }
                    }
                    ResumeThread(handle);
                    (got, len)
                };
                if !got {
                    continue;
                }
                // what an earlier, longer copy left after this one
                copy[len..len + 256].fill(0);
                // SAFETY: `copy` holds the `len` bytes the thread's stack
                // had from `ctx`'s stack pointer up, and the slack after.
                let n = unsafe { walk(&mut ctx.0, &copy, len, &mut frames) };
                if n == 0 {
                    continue;
                }
                tick.extend_from_slice(&[u64::from(t.game), weight, n as u64]);
                tick.extend_from_slice(&frames[..n]);
            }
            if let Ok(mut s) = SAMPLES.lock() {
                s.extend_from_slice(&tick);
            }
        }
    }

    /// Moves the registers that point into the sampled stack (`len`
    /// bytes from `from`) to the same place in its copy at `to`: the
    /// stack pointer and the registers a frame may keep its frame
    /// pointer in or have saved one from.
    fn rebase(ctx: &mut CONTEXT, from: u64, to: u64, len: u64) {
        for r in [
            &mut ctx.Rsp,
            &mut ctx.Rbp,
            &mut ctx.Rbx,
            &mut ctx.Rsi,
            &mut ctx.Rdi,
            &mut ctx.R12,
            &mut ctx.R13,
            &mut ctx.R14,
            &mut ctx.R15,
        ] {
            if *r >= from && *r - from <= len {
                *r = *r - from + to;
            }
        }
    }

    /// The return addresses of the thread whose context was `ctx` when
    /// `copy[..len]` was copied from its stack pointer up, innermost
    /// first. The walk reads the copy only, so the thread runs meanwhile.
    ///
    /// # Safety
    /// `copy` is at least [`STACK_SLACK`] bytes longer than `len`.
    unsafe fn walk(
        ctx: &mut CONTEXT,
        copy: &[u8],
        len: usize,
        out: &mut [u64; DEPTH],
    ) -> usize {
        let (from, to, len) = (ctx.Rsp, copy.as_ptr() as u64, len as u64);
        rebase(ctx, from, to, len);
        let mut n = 0;
        while n < DEPTH {
            let pc = ctx.Rip;
            if pc < 0x1_0000 {
                break;
            }
            out[n] = pc;
            n += 1;
            let sp = ctx.Rsp;
            if sp < to || sp + 8 > to + len || !sp.is_multiple_of(8) {
                break;
            }
            let mut base = 0u64;
            // SAFETY: looks `pc` up in the modules' and the JIT's tables.
            let entry = unsafe { RtlLookupFunctionEntry(pc, &raw mut base, std::ptr::null_mut()) };
            if entry.is_null() {
                // a leaf: the return address is on top of the stack
                // SAFETY: `sp` is inside the copy (checked above).
                ctx.Rip = unsafe { (sp as *const u64).read_unaligned() };
                ctx.Rsp += 8;
            } else {
                let mut data = std::ptr::null_mut();
                let mut frame = 0u64;
                // SAFETY: the entry belongs to `pc`, the context is the
                // frame's, and the stack it reads is the copy (checked
                // above, with the slack after it for the last frame).
                unsafe {
                    RtlVirtualUnwind(
                        UNW_FLAG_NHANDLER,
                        base,
                        pc,
                        entry,
                        ctx,
                        &raw mut data,
                        &raw mut frame,
                        std::ptr::null_mut(),
                    );
                }
                // a frame pointer the frame had saved points into the
                // thread's own stack again
                rebase(ctx, from, to, len);
            }
        }
        n
    }

    /// The module holding `addr`: its base and path.
    fn module(addr: u64) -> Option<(u64, String)> {
        let mut h = std::ptr::null_mut();
        // SAFETY: asks for the module at an address without touching its
        // reference count; `h` and `name` are live locals.
        unsafe {
            if GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                addr as *const u16,
                &raw mut h,
            ) == 0
                || h.is_null()
            {
                return None;
            }
            let mut name = [0u16; 520];
            let n = GetModuleFileNameW(h, name.as_mut_ptr(), 520) as usize;
            Some((h as u64, String::from_utf16_lossy(&name[..n.min(520)])))
        }
    }

    /// `<prefix>.stacks.tsv`: `m index base path` for each module, then
    /// `s thread µs frame...` for each sample (innermost first; a frame
    /// is `module+offset` in hex, or `?address` outside the modules: JIT
    /// code).
    pub(super) fn report() -> Option<String> {
        let samples = SAMPLES.lock().ok()?.clone();
        if samples.is_empty() {
            return None;
        }
        let mut blocks: HashMap<u64, Option<usize>> = HashMap::new();
        let mut modules: Vec<(u64, String)> = Vec::new();
        let mut body = String::new();
        let mut i = 0;
        while i + 3 <= samples.len() {
            let (game, weight) = (samples[i], samples[i + 1]);
            let n = usize::try_from(samples[i + 2]).unwrap_or(0);
            let Some(frames) = samples.get(i + 3..i + 3 + n) else {
                break;
            };
            i += 3 + n;
            let _ = write!(body, "s\t{game:#x}\t{weight}\t");
            for (k, &pc) in frames.iter().enumerate() {
                // modules are loaded on 64 KB boundaries
                let m = *blocks.entry(pc >> 16).or_insert_with(|| {
                    let (base, path) = module(pc)?;
                    Some(
                        modules
                            .iter()
                            .position(|m| m.0 == base)
                            .unwrap_or_else(|| {
                                modules.push((base, path));
                                modules.len() - 1
                            }),
                    )
                });
                if k > 0 {
                    body.push(' ');
                }
                let _ = match m {
                    Some(m) => write!(body, "{m}+{:x}", pc - modules[m].0),
                    None => write!(body, "?{pc:x}"),
                };
            }
            body.push('\n');
        }
        let mut out = String::from(
            "# m\tindex\tbase\tpath\n# s\tthread\tmicroseconds\tframes, innermost first\n",
        );
        for (i, (base, path)) in modules.iter().enumerate() {
            let _ = writeln!(out, "m\t{i}\t{base:#x}\t{path}");
        }
        out.push_str(&body);
        Some(out)
    }

    pub(super) fn thread_cpu() -> Option<Duration> {
        None
    }

    /// Each registered game thread's CPU time so far (user + kernel).
    pub(super) fn threads_cpu() -> Vec<(u32, Duration)> {
        let threads = THREADS.lock().map(|t| t.clone()).unwrap_or_default();
        let zero = FILETIME {
            dwLowDateTime: 0,
            dwHighDateTime: 0,
        };
        threads
            .iter()
            .filter_map(|t| {
                let (mut c, mut e, mut k, mut u) = (zero, zero, zero, zero);
                // SAFETY: our own handle; the out pointers are live locals.
                let ok = unsafe {
                    GetThreadTimes(
                        t.handle as *mut std::ffi::c_void,
                        &raw mut c,
                        &raw mut e,
                        &raw mut k,
                        &raw mut u,
                    )
                };
                let ticks =
                    |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
                // 100 ns units
                (ok != 0).then(|| (t.game, Duration::from_nanos((ticks(k) + ticks(u)) * 100)))
            })
            .collect()
    }
}

/// No CPU-time sampler elsewhere.
#[cfg(not(any(
    all(target_os = "linux", target_arch = "x86_64"),
    all(windows, target_arch = "x86_64")
)))]
mod pc {
    pub(super) fn start() {}
    pub(super) fn stop() {}
    pub(super) fn reset() {}
    pub(super) fn only_this_thread() {}
    pub(super) fn report() -> Option<String> {
        None
    }
    pub(super) fn thread_cpu() -> Option<std::time::Duration> {
        None
    }
}
