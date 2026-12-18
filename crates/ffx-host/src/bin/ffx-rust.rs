//! `ffx-rust`: runs FFX without loading `FFX.exe` (docs/host.md).
//!
//! ```text
//! ffx-rust [--game-dir DIR] [--sym FILE] [--budget SECONDS] [--cover]
//!          [--lenient] [--count] [--stop-at DLL!name]... [--no-dlls]
//!          [--documents DIR] [--profile FILE] [--routes FILE] [--ports FILE]
//!          [--gfx-out DIR] [--gfx-null] [--presents N] [--replay FILE]
//!          [--audio-wav FILE] [--clock real|virtual] [--skip-opening]
//!          [--speed X]
//! ```
//!
//! `--skip-opening` ends the start-up logos on their first frame on the
//! real clock too, as the virtual clock does (`Options::skip_opening`): a
//! build without Ruffle (no `swf` feature) never gets the movie's end
//! otherwise, and a player's run on the real clock stays in the start-up
//! loop.
//!
//! The clock (docs/host.md, "The clock"): the real one, as `FFX.exe`
//! runs (the frame limiter holds 30 updates a second), for a player's run
//! (no harness, a window) and a harness game outside fast mode (a
//! `realtime` replay: no `FFX_HARNESS_FAST=1`); the virtual one (as fast as
//! the host goes) for fast-mode harness games, `--replay`, and runs on the
//! null device without the harness. `--clock` (else `FFX_HOST_CLOCK`)
//! picks one. `--speed X` (else `FFX_HOST_SPEED`) runs the real clock X
//! times as fast, 0.25 to 8, for debugging (`Options::speed`; docs/host.md
//! "Game speed").
//!
//! `FFX_HOST_GFX=null` picks the null device as `--gfx-null` does (harness
//! runs pass no arguments); `FFX_HOST_GFX=wgpu` the wgpu back end
//! (docs/host.md, "The wgpu back end"), on the platform's window or
//! offscreen.
//!
//! Under the test harness (`FFX_HARNESS=<port>`, docs/harness.md "Two
//! processes") it serves the harness protocol, takes its Documents folder
//! from `FFX_HARNESS_HOME` and runs until the test quits it.
//! `--audio-wav` (else `FFX_AUDIO_WAV`) writes the mix to a WAV file and
//! the harness's `audiomark`s to `<file>.marks` beside it.
//!
//! `--documents` is the folder the game sees as its documents folder
//! (`GameSetting.ini`, the saves; written to). `--profile` writes every
//! function that ran in Unicorn with its calls and time (`--cover`
//! implied; the calls from Rust into Unicorn by target go beside it,
//! `x.profile.tsv` → `x.entries.tsv`; under the harness the file is written at the test's `quit`,
//! which ends the process before this program's report); `--routes` where
//! each import went (Rust, DLL, missing); `--ports` every port that ran,
//! with its calls. `--sym` defaults to `FFX_HOST_SYM`, else
//! `symbols/ffx.sym`, else `ffx.sym` beside the executable.
//!
//! The game directory defaults to `FFX_GAME_DIR`, then the directory of
//! this executable. The run's report goes to stdout. Development build:
//! functions without a port run in Unicorn from the player's `FFX.exe`.
//!
//! Started with no arguments outside the harness, it is a player's run
//! (`ffx_host::player`; docs/host.md, "A player's run"): the game folder
//! is `FFX_GAME_DIR`, else the current folder or this executable's when
//! it holds `FFX.exe`, else Steam's install of the game; the documents
//! folder the original uses (Linux: the game's Proton prefix, else a
//! folder of our own); `SteamAppId` set when Steam didn't set it; no time
//! limit. Problems show in a message box.

// No console window of its own on Windows: a player's start (Explorer,
// the launcher, Steam) shows the game alone; a start from a terminal
// prints there (`platform::windows::attach_console`).
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

/// A player's run: no arguments, not under the harness.
fn player() -> bool {
    std::env::args_os().len() <= 1 && std::env::var_os("FFX_HARNESS").is_none()
}

