//! A hard stop in a player's run: what the player gets when the game ends
//! on an error instead of a quit (docs/player.md, "When the game stops by
//! itself").
//!
//! A hard stop is one of:
//!
//! - [`Kind::Unported`]: emulated code called an `FFX.exe` function that has
//!   no Rust side in a build without Unicorn ([`crate::Error::Unported`]);
//! - [`Kind::Failed`]: the main game thread failed another way (a bad
//!   access, an unstubbed import, a port that panicked);
//! - [`Kind::Panic`]: a Rust panic that left the run's own thread;
//! - [`Kind::Host`]: the host could not start the game or lost a device.
//!
//! Then, in a player's run only ([`arm`]; the harness, `--replay` and every
//! development run keep their behavior exactly: no report, no message box,
//! exit code 0 as before):
//!
//! 1. a crash report is written, `ffx-rust-crash-<UTC time>.txt`, in the
//!    first of these folders that takes it: `FFX_CRASH_REPORT_DIR`, the
//!    folder of the executable, the game folder, the settings folder
//!    beside `GameSetting.ini`, the temporary folder. Version and commit,
//!    graphics back end and size, map id and story value, the unported
//!    function (name, address, callers) or the panic (message, place,
//!    backtrace), the emulated return addresses and the last log notes. It
//!    is meant to be shared: user folders, the user's and the computer's
//!    name are replaced ([`Redactor`]); only the five newest reports stay;
//! 2. a message box says what happened, whether a save was being written
//!    and that the saves on disk are as they were, and where the report is
//!    (the platform's, [`crate::platform::Platform::message_box`]: a
//!    native box on Windows, a line on stderr headless);
//! 3. the process ends with [`EXIT_CODE`].
//!
//! A failed game thread other than the main one ends alone and the run
//! goes on ([`crate::exec::Exec::end`]); it gets a report and no box
//! ([`thread_failed`]).
//!
//! The game's state is not saved: after a failure it may be inconsistent,
//! and a save of it could replace a good one. The saves on disk stay safe
//! by [`crate::files::Files`]: with the `save-atomic-write` fix a save is
//! written to `<name>.tmp` and moved over the old file only at `fclose`,
//! which a hard stop never reaches, so the old file stays whole; the report
//! and the box say when a write was in progress.

use ffx_bridge::Mem as _;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};

/// The exit code of a player's run that ended on a hard stop, a start-up
/// failure included (0 is a quit; outside a player's run 1 is a start-up
/// failure and 101 a panic).
pub const EXIT_CODE: u8 = 3;

/// How many log notes (`log::note` lines) the report keeps.
pub const LOG_LINES: usize = 60;

/// How many reports stay in a folder (the newest).
const KEEP_REPORTS: usize = 5;

/// How many reports of failed game threads one run writes.
const THREAD_REPORTS: u32 = 3;

/// How many panics the hook keeps with their backtrace.
const MAX_PANICS: usize = 4;

/// The report files' name before the time.
const PREFIX: &str = "ffx-rust-crash-";

/// Whether this run is a player's ([`arm`]).
static ARMED: AtomicBool = AtomicBool::new(false);

/// What a run tells the report about itself, set by the program.
#[derive(Debug, Default)]
struct Context {
    redactor: Option<Redactor>,
    /// Folders for the report, in order.
    dirs: Vec<PathBuf>,
    /// The back end's adapter and the window's size, once known.
    gfx: Option<(String, u32, u32)>,
    mods: Vec<String>,
    /// What the panic hook saw, oldest first.
    panics: Vec<PanicNote>,
}

static CONTEXT: Mutex<Context> = Mutex::new(Context {
    redactor: None,
    dirs: Vec::new(),
    gfx: None,
    mods: Vec::new(),
    panics: Vec::new(),
});

/// Reports of failed game threads written so far.
static THREAD_WRITTEN: AtomicU32 = AtomicU32::new(0);

fn context() -> std::sync::MutexGuard<'static, Context> {
    CONTEXT
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Whether this run is a player's and reports hard stops ([`arm`]).
#[must_use]
pub fn armed() -> bool {
    ARMED.load(Ordering::Relaxed)
}

/// Arms the hard-stop handling for this run (a player's: no harness, no
/// replay) and installs the panic hook that keeps what the report needs.
/// `dirs` are the folders the report may go to after
/// `FFX_CRASH_REPORT_DIR`, and `private` the folders to hide in it, with
/// the token each stands for (the game folder, the documents folder).
pub fn arm(dirs: &[PathBuf], private: &[(PathBuf, &'static str)]) {
    {
        let mut c = context();
        c.dirs = std::env::var_os("FFX_CRASH_REPORT_DIR")
            .filter(|d| !d.is_empty())
            .map(PathBuf::from)
            .into_iter()
            .chain(dirs.iter().cloned())
            .collect();
        c.redactor = Some(Redactor::from_env(private));
    }
    ARMED.store(true, Ordering::Relaxed);
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        note_panic(info);
        previous(info);
    }));
}

/// The graphics back end's adapter and the size of its window, for the
/// report (the wgpu back end, when it configures its surface).
pub fn set_gfx(adapter: &str, width: u32, height: u32) {
    if armed() {
        context().gfx = Some((adapter.to_owned(), width, height));
    }
}

/// The mods that run, for the report.
pub fn set_mods(ids: &[String]) {
    if armed() {
        context().mods = ids.to_vec();
    }
}

// ---- panics --------------------------------------------------------------

/// A panic the hook saw.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PanicNote {
    /// The thread's name.
    pub thread: String,
    /// The message.
    pub message: String,
    /// `file:line`.
    pub location: String,
    /// The Rust backtrace, as the standard library prints it.
    pub backtrace: String,
}

fn note_panic(info: &std::panic::PanicHookInfo<'_>) {
    let message = info
        .payload()
        .downcast_ref::<&str>()
        .map(ToString::to_string)
        .or_else(|| info.payload().downcast_ref::<String>().cloned())
        .unwrap_or_default();
    let location = info
        .location()
        .map(|l| format!("{}:{}", l.file(), l.line()))
        .unwrap_or_default();
    let thread = std::thread::current()
        .name()
        .unwrap_or("unnamed")
        .to_owned();
    // a panic the game thread's port caught is a hard stop too, and a
    // panic in a helper thread may be the cause of the next one: keep the
    // first few with their backtrace. The backtrace (symbol resolution) is
    // costly, so a panic past the cap (one that recurs every frame in a
    // port that catches it) pays nothing.
    // the lock is held while the backtrace is resolved: a panic inside the
    // closure is not expected, and another panic waits
    keep_panic(&mut context().panics, || PanicNote {
        thread,
        message,
        location,
        backtrace: std::backtrace::Backtrace::force_capture().to_string(),
    });
}

