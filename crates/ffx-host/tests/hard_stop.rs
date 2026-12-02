//! A hard stop in a player's run (`ffx_host::hardstop`, docs/player.md,
//! "When the game stops by itself"): the real `ffx-rust` program, started
//! as a player starts it, is made to hit one on purpose
//! (`FFX_HARDSTOP_FORCE`, feature `hardstop-test`, never in a release),
//! and a run of the harness or of a development command line is made to
//! hit the same one. Needs `FFX_GAME_DIR` (skips without it) and the build
//! without Unicorn, where the forced call of an address with no Rust side
//! is the real [`ffx_host::Error::Unported`]:
//!
//! ```text
//! cargo test --release --no-default-features --features hardstop-test \
//!     -p ffx-host --test hard_stop
//! ```

#![cfg(all(not(feature = "dev-unicorn"), feature = "hardstop-test"))]

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// The user name the run sees (`USERNAME`): the report must not carry it.
const USER: &str = "zed-test-user";

struct Run {
    code: Option<i32>,
    stderr: String,
    reports: Vec<PathBuf>,
}

fn game() -> Option<PathBuf> {
    let Some(dir) = std::env::var_os("FFX_GAME_DIR") else {
        eprintln!("FFX_GAME_DIR is not set; skipping");
        return None;
    };
    Some(PathBuf::from(dir))
}

fn scratch(tag: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("hard-stop-{tag}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

/// `ffx-rust` with `args` and `env` in a scratch folder named `tag`, on the
/// headless platform and the null device, ended after 4 minutes at the most
/// (killed by its process id).
fn run(game: &Path, tag: &str, args: &[&str], env: &[(&str, &str)]) -> Run {
    let dir = scratch(tag);
    let reports = dir.join("reports");
    std::fs::create_dir_all(&reports).unwrap();
    // the user's name is in the home folder's path, as it is in a real one
    let home = dir.join(USER).join("home");
    std::fs::create_dir_all(&home).unwrap();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ffx-rust"));
    cmd.args(args)
        .env("FFX_GAME_DIR", game)
        .env("FFX_HOST_PLATFORM", "headless")
        .env("FFX_HOST_GFX", "null")
        .env("FFX_RUST_AUDIO_OUT", "0")
        .env("FFX_CRASH_REPORT_DIR", &reports)
        .env("FFX_HARDSTOP_AFTER", "50")
        .env("USERPROFILE", &home)
        .env("HOME", &home)
        .env("USERNAME", USER)
        .env("FFX_HARNESS_HOME", &home)
        .env_remove("FFX_HARNESS")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().unwrap();
    let pid = child.id();
    let err = child.stderr.take().unwrap();
    let reader = std::thread::spawn(move || {
        use std::io::Read as _;
        let mut s = String::new();
        let _ = std::io::BufReader::new(err).read_to_string(&mut s);
        s
    });
    let t = Instant::now();
    let code = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st.code();
        }
        if t.elapsed() > Duration::from_secs(240) {
            eprintln!("killing process {pid}");
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(200));
    };
    let stderr = reader.join().unwrap();
    let mut found: Vec<PathBuf> = std::fs::read_dir(&reports)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    found.sort();
    Run {
        code,
        stderr,
        reports: found,
    }
}

/// The text the headless platform prints for the message box when no save
/// write was open.
const BOX: &str = "Your saves are safe";

/// What the box says when the run's file table is gone (a panic that
/// leaves the run).
const BOX_UNKNOWN: &str = "could not check whether a save was being written";

fn exit_code() -> i32 {
    i32::from(ffx_host::hardstop::EXIT_CODE)
}