/// The program on the platform its system gives a player
/// (`ffx_host::platform::run_main`: off Windows on a desktop the native
/// platform, whose event loop takes this, the main, thread and runs
/// [`run`] on another).
fn main() -> ExitCode {
    #[cfg(windows)]
    {
        ffx_host::platform::windows::attach_console();
        // a start with no console and no handles (a double-click, the
        // launcher) leaves its report in ffx-rust.log beside the program
        if player() {
            let log = ffx_host::platform::windows::log_to_file_when_silent();
            // a failure in native code would end the run with no word
            ffx_host::platform::windows::report_native_failures(log);
        }
    }
    if player() && std::env::var_os("SteamAppId").is_none_or(|v| v.is_empty()) {
        // SAFETY: the first thing the process does: no other thread exists
        // to read the environment.
        unsafe { std::env::set_var("SteamAppId", ffx_host::player::STEAM_APP_ID) };
    }
    ffx_host::platform::run_main(guarded)
}

/// [`run`], with a panic that leaves it in a player's run reported as a
/// hard stop (`ffx_host::hardstop`): a report file, a message box and
/// `hardstop::EXIT_CODE`. Any other run lets the panic go on, as before.
fn guarded() -> ExitCode {
    match std::panic::catch_unwind(run) {
        Ok(code) => code,
        Err(payload) => {
            if ffx_host::hardstop::armed() {
                let kind = ffx_host::hardstop::panic_kind(payload.as_ref());
                ffx_host::hardstop::finish(&kind, &ffx_host::hardstop::Facts::default());
                return ExitCode::from(ffx_host::hardstop::EXIT_CODE);
            }
            std::panic::resume_unwind(payload)
        }
    }
}