/// Keeps the note `make` builds unless [`MAX_PANICS`] are kept already (then
/// `make` does not run: no backtrace for a panic that is not kept).
fn keep_panic(panics: &mut Vec<PanicNote>, make: impl FnOnce() -> PanicNote) {
    if panics.len() < MAX_PANICS {
        panics.push(make());
    }
}

/// The panics the hook saw.
#[must_use]
pub fn panics() -> Vec<PanicNote> {
    context().panics.clone()
}

/// A panic that left the run's own thread: its message and place, from the
/// payload `catch_unwind` returned and the hook's note.
#[must_use]
pub fn panic_kind(payload: &(dyn std::any::Any + Send)) -> Kind {
    let message = payload
        .downcast_ref::<&str>()
        .map(ToString::to_string)
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_default();
    let (thread, location) = panics()
        .iter()
        .rev()
        .find(|p| p.message == message)
        .map(|p| (p.thread.clone(), p.location.clone()))
        .unwrap_or_default();
    Kind::Panic {
        thread,
        message,
        location,
    }
}

// ---- what stopped ---------------------------------------------------------

/// What ended the run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// An `FFX.exe` function without a Rust side was called.
    Unported {
        /// Its address.
        addr: u32,
        /// ` (name) called from callers`, as [`crate::Error::Unported`]
        /// has it.
        what: String,
    },
    /// The main game thread failed (a port panicked, a bad access, an
    /// unstubbed import) at this `eip`.
    Failed {
        /// The cause.
        why: String,
        /// Where.
        eip: u32,
    },
    /// A Rust panic that left the run's own thread.
    Panic {
        /// The panicking thread.
        thread: String,
        /// The message.
        message: String,
        /// `file:line`.
        location: String,
    },
    /// The host could not run the game (start-up, a lost device).
    Host(String),
}

impl Kind {
    /// The kind of a stop's text, as [`crate::exec::Stop::Failed`] and
    /// [`crate::Error`] print it: `unported address 0x0094b030 (lua_getfield)
    /// called from ...` is [`Kind::Unported`].
    #[must_use]
    pub fn from_failure(why: &str, eip: u32) -> Self {
        if let Some(rest) = why.strip_prefix("unported address ")
            && let Some((addr, what)) = rest
                .split_once(' ')
                .or(Some((rest, "")))
                .and_then(|(a, w)| Some((parse_hex(a)?, w)))
        {
            return Self::Unported {
                addr,
                what: format!(" {what}").trim_end().to_owned(),
            };
        }
        Self::Failed {
            why: why.to_owned(),
            eip,
        }
    }

    /// One line for the top of the report and the box.
    #[must_use]
    pub fn headline(&self) -> String {
        match self {
            Self::Unported { addr, what } => format!(
                "an unported function of FFX.exe was called: address {addr:#010x}{}",
                what.trim_end()
            ),
            Self::Failed { why, eip } => format!("the game thread failed: {why} (eip {eip:#010x})"),
            Self::Panic {
                thread,
                message,
                location,
            } => {
                format!("internal error (a Rust panic) on thread {thread}: {message} at {location}")
            }
            Self::Host(why) => format!("the host stopped the game: {why}"),
        }
    }

    /// What the player's message adds to the plain cause: the function's
    /// name and address, the error, the panic.
    fn detail(&self) -> String {
        let cut = |s: &str| s.chars().take(300).collect::<String>();
        match self {
            Self::Unported { addr, what } => {
                let name = what
                    .trim()
                    .strip_prefix('(')
                    .and_then(|r| r.split_once(')'))
                    .map_or("", |(n, _)| n);
                // `ffx.sym` has no name there (or is not beside the program)
                if name.is_empty()
                    || name.starts_with("not in ffx.sym")
                    || name.starts_with("no ffx.sym")
                {
                    format!("Missing: a function without a name ({addr:#010x})")
                } else {
                    format!("Missing: {name} ({addr:#010x})")
                }
            }
            Self::Failed { why, eip } => cut(&format!("Error: {why} (eip {eip:#010x})")),
            Self::Panic {
                message, location, ..
            } => cut(&format!("Error: {message} at {location}")),
            Self::Host(why) => cut(&format!("Error: {why}")),
        }
    }

    /// The short cause for the player's message.
    fn plain(&self) -> &'static str {
        match self {
            Self::Unported { .. } => {
                "The game reached a part of the original program that ffx-rust cannot run yet."
            }
            Self::Failed { .. } => "The game hit an error it could not recover from.",
            Self::Panic { .. } => "ffx-rust hit an internal error.",
            Self::Host(_) => "ffx-rust could not keep the game running.",
        }
    }
}

fn parse_hex(s: &str) -> Option<u32> {
    u32::from_str_radix(s.strip_prefix("0x")?, 16).ok()
}

/// What the program reads off the stopped game for the report.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facts {
    /// The map id (`g_SaveData` `+0`).
    pub map: Option<u16>,
    /// The story progress (`g_SaveScenario`, `g_SaveData` `+0xbec`).
    pub story: Option<u16>,
    /// The thread that failed (`main`, `game thread 0x...`).
    pub thread: String,
    /// The game's updates run (the clock's frame).
    pub updates: Option<u32>,
    /// The emulated return addresses of the failed thread, innermost
    /// first, with the `ffx.sym` names where there are any.
    pub returns: Vec<String>,
    /// Saves and settings with a write open when the game stopped; `None`
    /// when that could not be read (a panic that unwound the run took the
    /// file table with it), so the report cannot say whether the saves
    /// were safe.
    pub writes: Option<Vec<SaveWrite>>,
}

/// A save or settings file the game was writing when it stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveWrite {
    /// Its name (`ffx_003`, `GameSetting.ini`).
    pub name: String,
    /// Whether the write went to a temporary file, so the file on disk is
    /// the old one (the `save-atomic-write` fix); else it was written in
    /// place and may be incomplete.
    pub safe: bool,
}

impl Facts {
    /// What is known before the game ran (a start-up failure): no map, no
    /// story, and no save can have been open.
    #[must_use]
    pub fn before_start() -> Self {
        Self {
            writes: Some(Vec::new()),
            ..Self::default()
        }
    }