#[test]
fn a_players_run_that_hits_an_unported_call_reports_it_and_exits_with_its_own_code() {
    let Some(game) = game() else { return };
    let r = run(&game, "player", &[], &[("FFX_HARDSTOP_FORCE", "unported")]);
    assert_eq!(r.code, Some(exit_code()), "{}", r.stderr);
    assert_eq!(r.reports.len(), 1, "{:?}\n{}", r.reports, r.stderr);
    let text = std::fs::read_to_string(&r.reports[0]).unwrap();
    for want in [
        "ffx-rust hard stop report",
        "an unported function of FFX.exe was called: address 0x0094b030",
        "Unported function: 0x0094b030",
        "called from Phyre_PTimerWin32_GetTime",
        "Version: ffx-rust ",
        "Map id: ",
        "Story progress: ",
        "Resolution: ",
        "Last ",
    ] {
        assert!(text.contains(want), "{want:?} missing in\n{text}");
    }
    assert!(
        !text.contains(USER),
        "the user's name is in the report:\n{text}"
    );
    assert!(
        !text.contains(game.to_str().unwrap()),
        "the game folder is in the report:\n{text}"
    );
    // the main thread failed with the file table at hand: a checked claim
    assert!(
        text.contains("Saves: no save or settings write was in progress"),
        "{text}"
    );
    // the player is told once, with the report's place
    assert_eq!(r.stderr.matches(BOX).count(), 1, "{}", r.stderr);
    assert!(
        r.stderr.contains("Missing: ") && r.stderr.contains("(0x0094b030)"),
        "{}",
        r.stderr
    );
    assert!(
        r.stderr
            .contains(r.reports[0].file_name().unwrap().to_str().unwrap()),
        "{}",
        r.stderr
    );
}

#[test]
fn a_players_run_that_panics_in_a_port_reports_the_panic_and_its_backtrace() {
    let Some(game) = game() else { return };
    let r = run(&game, "panic", &[], &[("FFX_HARDSTOP_FORCE", "panic")]);
    assert_eq!(r.code, Some(exit_code()), "{}", r.stderr);
    assert_eq!(r.reports.len(), 1, "{:?}\n{}", r.reports, r.stderr);
    let text = std::fs::read_to_string(&r.reports[0]).unwrap();
    // the port's panic is caught by the executor: a failed main thread,
    // with the panic hook's note and backtrace beside it
    assert!(
        text.contains("the game thread failed: port inputGetCurTime panicked: forced hard stop"),
        "{text}"
    );
    assert!(
        text.contains("Rust panic on thread") && text.contains("hardstop.rs"),
        "{text}"
    );
    assert!(!text.contains(USER), "{text}");
    // the file table is at hand: a checked claim
    assert!(
        text.contains("Saves: no save or settings write was in progress"),
        "{text}"
    );
    assert_eq!(r.stderr.matches(BOX).count(), 1, "{}", r.stderr);
}

#[test]
fn a_panic_that_leaves_the_run_reports_it_and_does_not_call_the_saves_safe() {
    let Some(game) = game() else { return };
    let r = run(&game, "unwind", &[], &[("FFX_HARDSTOP_FORCE", "unwind")]);
    assert_eq!(r.code, Some(exit_code()), "{}", r.stderr);
    assert_eq!(r.reports.len(), 1, "{:?}\n{}", r.reports, r.stderr);
    let text = std::fs::read_to_string(&r.reports[0]).unwrap();
    assert!(
        text.contains("internal error (a Rust panic) on thread main: forced unwind"),
        "{text}"
    );
    assert!(
        text.contains("Rust panic on thread") && text.contains("hardstop.rs"),
        "{text}"
    );
    assert!(!text.contains(USER), "{text}");
    // the file table went with the unwind: no claim about the saves
    assert!(text.contains("Saves: could not check"), "{text}");
    assert_eq!(r.stderr.matches(BOX_UNKNOWN).count(), 1, "{}", r.stderr);
    assert!(!r.stderr.contains(BOX), "{}", r.stderr);
}

#[test]
fn a_harness_run_keeps_its_behavior_no_report_no_box_exit_code_0() {
    let Some(game) = game() else { return };
    // a free port for the harness (it only needs to bind)
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
        .to_string();
    let r = run(
        &game,
        "harness",
        &[],
        &[
            ("FFX_HARDSTOP_FORCE", "unported"),
            ("FFX_HARNESS", &port),
            ("FFX_HARNESS_FAST", "1"),
        ],
    );
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(r.reports.is_empty(), "{:?}", r.reports);
    assert!(!r.stderr.contains(BOX), "{}", r.stderr);
    assert!(!r.stderr.contains("hard stop:"), "{}", r.stderr);
}

#[test]
fn a_development_run_with_arguments_keeps_its_behavior_too() {
    let Some(game) = game() else { return };
    let r = run(
        &game,
        "dev",
        &["--gfx-null", "--budget", "200"],
        &[("FFX_HARDSTOP_FORCE", "unported")],
    );
    assert_eq!(r.code, Some(0), "{}", r.stderr);
    assert!(r.reports.is_empty(), "{:?}", r.reports);
    assert!(!r.stderr.contains(BOX), "{}", r.stderr);
}