#[allow(clippy::too_many_lines)] // the argument loop and the report
fn run() -> ExitCode {
    let player = player();
    let mut args = std::env::args().skip(1);
    let mut game: Option<PathBuf> = std::env::var_os("FFX_GAME_DIR").map(PathBuf::from);
    let mut sym: Option<PathBuf> = None;
    let mut budget: Option<Duration> = None;
    let mut cover = false;
    let mut lenient = false;
    let mut count = false;
    let mut stops = Vec::new();
    let mut opts = ffx_host::Options::default();
    // `FFX_HOST_GFX=null`: the null device, as `--gfx-null` (for harness
    // runs, which pass no arguments: a hang bisected to the real device)
    if std::env::var("FFX_HOST_GFX").is_ok_and(|v| v == "wgpu") {
        opts.gfx.backend = ffx_host::gfx::Choice::Wgpu;
    }
    if std::env::var("FFX_HOST_GFX").is_ok_and(|v| v == "null") {
        opts.gfx.backend = ffx_host::gfx::Choice::Null;
    }
    let mut profile: Option<PathBuf> = None;
    let mut routes: Option<PathBuf> = None;
    let mut ports: Option<PathBuf> = None;
    let mut gfx_out: Option<PathBuf> = None;
    let mut replay: Option<PathBuf> = None;
    let mut audio_wav: Option<PathBuf> = None;
    opts.speed = std::env::var("FFX_HOST_SPEED")
        .ok()
        .and_then(|v| v.parse::<f64>().ok());
    let mut clock: Option<String> = std::env::var("FFX_HOST_CLOCK")
        .ok()
        .filter(|v| !v.is_empty());
    while let Some(a) = args.next() {
        match a.as_str() {
            "--game-dir" => game = args.next().map(PathBuf::from),
            "--sym" => sym = args.next().map(PathBuf::from).or(sym),
            "--budget" => {
                budget = args
                    .next()
                    .and_then(|s| s.parse().ok())
                    .map(Duration::from_secs_f64);
            }
            "--cover" => cover = true,
            "--lenient" => lenient = true,
            "--count" => count = true,
            "--stop-at" => stops.extend(args.next()),
            "--no-dlls" => opts.no_dlls = true,
            "--documents" => opts.documents = args.next().map(PathBuf::from),
            "--profile" => {
                profile = args.next().map(PathBuf::from);
                cover = true;
            }
            "--routes" => routes = args.next().map(PathBuf::from),
            "--ports" => ports = args.next().map(PathBuf::from),
            "--gfx-out" => gfx_out = args.next().map(PathBuf::from),
            "--replay" => replay = args.next().map(PathBuf::from),
            "--audio-wav" => audio_wav = args.next().map(PathBuf::from),
            "--clock" => clock = args.next(),
            "--gfx-null" => opts.gfx.backend = ffx_host::gfx::Choice::Null,
            "--skip-opening" => opts.skip_opening = true,
            "--speed" => {
                let Some(x) = args.next().and_then(|s| s.parse::<f64>().ok()) else {
                    eprintln!("--speed X: a number, 0.25 to 8");
                    return ExitCode::FAILURE;
                };
                opts.speed = Some(x);
            }
            "--presents" => {
                opts.gfx.stop_after_presents = args.next().and_then(|s| s.parse().ok());
            }
            other => {
                eprintln!("unknown argument {other}");
                return ExitCode::FAILURE;
            }
        }
    }
    let sym = sym
        .or_else(ffx_host::report::Symbols::locate)
        .unwrap_or_else(|| PathBuf::from("symbols/ffx.sym"));
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(PathBuf::from));
    let game = if player {
        let cwd = std::env::current_dir().ok();
        ffx_host::player::find_game(
            game,
            cwd.as_deref(),
            exe_dir.as_deref(),
            &ffx_host::player::steam_roots(),
        )
    } else {
        game.or_else(|| exe_dir.clone())
    };
    let Some(game) = game else {
        if player {
            ffx_host::platform::get().message_box(
                "ffx-rust",
                "FINAL FANTASY X/X-2 HD Remaster was not found.\n\nPut ffx-rust into the \
                 game folder (the one with FFX.exe), start it from there, or set \
                 FFX_GAME_DIR to that folder.",
                false,
            );
        } else {
            eprintln!("no game directory (--game-dir or FFX_GAME_DIR)");
        }
        return ExitCode::FAILURE;
    };
    if player && opts.documents.is_none() {
        opts.documents =
            ffx_host::player::documents(ffx_host::platform::get().documents_folder(), &game);
        // a first start has no settings file: the game would start in
        // Japanese; the system's language, as the launcher's Play does
        if let Some(d) = &opts.documents {
            let _ = ffx_host::player::write_first_language(d, ffx_host::player::system_language());
        }
    }
    // the draw recording only when it will be written (it grows by every
    // frame's draws)
    opts.gfx.no_record = gfx_out.is_none()
        && std::env::var("FFX_HOST_GFX_RECORD")
            .ok()
            .is_none_or(|v| v != "1");
    // what the harness's scene-gate captures need (`gfxcapture ... hash
    // frames N now`; crate::gfx::gate)
    opts.gfx.gate = std::env::var("FFX_HOST_GFX_CAPTURE").is_ok_and(|v| v == "1");
    // the harness's sandbox (FFX_HARNESS_HOME) unless --documents says
    if opts.documents.is_none() {
        opts.documents = ffx_host::harness::home();
    }
    // a harness game runs until the test quits it
    let harness = std::env::var_os("FFX_HARNESS").is_some();
    let fast = std::env::var("FFX_HARNESS_FAST").is_ok_and(|v| v == "1");
    let null = matches!(opts.gfx.backend, ffx_host::gfx::Choice::Null);
    opts.real_clock = match clock.as_deref() {
        Some("real") => true,
        Some("virtual") => false,
        Some(other) => {
            eprintln!("--clock {other}: real or virtual");
            return ExitCode::FAILURE;
        }
        None if harness => !fast,
        None => replay.is_none() && !null,
    };
    // a harness game runs a week, a player's run a year (no time limit);
    // development runs stop after a minute unless --budget says
    let budget = budget.unwrap_or(Duration::from_secs(if harness {
        7 * 86_400
    } else if player {
        365 * 86_400
    } else {
        60
    }));
    let t = Instant::now();
    let mut table = ffx_host::ports::table();
    // the mods (docs/mods.md): beside this program and in the game
    // folder. The Windows launch wrapper passes paths and a budget, so
    // it marks its child to use the same mod defaults as a direct start.
    let mut mod_roots: Vec<PathBuf> = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("mods")))
        .into_iter()
        .collect();
    if !mod_roots.contains(&game.join("mods")) {
        mod_roots.push(game.join("mods"));
    }
    // ffgriever's external file loader keeps its loose game files in
    // `data/mods` (docs/mods.md, "Using existing FFX mods")
    let loose = game.join("data").join("mods");
    if !mod_roots.contains(&loose) {
        mod_roots.push(loose);
    }
    let launcher_defaults = std::env::var_os("FFX_LAUNCH_DEFAULT_MODS").is_some_and(|v| v == "1");
    let player_run =
        ffx_host::fixes::is_player_run(player || launcher_defaults, harness, replay.is_some());
    // ffx-launch's start (FFX_LAUNCH_DEFAULT_MODS=1) is a player's run too,
    // so quitting opens the launcher again there as well
    if player_run {
        ffx_host::player::mark_run();
    }
    let selection = ffx_host::mods::Selection::from_env(player_run);
    // mods.toml and the mods' settings beside GameSetting.ini
    let settings = opts.documents.as_deref().map(|d| {
        let sq = ffx_host::files::child(d, "SQUARE ENIX");
        ffx_host::files::child(&sq, "FINAL FANTASY X&X-2 HD Remaster")
    });
    // a player's run reports a hard stop (docs/player.md): a report file
    // beside the executable (else the game folder, the settings folder, the
    // temporary one), a message box, exit code `hardstop::EXIT_CODE`
    if player_run {
        let mut dirs: Vec<PathBuf> = exe_dir.iter().cloned().collect();
        dirs.push(game.clone());
        dirs.extend(settings.clone());
        let mut private = vec![(game.clone(), "<game>")];
        private.extend(exe_dir.clone().map(|d| (d, "<program folder>")));
        private.extend(opts.documents.clone().map(|d| (d, "<documents>")));
        ffx_host::hardstop::arm(&dirs, &private);
    }
    // the play log's header (build, system, game files): a tester's log
    ffx_host::playlog::header(&game, &std::env::args().skip(1).collect::<Vec<_>>());
    // the game fixes (docs/fixes.md): on in a player's run whatever mods
    // run; off in the harness and replays unless FFX_FIXES says
    ffx_host::fixes::load(&mod_roots, settings.as_deref(), player_run);
    // the voice language (docs/voice-language.md): GameSetting.ini in a
    // player's run, FFX_VOICE_LANGUAGE in any; else the text's, as the original
    ffx_host::voice::load(settings.as_deref(), player_run);
    // the graphics API (docs/host.md): GameSetting.ini in a player's run,
    // FFX_HOST_GFX and FFX_HOST_WGPU_BACKEND in any
    ffx_host::graphics_api::load(settings.as_deref(), player_run, &mut opts.gfx.backend);
    // restored content (docs/restored-content.md): off unless the player
    // turned it on (or FFX_RESTORED names it)
    ffx_host::restored::load(&mod_roots, settings.as_deref(), player_run);
    let mods = ffx_host::mods::setup(&mut table, &mod_roots, settings.as_deref(), &selection);
    // VR's world/UI split (crate::gfx::split): its hooks when a mod asked
    // for VR in its Load or FFX_XR=split
    ffx_host::gfx::split::register(&mut table);
    // the mods' overlay (F8 window, their corner text and keys) in runs
    // with mods that show a player the game: no harness, no replay
    if ffx_host::overlay::wanted(mods.runs_other_mods(), harness, replay.is_some()) {
        let found = ffx_host::mods::discover(&mod_roots);
        ffx_host::overlay::init(&found, &mods.mods, settings.as_deref());
    }
    ffx_host::hardstop::set_mods(&mods.mods.iter().map(|m| m.id.clone()).collect::<Vec<_>>());
    let mut exec = match ffx_host::boot_opts(&game.join("FFX.exe"), table, &opts) {
        Ok(e) => e,
        Err(e) => {
            if ffx_host::hardstop::armed() {
                let kind = ffx_host::hardstop::Kind::Host(format!(
                    "the game could not start from {}: {e}",
                    game.display()
                ));
                ffx_host::hardstop::finish(&kind, &ffx_host::hardstop::Facts::before_start());
                eprintln!("boot: {e}");
                return ExitCode::from(ffx_host::hardstop::EXIT_CODE);
            }
            if player {
                ffx_host::platform::get().message_box(
                    "ffx-rust",
                    &format!("The game could not start from {}:\n\n{e}", game.display()),
                    false,
                );
            }
            eprintln!("boot: {e}");
            return ExitCode::FAILURE;
        }
    };
    #[cfg(feature = "hardstop-test")]
    ffx_host::hardstop::force::unwind_if_forced();
    if mods.runs_other_mods() {
        ffx_host::mods::dotnet::booted(&mut exec);
    }
    if let Err(e) = ffx_host::harness::start(exec.shared()) {
        eprintln!("harness: {e}");
        return ExitCode::FAILURE;
    }
    // the per-edge call counters (FFX_HOST_EDGE_PROF; the harness's `edgeprof`)
    ffx_host::edge_prof::init_from_env();

    // the per-import counters (FFX_HOST_IMPORT_PROF; the harness's `importprof`)
    ffx_host::import_prof::init_from_env();
    // the sampler (FFX_HOST_SAMPLE; the harness's `sample reset|stop`)
    if harness {
        ffx_host::sample::start_global(exec.shared());
    }
    if harness && let Some(p) = &profile {
        // the test's `quit` ends the process: the profile is written there
        let abs = |p: &PathBuf| std::path::absolute(p).unwrap_or_else(|_| p.clone());
        ffx_host::harness::profile_at_quit(abs(p), abs(&sym));
    }
    if cover && let Err(e) = exec.cover() {
        eprintln!("cover: {e}");
    }
    for s in &stops {
        exec.stop_at(s);
    }
    exec.set_budget(budget);
    // the audio capture: `--audio-wav`, or the harness's `FFX_AUDIO_WAV`
    // (a Windows path, as `tools/run-game.sh` passes it), with its marks
    // file beside it (docs/harness.md, "Audio capture")
    let audio_wav = audio_wav.or_else(|| {
        std::env::var_os("FFX_AUDIO_WAV")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    });
    if let Some(w) = &audio_wav
        && let Err(e) = exec.shared().audio.capture(w)
    {
        eprintln!("audio capture {}: {e}", w.display());
    }
    if let Some(p) = &replay {
        match std::fs::read_to_string(p) {
            Ok(text) => {
                let mut script = ffx_host::replay::Script::new(&text);
                script.stop_when_done = true;
                if let Ok(mut s) = exec.shared().clock.script.lock() {
                    *s = Some(script);
                }
            }
            Err(e) => {
                eprintln!("replay {}: {e}", p.display());
                return ExitCode::FAILURE;
            }
        }
    }
    exec.set_lenient(lenient);
    if count && let Err(e) = exec.count_instructions() {
        eprintln!("count: {e}");
    }
    // what ended the run: a failure of the main game thread is a hard stop
    let (outcome, hard) = match exec.run_entry() {
        Ok(ffx_host::exec::Stop::Failed(why, eip)) => (
            format!("{}", ffx_host::exec::Stop::Failed(why.clone(), eip)),
            Some(ffx_host::hardstop::Kind::from_failure(&why, eip)),
        ),
        Ok(stop) => (format!("{stop}"), None),
        Err(e) => (
            format!("error: {e}"),
            Some(ffx_host::hardstop::Kind::from_failure(&e.to_string(), 0)),
        ),
    };
    exec.join_threads(Duration::from_secs(2));
    let syms = ffx_host::report::Symbols::read(&sym);
    println!("{}", ffx_host::report::text(&exec, &syms, &outcome));
    print!("{}", ffx_host::gfx::report(&exec));
    if let Some(dir) = gfx_out
        && let Err(e) = ffx_host::gfx::write(&exec, &dir)
    {
        eprintln!("gfx-out: {e}");
    }
    if let Some(p) = profile {
        let s = ffx_host::report::summary(&exec, &syms);
        if let Err(e) = std::fs::write(&p, ffx_host::report::profile_tsv(&s)) {
            eprintln!("profile: {e}");
        }
        let entries = ffx_host::report::entries_tsv(exec.shared(), &exec.all_profile(), &syms);
        if let Err(e) = std::fs::write(ffx_host::report::entries_path(&p), entries) {
            eprintln!("profile entries: {e}");
        }
    }
    if let Some(p) = routes
        && let Err(e) = std::fs::write(&p, ffx_host::report::routes(&exec))
    {
        eprintln!("routes: {e}");
    }
    if let Some(p) = ports
        && let Err(e) = std::fs::write(&p, ffx_host::report::ports_tsv(&exec))
    {
        eprintln!("ports: {e}");
    }
    ffx_host::hook_hits::flush();
    println!("wall: {:.3} s", t.elapsed().as_secs_f64());
    if count {
        println!(
            "instructions emulated (main thread): {}",
            exec.instructions()
        );
    }
    // a player's run that ended on a hard stop: the report, the box, the
    // distinct exit code (nothing happens in any other run)
    if let Some(kind) = hard
        && ffx_host::hardstop::finish(&kind, &ffx_host::hardstop::Facts::read(&exec)).is_some()
    {
        return ExitCode::from(ffx_host::hardstop::EXIT_CODE);
    }
    ExitCode::SUCCESS
}