    /// What the memory of a stopped game holds: map, story, the clock, the
    /// failing thread's return addresses (named by `ffx.sym`) and the open
    /// save writes.
    #[must_use]
    pub fn read(e: &crate::exec::Exec) -> Self {
        // g_SaveData: the map at +0, the story progress at +0xbec
        const SAVE_DATA: u32 = 0x0112_ca90;
        let mem = e.mem();
        let syms = crate::report::symbols();
        Self {
            map: Some(mem.read::<u16>(SAVE_DATA)),
            story: Some(mem.read::<u16>(SAVE_DATA + 0xbec)),
            thread: if e.is_main() {
                "main".into()
            } else {
                "game thread".into()
            },
            updates: Some(e.shared().clock.frame()),
            returns: e.trace.iter().map(|&a| syms.describe(a)).collect(),
            writes: Some(e.files().writes_in_progress()),
        }
    }
}

// ---- redaction ------------------------------------------------------------

/// Replaces what a report must not carry: folders of the user and of the
/// game, the user's name and the computer's.
#[derive(Debug, Default, Clone)]
pub struct Redactor {
    /// Literal folders and what replaces them, longest first.
    paths: Vec<(String, &'static str)>,
    /// Words that are names (user, computer), at least three letters.
    names: Vec<(String, &'static str)>,
}

impl Redactor {
    /// `paths` (a folder and its token) first, then the home folder, the
    /// user's name and the computer's from the environment.
    #[must_use]
    pub fn from_env(paths: &[(PathBuf, &'static str)]) -> Self {
        let var = |n: &str| std::env::var(n).ok().filter(|v| !v.is_empty());
        let mut home = Vec::new();
        for n in [
            "USERPROFILE",
            "HOME",
            "LOCALAPPDATA",
            "APPDATA",
            "TEMP",
            "TMP",
        ] {
            if let Some(v) = var(n) {
                home.push((PathBuf::from(v), "<home>"));
            }
        }
        let user = var("USERNAME").or_else(|| var("USER"));
        let host = var("COMPUTERNAME").or_else(|| var("HOSTNAME"));
        let mut all: Vec<(PathBuf, &'static str)> = paths.to_vec();
        all.extend(home);
        Self::new(&all, user.as_deref(), host.as_deref())
    }

    /// A redactor for the given folders and names.
    #[must_use]
    pub fn new(paths: &[(PathBuf, &'static str)], user: Option<&str>, host: Option<&str>) -> Self {
        let mut paths: Vec<(String, &'static str)> = paths
            .iter()
            .map(|(p, t)| {
                (
                    p.to_string_lossy().trim_end_matches(['\\', '/']).to_owned(),
                    *t,
                )
            })
            .filter(|(p, _)| p.len() > 3)
            .collect();
        // the longest folder first: a game folder inside the home folder
        // is the game's token
        paths.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
        let mut names = Vec::new();
        if let Some(u) = user.filter(|u| u.len() >= 3) {
            names.push((u.to_owned(), "<user>"));
        }
        if let Some(h) = host.filter(|h| h.len() >= 3) {
            names.push((h.to_owned(), "<computer>"));
        }
        // the longer name first: a computer named `ALEX-PC` of a user `Alex`
        names.sort_by_key(|(n, _)| std::cmp::Reverse(n.len()));
        Self { paths, names }
    }

    /// `text` with the private parts replaced.
    #[must_use]
    pub fn apply(&self, text: &str) -> String {
        let mut out = text.to_owned();
        for (p, token) in &self.paths {
            out = replace_ci(&out, p, token, |_, _| true);
        }
        out = user_folders(&out);
        for (n, token) in &self.names {
            out = replace_ci(&out, n, token, word_boundary);
        }
        out
    }
}

/// Whether two bytes are the same path character: `\` and `/` match, ASCII
/// letters without case.
fn same(a: u8, b: u8) -> bool {
    let norm = |c: u8| {
        if c == b'\\' {
            b'/'
        } else {
            c.to_ascii_lowercase()
        }
    };
    norm(a) == norm(b)
}

fn word_boundary(text: &str, at: (usize, usize)) -> bool {
    let b = text.as_bytes();
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    (at.0 == 0 || !word(b[at.0 - 1])) && (at.1 >= b.len() || !word(b[at.1]))
}

/// `text` with every match of `needle` (case and slash style ignored) that
/// `keep` accepts (it gets the match's start and end) replaced.
fn replace_ci(
    text: &str,
    needle: &str,
    with: &str,
    keep: impl Fn(&str, (usize, usize)) -> bool,
) -> String {
    let (t, n) = (text.as_bytes(), needle.as_bytes());
    if n.is_empty() || t.len() < n.len() {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut last = 0;
    while i + n.len() <= t.len() {
        if t[i..i + n.len()].iter().zip(n).all(|(&a, &b)| same(a, b))
            && text.is_char_boundary(i)
            && text.is_char_boundary(i + n.len())
            && keep(text, (i, i + n.len()))
        {
            out.push_str(&text[last..i]);
            out.push_str(with);
            i += n.len();
            last = i;
        } else {
            i += 1;
        }
    }
    out.push_str(&text[last..]);
    out
}

/// The folder after `X:\Users\`, `/Users/` and `/home/` replaced by
/// `<user>`, whoever the user is (a path in a backtrace of a build made on
/// another machine, a folder of another account).
fn user_folders(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let b = text.as_bytes();
    let mut i = 0;
    let mut last = 0;
    while i < b.len() {
        let marker = [&b"/users/"[..], &b"/home/"[..]].into_iter().find(|m| {
            i + m.len() <= b.len() && b[i..i + m.len()].iter().zip(*m).all(|(&a, &c)| same(a, c))
        });
        if let Some(m) = marker {
            let start = i + m.len();
            let end = text[start..]
                .find(|c: char| {
                    matches!(c, '\\' | '/' | ' ' | '"' | '\'' | '\n' | '\r' | ')' | ',')
                })
                .map_or(text.len(), |k| start + k);
            if end > start && !text[start..end].starts_with('<') {
                out.push_str(&text[last..start]);
                out.push_str("<user>");
                last = end;
            }
            i = end.max(start);
        } else {
            i += 1;
        }
    }
    out.push_str(&text[last..]);
    out
}

/// A Rust backtrace with its source paths cut to where the project or the
/// toolchain has them: `crates/ffx-host/src/x.rs:12`, `library/core/...`,
/// `<crate>-<version>/src/...`, else the file's name. The machine that built
/// the program stays out of the report.
#[must_use]
pub fn shorten_backtrace(text: &str) -> String {
    let mut out = String::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        if let Some(path) = trimmed.strip_prefix("at ") {
            let indent = &line[..line.len() - trimmed.len()];
            let _ = writeln!(out, "{indent}at {}", short_source(path));
        } else {
            let _ = writeln!(out, "{line}");
        }
    }
    out
}

fn short_source(path: &str) -> String {
    let p = path.replace('\\', "/");
    for marker in ["/crates/", "/library/", "/src/"] {
        // the project's and the toolchain's folders
        if marker != "/src/"
            && let Some(k) = p.rfind(marker)
        {
            return p[k + 1..].to_owned();
        }
    }
    if let Some(k) = p.find("/registry/src/") {
        // <index>/<crate-version>/src/...
        let rest = &p[k + "/registry/src/".len()..];
        return rest.split_once('/').map_or(rest, |(_, r)| r).to_owned();
    }
    p.rsplit('/').next().unwrap_or(&p).to_owned()
}

// ---- the report ------------------------------------------------------------

/// What the build and the machine say about themselves.
#[derive(Debug, Clone, Default)]
pub struct Env {
    /// The crate's version.
    pub version: String,
    /// The commit the program was built from (`dev` in a development
    /// build).
    pub commit: String,
    /// `release` or `debug`.
    pub profile: &'static str,
    /// The build's features that change what runs.
    pub features: Vec<&'static str>,
    /// Operating system and architecture.
    pub os: String,
    /// The graphics back end's adapter, `None` when none ran.
    pub backend: Option<String>,
    /// The window's size.
    pub size: Option<(u32, u32)>,
    /// The mods that ran.
    pub mods: Vec<String>,
    /// The time, UTC, as `2026-12-01 18:04:09`.
    pub time: String,
}

impl Env {
    /// This program and machine, now.
    #[must_use]
    pub fn current() -> Self {
        let c = context();
        Self {
            version: env!("CARGO_PKG_VERSION").to_owned(),
            commit: env!("FFX_BUILD_COMMIT").to_owned(),
            profile: if cfg!(debug_assertions) {
                "debug"
            } else {
                "release"
            },
            features: [
                (cfg!(feature = "dev-unicorn"), "dev-unicorn"),
                (cfg!(feature = "swf"), "swf"),
                (cfg!(feature = "gfx-wgpu"), "gfx-wgpu"),
            ]
            .into_iter()
            .filter_map(|(on, n)| on.then_some(n))
            .collect(),
            os: format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
            backend: c.gfx.as_ref().map(|g| g.0.clone()),
            size: c.gfx.as_ref().map(|g| (g.1, g.2)),
            mods: c.mods.clone(),
            time: utc(std::time::SystemTime::now()),
        }
    }
}

/// `t` as `2026-12-01 18:04:09` (UTC).
#[must_use]
pub fn utc(at: std::time::SystemTime) -> String {
    let secs = at
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let (days, rem) = (secs / 86_400, secs % 86_400);
    // days since 1970-01-01 to a civil date (Howard Hinnant's algorithm)
    #[allow(clippy::cast_possible_wrap)]
    let shifted = days as i64 + 719_468;
    let era = shifted.div_euclid(146_097);
    let doe = shifted.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    )
}

/// The report's text, before redaction ([`Redactor::apply`] is the
/// caller's last step).
#[must_use]
pub fn report(
    kind: &Kind,
    facts: &Facts,
    env: &Env,
    log: &[String],
    panics: &[PanicNote],
) -> String {
    let mut s = String::new();
    let _ = writeln!(s, "ffx-rust hard stop report");
    let _ = writeln!(
        s,
        "User folders and names are replaced in this file; it is safe to share."
    );
    let _ = writeln!(s);
    let _ = writeln!(s, "What happened: {}", kind.headline());
    let _ = writeln!(s, "Time (UTC): {}", env.time);
    let _ = writeln!(
        s,
        "Version: ffx-rust {} ({} build, commit {}; {})",
        env.version,
        env.profile,
        env.commit,
        if env.features.is_empty() {
            "no features".to_owned()
        } else {
            env.features.join(", ")
        }
    );
    let _ = writeln!(s, "System: {}", env.os);
    let _ = writeln!(
        s,
        "Graphics: {}",
        env.backend.as_deref().unwrap_or("no window opened yet")
    );
    match env.size {
        Some((w, h)) => {
            let _ = writeln!(s, "Resolution: {w}x{h}");
        }
        None => {
            let _ = writeln!(s, "Resolution: unknown");
        }
    }
    let show = |v: Option<u16>| v.map_or_else(|| "unknown".to_owned(), |v| v.to_string());
    let _ = writeln!(s, "Map id: {}", show(facts.map));
    let _ = writeln!(s, "Story progress: {}", show(facts.story));
    if let Some(u) = facts.updates {
        let _ = writeln!(s, "Game updates run: {u}");
    }
    if !env.mods.is_empty() {
        let _ = writeln!(s, "Mods: {}", env.mods.join(", "));
    }
    if !facts.thread.is_empty() {
        let _ = writeln!(s, "Thread: {}", facts.thread);
    }
    let _ = writeln!(s, "Saves: {}", saves_line(facts.writes.as_deref()));
    match kind {
        Kind::Unported { addr, what } => {
            let _ = writeln!(s);
            let _ = writeln!(s, "Unported function: {addr:#010x}{what}");
        }
        Kind::Failed { why, eip } => {
            let _ = writeln!(s);
            let _ = writeln!(s, "Failure: {why} (eip {eip:#010x})");
        }
        Kind::Panic { .. } | Kind::Host(_) => {}
    }
    // an unported call's own text has the callers; the words a stack scan
    // finds are noise there (the call came from Rust, not from emulated code)
    if !facts.returns.is_empty() && !matches!(kind, Kind::Unported { .. }) {
        let _ = writeln!(s);
        let _ = writeln!(
            s,
            "Words on the failed thread's stack that look like return addresses (innermost first, may include stale ones):"
        );
        for r in &facts.returns {
            let _ = writeln!(s, "  {r}");
        }
    }
    for p in panics {
        let _ = writeln!(s);
        let _ = writeln!(
            s,
            "Rust panic on thread {}: {} at {}",
            p.thread, p.message, p.location
        );
        let _ = write!(s, "{}", shorten_backtrace(&p.backtrace));
    }
    let _ = writeln!(s);
    let skip = log.len().saturating_sub(LOG_LINES);
    let _ = writeln!(s, "Last {} log notes:", log.len() - skip);
    for l in &log[skip..] {
        // one line is at most 300 characters (the UI notes can be long)
        let cut: String = l.chars().take(300).collect();
        let _ = writeln!(
            s,
            "  {cut}{}",
            if cut.len() < l.len() { " ..." } else { "" }
        );
    }
    s
}

/// What the report says about the saves: whether a write was running and
/// what that means for the file.
#[must_use]
pub fn saves_line(writes: Option<&[SaveWrite]>) -> String {
    let Some(writes) = writes else {
        return "could not check whether a save or settings write was in progress; look at the saves before relying on the newest one".into();
    };
    if writes.is_empty() {
        return "no save or settings write was in progress; the saves on disk are as the game left them"
            .into();
    }
    writes
        .iter()
        .map(|w| {
            if w.safe {
                format!(
                    "{} was being written; the old {} is intact (the new data was in {}.tmp, which is removed at the next write)",
                    w.name, w.name, w.name
                )
            } else {
                format!(
                    "{} was being written in place and may be incomplete (the save-atomic-write fix was off)",
                    w.name
                )
            }
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// The player's message: what happened, the saves, where the report is.
#[must_use]
pub fn message(kind: &Kind, writes: Option<&[SaveWrite]>, report: Option<&Path>) -> String {
    let mut m = String::from(kind.plain());
    let _ = write!(m, " The game has stopped.\n{}\n\n", kind.detail());
    let Some(writes) = writes else {
        m.push_str(
            "ffx-rust could not check whether a save was being written when it stopped. \
             If you were saving, check that save before relying on it.\n",
        );
        return end_message(m, report);
    };
    if writes.is_empty() {
        m.push_str("Your saves are safe: nothing was being saved, and the files on disk are as the game left them.\n");
    } else if writes.iter().all(|w| w.safe) {
        let names: Vec<&str> = writes.iter().map(|w| w.name.as_str()).collect();
        let _ = writeln!(
            m,
            "Your saves are safe. {} was being written; the old copy is intact.",
            names.join(", ")
        );
    } else {
        let names: Vec<&str> = writes
            .iter()
            .filter(|w| !w.safe)
            .map(|w| w.name.as_str())
            .collect();
        let _ = writeln!(
            m,
            "{} was being written and may be incomplete. Your other saves are not affected; \
             use another slot for the next save.",
            names.join(", ")
        );
    }
    end_message(m, report)
}

/// The end of the player's message: where the report is.
fn end_message(mut m: String, report: Option<&Path>) -> String {
    match report {
        Some(p) => {
            let _ = write!(
                m,
                "\nA report of what happened was written to:\n{}\n\nIt has no personal paths or names. \
                 Please send it with a note of what you were doing.",
                p.display()
            );
        }
        None => {
            m.push_str("\nThe report could not be written to disk; the details are in the log.");
        }
    }
    m
}

// ---- writing ---------------------------------------------------------------

/// The name of a report written at `time` (`ffx-rust-crash-20261201-180409.txt`).
#[must_use]
pub fn file_name(time: &str, n: u32) -> String {
    let stamp: String = time.chars().filter(char::is_ascii_digit).collect();
    let stamp = format!(
        "{}-{}",
        &stamp[..8.min(stamp.len())],
        stamp.get(8..).unwrap_or("")
    );
    if n == 0 {
        format!("{PREFIX}{stamp}.txt")
    } else {
        format!("{PREFIX}{stamp}-{n}.txt")
    }
}

/// Writes `text` into the first of `dirs` that takes it (a new file,
/// never over an earlier report), and removes the oldest reports there
/// beyond the newest [`KEEP_REPORTS`].
///
/// # Errors
/// The last error when no folder took it.
pub fn write(dirs: &[PathBuf], time: &str, text: &str) -> std::io::Result<PathBuf> {
    use std::io::Write as _;
    let mut last = std::io::Error::other("no folder for the report");
    for dir in dirs {
        for n in 0..100 {
            let path = dir.join(file_name(time, n));
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(mut f) => match f.write_all(text.as_bytes()).and_then(|()| f.sync_all()) {
                    Ok(()) => {
                        prune(dir);
                        return Ok(path);
                    }
                    Err(e) => {
                        last = e;
                        break;
                    }
                },
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => {
                    last = e;
                    break;
                }
            }
        }
    }
    Err(last)
}

/// Removes all but the newest [`KEEP_REPORTS`] reports of `dir` (the names
/// sort by time).
fn prune(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut names: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| {
            let n = e.file_name().to_string_lossy().to_ascii_lowercase();
            n.starts_with(PREFIX) && n.ends_with(".txt")
        })
        .map(|e| e.path())
        .collect();
    names.sort();
    let extra = names.len().saturating_sub(KEEP_REPORTS);
    for old in names.into_iter().take(extra) {
        let _ = std::fs::remove_file(old);
    }
}

/// What [`finish`] did.
#[derive(Debug)]
pub struct Outcome {
    /// Where the report went, `None` when no folder took it.
    pub report: Option<PathBuf>,
    /// The message the player got.
    pub message: String,
}

/// The message box of [`finish_with`]: a title and a text.
pub type Show<'a> = &'a dyn Fn(&str, &str);

/// Reports a hard stop: builds and writes the report, tells the player
/// through `show` (the message box) when `show` is given, and returns what
/// was done. The caller returns [`EXIT_CODE`].
#[allow(clippy::too_many_arguments, clippy::must_use_candidate)] // it writes a file
pub fn finish_with(
    kind: &Kind,
    facts: &Facts,
    env: &Env,
    log: &[String],
    panics: &[PanicNote],
    redactor: &Redactor,
    dirs: &[PathBuf],
    show: Option<Show<'_>>,
) -> Outcome {
    let text = redactor.apply(&report(kind, facts, env, log, panics));
    let written = write(dirs, &env.time, &text);
    let report = match written {
        Ok(p) => Some(p),
        Err(e) => {
            eprintln!("hard stop: the report could not be written: {e}");
            None
        }
    };
    let message = message(kind, facts.writes.as_deref(), report.as_deref());
    eprintln!("hard stop: {}", redactor.apply(&kind.headline()));
    if let Some(show) = show {
        show("ffx-rust", &message);
    }
    Outcome { report, message }
}

/// [`finish_with`] for this run: its folders, redaction, log and panics,
/// and the platform's message box. Does nothing and returns `None` unless
/// [`arm`] was called (a player's run).
#[allow(clippy::must_use_candidate)] // it writes a file and shows the box
pub fn finish(kind: &Kind, facts: &Facts) -> Option<Outcome> {
    if !armed() {
        return None;
    }
    let env = Env::current();
    let (redactor, dirs, panics) = {
        let c = context();
        (
            c.redactor.clone().unwrap_or_default(),
            c.dirs.clone(),
            c.panics.clone(),
        )
    };
    let dirs = with_temp(dirs);
    let log = crate::log::recent();
    let show = |title: &str, text: &str| crate::platform::get().message_box(title, text, false);
    Some(finish_with(
        kind,
        facts,
        &env,
        &log,
        &panics,
        &redactor,
        &dirs,
        Some(&show),
    ))
}

/// `dirs` and the temporary folder as the last resort.
fn with_temp(mut dirs: Vec<PathBuf>) -> Vec<PathBuf> {
    dirs.push(std::env::temp_dir());
    dirs
}

/// Whether a failed game thread may still get a report: the first
/// [`THREAD_REPORTS`] a run do (`written` counts the earlier ones).
fn thread_report_due(written: &AtomicU32) -> bool {
    written.fetch_add(1, Ordering::Relaxed) < THREAD_REPORTS
}

/// A game thread other than the main one failed and the run goes on: a
/// report and a log line, no box (at most [`THREAD_REPORTS`] a run).
pub fn thread_failed(e: &crate::exec::Exec, why: &str, eip: u32) {
    if !armed() || !thread_report_due(&THREAD_WRITTEN) {
        return;
    }
    let kind = Kind::from_failure(why, eip);
    let facts = Facts::read(e);
    let env = Env::current();
    let (redactor, dirs, panics) = {
        let c = context();
        (
            c.redactor.clone().unwrap_or_default(),
            c.dirs.clone(),
            c.panics.clone(),
        )
    };
    let mut o = finish_with(
        &kind,
        &facts,
        &env,
        &crate::log::recent(),
        &panics,
        &redactor,
        &with_temp(dirs),
        None,
    );
    if let Some(p) = o.report.take() {
        crate::log::note(&format!(
            "hard stop: a game thread failed; the run goes on; report {}",
            redactor.apply(&p.display().to_string())
        ));
    }
}

// ---- the test hook ------------------------------------------------------------

/// A forced hard stop for tests of this module (feature `hardstop-test`,
/// never in a release): `FFX_HARDSTOP_FORCE=unported|panic|unwind` ends the main
/// game thread after `FFX_HARDSTOP_AFTER` (default 200) calls of the
/// clock's `Phyre_PTimerWin32_GetTime`, as the first unported call of a
/// build without Unicorn would (`unported`: a real call of an address with
/// no Rust side, `lua_getfield`; with Unicorn there is none, so the same
/// error is raised directly), or as a port's panic would.
#[cfg(feature = "hardstop-test")]
pub mod force {
    use crate::exec::{Exec, Next};
    use crate::table::{Args, Ret, Table};
    use std::sync::atomic::{AtomicU32, Ordering};

    static CALLS: AtomicU32 = AtomicU32::new(0);

    /// `Phyre_PTimerWin32_GetTime` (`0x0042fd80`), which the clock ports.
    const GET_TIME: u32 = 0x0042_fd80;

    /// An address with no Rust side (`lua_getfield`, `0x0094b030`).
    const UNPORTED: u32 = 0x0094_b030;

    /// A panic that leaves `run` (`FFX_HARDSTOP_FORCE=unwind`), the way a
    /// panic outside a port would: the program calls this once the game is
    /// booted, and `guarded` reports it with the file table gone.
    pub fn unwind_if_forced() {
        if std::env::var("FFX_HARDSTOP_FORCE").as_deref() == Ok("unwind") {
            panic!("forced unwind (hardstop-test)");
        }
    }

    /// Hooks the clock's time when `FFX_HARDSTOP_FORCE` asks.
    pub fn register(t: &mut Table) {
        if matches!(
            std::env::var("FFX_HARDSTOP_FORCE").as_deref(),
            Ok("unported" | "panic")
        ) {
            t.chain(GET_TIME, crate::table::Link::Rust(hook));
        }
    }

    fn hook(e: &mut Exec, args: &Args, next: Next) -> Ret {
        let after = std::env::var("FFX_HARDSTOP_AFTER")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(200);
        if e.is_main() && CALLS.fetch_add(1, Ordering::Relaxed) == after {
            match std::env::var("FFX_HARDSTOP_FORCE").as_deref() {
                Ok("panic") => panic!("forced hard stop (hardstop-test)"),
                _ => {
                    let _ = e.call_stdcall(UNPORTED, &[]);
                    return Ret::eax(0);
                }
            }
        }
        next.call(e, args)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env() -> Env {
        Env {
            version: "0.1.0".into(),
            commit: "abc123def".into(),
            profile: "release",
            features: vec!["swf"],
            os: "windows x86_64".into(),
            backend: Some("Test GPU (Vulkan, 1.2)".into()),
            size: Some((3840, 2160)),
            mods: vec!["ffx-rust.fixes".into()],
            time: "2026-12-01 18:04:09".into(),
        }
    }

    fn facts() -> Facts {
        Facts {
            map: Some(132),
            story: Some(1470),
            thread: "main".into(),
            updates: Some(4321),
            returns: vec!["Game_Main (0x00629a40)".into()],
            writes: Some(vec![]),
        }
    }

    fn unported() -> Kind {
        Kind::from_failure(
            "unported address 0x0094b030 (lua_getfield) called from FFXApplication_animate <- Game_Main",
            0x0094_b030,
        )
    }

    #[test]
    fn an_unported_stop_names_the_function_and_the_callers() {
        let k = unported();
        assert_eq!(
            k,
            Kind::Unported {
                addr: 0x0094_b030,
                what: " (lua_getfield) called from FFXApplication_animate <- Game_Main".into()
            }
        );
        let r = report(&k, &facts(), &env(), &["line one".into()], &[]);
        for want in [
            "What happened: an unported function of FFX.exe was called: address 0x0094b030",
            "(lua_getfield) called from FFXApplication_animate <- Game_Main",
            "Unported function: 0x0094b030 (lua_getfield)",
            "ffx-rust 0.1.0 (release build, commit abc123def; swf)",
            "Graphics: Test GPU (Vulkan, 1.2)",
            "Resolution: 3840x2160",
            "Map id: 132",
            "Story progress: 1470",
            "Mods: ffx-rust.fixes",
            "Time (UTC): 2026-12-01 18:04:09",
            "  line one",
        ] {
            assert!(r.contains(want), "{want:?} missing in\n{r}");
        }
    }

    #[test]
    fn the_message_names_the_function_when_ffx_sym_does() {
        let named = message(&unported(), Some(&[]), None);
        assert!(
            named.contains("Missing: lua_getfield (0x0094b030)"),
            "{named}"
        );
        let unnamed = message(
            &Kind::from_failure(
                "unported address 0x0094b030 (not in ffx.sym) called from A",
                0,
            ),
            Some(&[]),
            None,
        );
        assert!(
            unnamed.contains("Missing: a function without a name (0x0094b030)"),
            "{unnamed}"
        );
    }

    #[test]
    fn another_failure_keeps_its_text() {
        let k = Kind::from_failure("port Foo panicked: boom", 0x0040_1000);
        assert!(matches!(k, Kind::Failed { .. }));
        assert!(k.headline().contains("port Foo panicked: boom"));
    }

    #[test]
    fn the_report_keeps_the_last_log_lines_only() {
        let log: Vec<String> = (0..200).map(|i| format!("note {i}")).collect();
        let r = report(&unported(), &facts(), &env(), &log, &[]);
        assert!(r.contains(&format!("Last {LOG_LINES} log notes:")));
        assert!(r.contains("note 199"));
        assert!(r.contains(&format!("note {}", 200 - LOG_LINES)));
        assert!(!r.contains(&format!("note {}\n", 200 - LOG_LINES - 1)));
    }

    #[test]
    fn a_long_log_line_is_cut() {
        let r = report(&unported(), &facts(), &env(), &["x".repeat(1000)], &[]);
        assert!(
            r.contains(&format!(
                "  {} ...
",
                "x".repeat(300)
            )),
            "{r}"
        );
        assert!(!r.contains(&"x".repeat(301)));
    }

    #[test]
    fn stack_words_are_listed_for_other_failures_only() {
        let other = Kind::from_failure("bad write", 0x0040_1000);
        let r = report(&other, &facts(), &env(), &[], &[]);
        assert!(r.contains("look like return addresses"), "{r}");
        assert!(r.contains("Game_Main (0x00629a40)"), "{r}");
        let r = report(&unported(), &facts(), &env(), &[], &[]);
        assert!(!r.contains("return addresses"), "{r}");
    }

    #[test]
    fn user_folders_and_names_are_redacted() {
        let r = Redactor::new(
            &[
                (PathBuf::from(r"D:\Users\Alex Doe"), "<home>"),
                (
                    PathBuf::from(r"D:\Games\Steam\steamapps\common\FFX"),
                    "<game>",
                ),
            ],
            Some("Alex"),
            Some("ALEX-PC"),
        );
        let text = "game at d:/games/steam/steamapps/common/ffx/FFX.exe, \
                    home D:\\Users\\Alex Doe\\Documents\\Square Enix, \
                    by Alex on ALEX-PC, build D:\\Users\\runner\\work\\x.rs, \
                    /home/bob/.cargo/registry, /Users/carol/src, alexander stays";
        let out = r.apply(text);
        assert!(out.contains("<game>/FFX.exe"), "{out}");
        assert!(out.contains("<home>\\Documents"), "{out}");
        assert!(out.contains("by <user> on <computer>"), "{out}");
        assert!(out.contains("D:\\Users\\<user>\\work"), "{out}");
        assert!(out.contains("/home/<user>/.cargo"), "{out}");
        assert!(out.contains("/Users/<user>/src"), "{out}");
        assert!(
            out.contains("alexander stays"),
            "a word that only starts with the name"
        );
        for private in ["Alex", "ALEX-PC", "runner", "bob", "carol", "steamapps"] {
            assert!(
                !out.replace("alexander", "")
                    .to_lowercase()
                    .contains(&private.to_lowercase()),
                "{private} left in {out}"
            );
        }
    }

    #[test]
    fn the_user_name_inside_a_folder_name_is_redacted() {
        let r = Redactor::new(
            &[(PathBuf::from(r"E:\alex-games\FFX"), "<game>")],
            Some("alex"),
            None,
        );
        let out = r.apply(r"E:\alex-games\FFX\FFX.exe and F:\alex-saves\ffx_000, alex.");
        assert_eq!(out, r"<game>\FFX.exe and F:\<user>-saves\ffx_000, <user>.");
    }

    #[test]
    fn a_failure_text_becomes_its_kind() {
        // the unported text of `Error::Unported`, named and unnamed
        assert_eq!(
            Kind::from_failure(
                "unported address 0x0094b030 (lua_getfield) called from A <- B",
                7
            ),
            Kind::Unported {
                addr: 0x0094_b030,
                what: " (lua_getfield) called from A <- B".into()
            }
        );
        assert_eq!(
            Kind::from_failure("unported address 0x0094b030", 7),
            Kind::Unported {
                addr: 0x0094_b030,
                what: String::new()
            }
        );
        // not an address: an ordinary failure, with its eip
        for why in [
            "unported address zzz called from A",
            "unported address 0x called from A",
            "unported address 0x1ffffffff (x)",
            "unported address",
            "bad access at 0x10",
            "",
        ] {
            assert_eq!(
                Kind::from_failure(why, 0x40_1000),
                Kind::Failed {
                    why: why.into(),
                    eip: 0x40_1000
                },
                "{why:?}"
            );
        }
    }

    #[test]
    fn thread_reports_stop_at_the_cap() {
        let written = AtomicU32::new(0);
        let due: Vec<bool> = (0..THREAD_REPORTS + 3)
            .map(|_| thread_report_due(&written))
            .collect();
        assert_eq!(due.iter().filter(|d| **d).count(), THREAD_REPORTS as usize);
        assert!(due[..THREAD_REPORTS as usize].iter().all(|d| *d));
        assert!(due[THREAD_REPORTS as usize..].iter().all(|d| !*d));
    }

    #[test]
    fn panics_past_the_cap_cost_no_backtrace() {
        let note = |m: &str| PanicNote {
            thread: "t".into(),
            message: m.into(),
            location: "x.rs:1".into(),
            backtrace: String::new(),
        };
        let mut kept = Vec::new();
        let built = std::cell::Cell::new(0);
        for i in 0..MAX_PANICS + 10 {
            keep_panic(&mut kept, || {
                built.set(built.get() + 1);
                note(&i.to_string())
            });
        }
        assert_eq!(kept.len(), MAX_PANICS);
        assert_eq!(built.get(), MAX_PANICS, "notes past the cap are not built");
        assert_eq!(kept[0].message, "0", "the first ones stay");
    }

    #[test]
    fn a_panic_that_unwound_the_run_does_not_call_the_saves_safe() {
        // `guarded` (ffx-rust.rs) has no file table to read: `Facts::default()`
        let k = Kind::Panic {
            thread: "main".into(),
            message: "boom".into(),
            location: "x.rs:1".into(),
        };
        assert_eq!(Facts::default().writes, None);
        let r = report(&k, &Facts::default(), &env(), &[], &[]);
        assert!(r.contains("Saves: could not check"), "{r}");
        assert!(
            !r.contains("no save or settings write was in progress"),
            "{r}"
        );
        let m = message(&k, Facts::default().writes.as_deref(), None);
        assert!(
            m.contains("could not check whether a save was being written"),
            "{m}"
        );
        assert!(!m.contains("saves are safe"), "{m}");
        assert!(m.contains("could not be written to disk"), "{m}");
        // a start-up failure knows: nothing ran, nothing was open
        let b = report(&k, &Facts::before_start(), &env(), &[], &[]);
        assert!(
            b.contains("no save or settings write was in progress"),
            "{b}"
        );
        let started = Facts::before_start();
        assert!(message(&k, started.writes.as_deref(), None).contains("Your saves are safe"));
    }

    #[test]
    fn redaction_leaves_other_text_alone() {
        let r = Redactor::new(&[], Some("me"), None);
        // a name under three letters is not a word to hide
        assert_eq!(
            r.apply("some text, me and C:\\Program Files\\x"),
            "some text, me and C:\\Program Files\\x"
        );
    }

    #[test]
    fn backtrace_paths_are_cut_to_the_project() {
        let bt = "   0: ffx_host::exec::Exec::end\n             at D:\\Users\\Alex\\src\\ffx-rust\\crates\\ffx-host\\src\\exec.rs:1977:9\n   1: core::ops::function::FnOnce::call_once\n             at /rustc/abc123/library/core/src/ops/function.rs:250:5\n   2: serde::de\n             at D:\\Users\\Alex\\.cargo\\registry\\src\\index.crates.io-1949cf8c6b5b557f\\serde-1.0.200\\src\\de.rs:10:1\n   3: other\n             at D:\\build\\unknown\\thing.rs:3:1\n";
        let out = shorten_backtrace(bt);
        assert!(
            out.contains("at crates/ffx-host/src/exec.rs:1977:9"),
            "{out}"
        );
        assert!(
            out.contains("at library/core/src/ops/function.rs:250:5"),
            "{out}"
        );
        assert!(out.contains("at serde-1.0.200/src/de.rs:10:1"), "{out}");
        assert!(out.contains("at thing.rs:3:1"), "{out}");
        assert!(!out.contains("Alex") && !out.contains("D:/build"), "{out}");
        assert!(out.contains("0: ffx_host::exec::Exec::end"), "frames stay");
    }

    #[test]
    fn the_time_is_utc_civil() {
        use std::time::{Duration, UNIX_EPOCH};
        assert_eq!(utc(UNIX_EPOCH), "1970-01-01 00:00:00");
        // 2026-12-01 18:04:09 UTC
        assert_eq!(
            utc(UNIX_EPOCH + Duration::from_secs(1_796_148_249)),
            "2026-12-01 18:04:09"
        );
        // a leap day
        assert_eq!(
            utc(UNIX_EPOCH + Duration::from_secs(1_709_208_000)),
            "2024-02-29 12:00:00"
        );
    }

    #[test]
    fn file_names_sort_by_time() {
        assert_eq!(
            file_name("2026-12-01 18:04:09", 0),
            "ffx-rust-crash-20261201-180409.txt"
        );
        assert_eq!(
            file_name("2026-12-01 18:04:09", 2),
            "ffx-rust-crash-20261201-180409-2.txt"
        );
    }

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ffx-hardstop-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn the_report_goes_to_the_first_folder_that_takes_it() {
        let d = scratch("dirs");
        // a file where the first folder should be: that folder fails
        let blocked = d.join("blocked");
        std::fs::write(&blocked, b"x").unwrap();
        let p = write(
            &[blocked.join("sub"), d.clone()],
            "2026-12-01 18:04:09",
            "hello",
        )
        .unwrap();
        assert_eq!(p.parent().unwrap(), d);
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "hello");
        // the same second again: a new file, the first one kept
        let q = write(std::slice::from_ref(&d), "2026-12-01 18:04:09", "again").unwrap();
        assert_ne!(p, q);
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "hello");
        assert!(write(&[], "2026-12-01 18:04:09", "x").is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn only_the_newest_reports_stay() {
        let d = scratch("prune");
        std::fs::write(d.join("other.txt"), b"keep").unwrap();
        for s in 0..8 {
            write(
                std::slice::from_ref(&d),
                &format!("2026-12-01 18:04:{s:02}"),
                "r",
            )
            .unwrap();
        }
        let mut names: Vec<String> = std::fs::read_dir(&d)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        assert_eq!(names.len(), KEEP_REPORTS + 1, "{names:?}");
        assert!(names.contains(&"other.txt".to_owned()));
        assert!(names.contains(&"ffx-rust-crash-20261201-180407.txt".to_owned()));
        assert!(!names.contains(&"ffx-rust-crash-20261201-180402.txt".to_owned()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn the_player_is_told_once_and_the_report_is_redacted() {
        let d = scratch("finish");
        let mut f = facts();
        f.writes = Some(vec![SaveWrite {
            name: "ffx_003".into(),
            safe: true,
        }]);
        let shown = std::cell::RefCell::new(Vec::<(String, String)>::new());
        let show = |t: &str, m: &str| shown.borrow_mut().push((t.to_owned(), m.to_owned()));
        let mut e = env();
        e.backend = Some(format!("GPU at {}", d.display()));
        let redactor = Redactor::new(&[(d.clone(), "<reports>")], None, None);
        let o = finish_with(
            &unported(),
            &f,
            &e,
            &[],
            &[],
            &redactor,
            std::slice::from_ref(&d),
            Some(&show),
        );
        let path = o.report.expect("written");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("GPU at <reports>"), "{text}");
        assert!(
            text.contains("ffx_003 was being written; the old ffx_003 is intact"),
            "{text}"
        );
        let shown = shown.borrow();
        assert_eq!(shown.len(), 1);
        assert!(shown[0].1.contains("Your saves are safe"), "{}", shown[0].1);
        assert!(shown[0].1.contains(&path.display().to_string()));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn no_box_is_shown_without_a_show_function() {
        let d = scratch("nobox");
        let o = finish_with(
            &unported(),
            &facts(),
            &env(),
            &[],
            &[],
            &Redactor::default(),
            std::slice::from_ref(&d),
            None,
        );
        assert!(o.report.is_some());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_run_that_is_not_a_players_does_nothing() {
        // the process-wide switch is never set in this crate's unit tests
        assert!(!armed());
        assert!(finish(&unported(), &facts()).is_none());
    }

    #[test]
    fn the_message_says_what_a_save_in_progress_means() {
        let k = unported();
        let safe = message(
            &k,
            Some(&[SaveWrite {
                name: "ffx_000".into(),
                safe: true,
            }]),
            Some(Path::new("C:/x/ffx-rust-crash-1.txt")),
        );
        assert!(
            safe.contains("ffx_000 was being written; the old copy is intact"),
            "{safe}"
        );
        let unsafe_ = message(
            &k,
            Some(&[SaveWrite {
                name: "ffx_000".into(),
                safe: false,
            }]),
            None,
        );
        assert!(unsafe_.contains("may be incomplete"), "{unsafe_}");
        assert!(
            unsafe_.contains("could not be written to disk"),
            "{unsafe_}"
        );
        let none = message(&k, Some(&[]), None);
        assert!(
            none.contains("Your saves are safe: nothing was being saved"),
            "{none}"
        );
    }
}
