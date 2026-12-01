//! The Windows Steam bridge against the real client, using read operations only.
//! No achievement/stat setters, stores, resets, restarts, or overlay calls.
//!
//! ```text
//! steam-probe.exe --exports [DLL]       # resolve exports, never initialize Steam
//! steam-probe.exe [DLL] --exports       # the same operation, regardless of order
//! steam-probe.exe [--dll DLL]           # initialize Steam and verify reads
//! ```
//!
//! An explicit DLL overrides `FFX_STEAM_API`; otherwise `steam_api64.dll` is used.
//! Unknown/duplicate arguments fail before loading a DLL. Run live checks from
//! scratch, with Steam already logged on and `SteamAppId=359870` (or a scratch
//! `steam_appid.txt`), never from the game folder. Initialization may affect Steam
//! session/presence metadata even though this probe does not write game stats.
//! `FFX_GAME_DIR` reads all 34 API names from FFX.exe; if absent, two known names
//! are tested. An explicitly configured but unreadable image fails the probe.

#[cfg(any(windows, test))]
use std::ffi::OsString;
#[cfg(any(windows, test))]
use std::path::PathBuf;

#[cfg(any(windows, test))]
#[derive(Debug, PartialEq, Eq)]
struct Options {
    exports_only: bool,
    help: bool,
    path: PathBuf,
}

/// Pure parsing: inspect every argument before any library/account operation.
#[cfg(any(windows, test))]
fn parse_args(
    args: impl IntoIterator<Item = OsString>,
    environment_path: Option<OsString>,
) -> Result<Options, String> {
    let args: Vec<_> = args.into_iter().collect();
    if args.len() == 1 && (args[0] == "--help" || args[0] == "-h") {
        return Ok(Options {
            exports_only: false,
            help: true,
            path: PathBuf::new(),
        });
    }
    let mut path = None;
    let mut exports_only = false;
    let mut positional_only = false;
    let mut words = args.into_iter();
    while let Some(word) = words.next() {
        if !positional_only {
            match word.to_str() {
                Some("--exports") if !exports_only => {
                    exports_only = true;
                    continue;
                }
                Some("--dll") => {
                    if path.is_some() {
                        return Err("specify only one DLL path".into());
                    }
                    let value = words.next().ok_or("--dll requires a path")?;
                    if value.is_empty() || value.to_string_lossy().starts_with('-') {
                        return Err("--dll requires a non-option path".into());
                    }
                    path = Some(PathBuf::from(value));
                    continue;
                }
                Some("--") => {
                    positional_only = true;
                    continue;
                }
                _ if word.to_string_lossy().starts_with('-') => {
                    return Err(format!("unknown or duplicate option {word:?}"));
                }
                _ => {}
            }
        }
        if word.is_empty() || path.is_some() {
            return Err("specify only one nonempty DLL path".into());
        }
        path = Some(PathBuf::from(word));
    }
    let path = path
        .or_else(|| environment_path.map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("steam_api64.dll"));
    if path.as_os_str().is_empty() {
        return Err("FFX_STEAM_API must not be empty".into());
    }
    Ok(Options {
        exports_only,
        help: false,
        path,
    })
}

/// Windows UserStatsReceived_t is 24 bytes, including its padding.
#[cfg(any(windows, test))]
fn check_stats_received(data: &[u8], expected_app: u64) -> Result<(u64, u32), String> {
    if data.len() != 0x18 {
        return Err(format!(
            "UserStatsReceived_t has {} bytes; expected 24",
            data.len()
        ));
    }
    let game = u64::from_le_bytes(data[..8].try_into().map_err(|_| "invalid game id")?);
    let result = u32::from_le_bytes(data[8..12].try_into().map_err(|_| "invalid stats result")?);
    if game != expected_app || result != 1 {
        return Err(format!(
            "UserStatsReceived_t game id {game}, result {result}; expected {expected_app}, 1"
        ));
    }
    Ok((game, result))
}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
    let options = match parse_args(
        std::env::args_os().skip(1),
        std::env::var_os("FFX_STEAM_API"),
    ) {
        Ok(options) => options,
        Err(error) => {
            eprintln!("steam-probe: {error}");
            return std::process::ExitCode::from(2);
        }
    };
    if options.help {
        println!(
            "Usage: steam-probe.exe [--exports] [--dll DLL | DLL]\nOptions may appear before or after the positional DLL. --exports never initializes Steam."
        );
        return std::process::ExitCode::SUCCESS;
    }
    match windows_probe::run(&options) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("steam-probe: {error}");
            std::process::ExitCode::from(3)
        }
    }
}

#[cfg(windows)]
mod windows_probe {
    use super::{Options, check_stats_received};
    use ffx_host::platform::windows::steam::Dll;
    use ffx_host::steam::{APP_ID, Backend, Call, Iface, Reply};
    use std::ffi::CString;
    use std::io::Write;
    use std::time::{Duration, Instant};

    /// Created only for live mode, before attempting initialization. A failed
    /// Dll::init can follow successful low-level init (e.g. null SteamClient),
    /// so also shut down after a failed attempt. No callback outlives the session.
    struct Session<'a> {
        dll: &'a mut Dll,
        registered: bool,
    }

    impl Drop for Session<'_> {
        fn drop(&mut self) {
            if self.registered {
                self.dll.unregister(1);
                let _ = writeln!(std::io::stdout(), "UnregisterCallback(1101)");
            }
            self.dll.shutdown();
            let _ = writeln!(std::io::stdout(), "SteamAPI_Shutdown");
        }
    }

    pub fn run(options: &Options) -> Result<(), String> {
        // Validate explicitly requested executable coverage before account init.
        let names = if options.exports_only {
            Vec::new()
        } else {
            names()?
        };
        let mut dll = Dll::load(&options.path)?;
        println!(
            "loaded {}: every export the bridge calls found",
            options.path.display()
        );
        if options.exports_only {
            println!("PASS exports-only; SteamAPI_Init was not called");
            return Ok(());
        }
        let mut session = Session {
            dll: &mut dll,
            registered: false,
        };
        session.dll.init()?;
        verify(&mut session, &names)?;
        // Drop performs unregister + shutdown before a successful process exit.
        drop(session);
        println!(
            "PASS read-only Steam handshake and {} achievement queries",
            names.len()
        );
        Ok(())
    }

    fn verify(session: &mut Session<'_>, names: &[String]) -> Result<(), String> {
        let missing: Vec<_> = Iface::ALL
            .into_iter()
            .filter_map(|iface| {
                let served = session.dll.has(iface);
                println!(
                    "{}: {}",
                    iface.version(),
                    if served { "served" } else { "NOT served" }
                );
                (!served).then_some(iface.version())
            })
            .collect();
        if !missing.is_empty() {
            return Err(format!(
                "required Steam interfaces missing: {}",
                missing.join(", ")
            ));
        }
        let app = session.dll.call(&Call::GetAppId);
        println!("GetAppID: {app:?}");
        if app != Reply::U32(APP_ID) {
            return Err(format!("GetAppID must return {APP_ID}, got {app:?}"));
        }
        let logged_on = session.dll.call(&Call::LoggedOn);
        println!("BLoggedOn: {logged_on:?}");
        if logged_on != Reply::Bool(true) {
            return Err("BLoggedOn did not return true".into());
        }
        let (flags, id) = session.dll.register(1, 1101, 0x18, 0);
        session.registered = true;
        println!("RegisterCallback(1101): flags {flags:#x}, id {id}");
        if flags & 1 == 0 || id != 1101 {
            return Err("UserStatsReceived_t callback was not registered".into());
        }
        let requested = session.dll.call(&Call::RequestCurrentStats);
        println!("RequestCurrentStats: {requested:?}");
        if requested != Reply::Bool(true) {
            return Err("RequestCurrentStats did not return true".into());
        }
        let start = Instant::now();
        let received = loop {
            if let Some(event) = session
                .dll
                .run_callbacks()
                .into_iter()
                .find(|event| event.id == 1101 && event.guest == 1)
            {
                break event;
            }
            if start.elapsed() >= Duration::from_secs(15) {
                return Err("no UserStatsReceived_t within 15 s".into());
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let (game, result) = check_stats_received(&received.data, u64::from(APP_ID))?;
        println!(
            "UserStatsReceived_t after {:?}: game id {game}, result {result} (1 = OK)",
            start.elapsed()
        );
        for name in names {
            let api_name =
                CString::new(name.as_str()).map_err(|_| "achievement name contains NUL")?;
            let achieved = session.dll.call(&Call::GetAchievement(api_name.clone()));
            if !matches!(achieved, Reply::Achievement(true, Some(_))) {
                return Err(format!("GetAchievement({name}) failed: {achieved:?}"));
            }
            let title = attribute(session.dll, &api_name, "name")?;
            let description = attribute(session.dll, &api_name, "desc")?;
            println!("{name}: {achieved:?} {title:?} - {description}");
        }
        Ok(())
    }

    fn attribute(dll: &mut Dll, name: &CString, key: &str) -> Result<String, String> {
        let key_c = CString::new(key).map_err(|_| "attribute key contains NUL")?;
        match dll.call(&Call::GetAchievementDisplayAttribute(name.clone(), key_c)) {
            Reply::Text(Some(bytes)) if !bytes.is_empty() => String::from_utf8(bytes)
                .map_err(|_| format!("achievement attribute {key} is not valid UTF-8")),
            reply => Err(format!(
                "GetAchievementDisplayAttribute({name:?}, {key}) failed: {reply:?}"
            )),
        }
    }

    /// No silent downgrade when an explicitly configured image cannot be read.
    fn names() -> Result<Vec<String>, String> {
        let Some(dir) = std::env::var_os("FFX_GAME_DIR") else {
            println!("achievement_names: two known API names (FFX_GAME_DIR unset)");
            return Ok(vec![
                "ACH_COMPLETION_OF_FFX".into(),
                "ACH_A_JOURNEY_CATALYST".into(),
            ]);
        };
        let path = std::path::Path::new(&dir).join("FFX.exe");
        let bytes = std::fs::read(&path).map_err(|error| format!("{}: {error}", path.display()))?;
        let pe = goblin::pe::PE::parse(&bytes).map_err(|error| format!("FFX.exe: {error}"))?;
        if pe.is_64 {
            return Err("achievement name table requires the original 32-bit Steam FFX.exe".into());
        }
        let base = u32::try_from(pe.image_base).map_err(|_| "FFX.exe image base exceeds u32")?;
        let at = |va: u32| -> Option<usize> {
            let rva = va.checked_sub(base)?;
            pe.sections.iter().find_map(|section| {
                let offset = rva.checked_sub(section.virtual_address)?;
                if offset >= section.size_of_raw_data {
                    return None;
                }
                let raw = section.pointer_to_raw_data.checked_add(offset)?;
                let raw = usize::try_from(raw).ok()?;
                (raw < bytes.len()).then_some(raw)
            })
        };
        let mut out = Vec::new();
        let mut unique = std::collections::HashSet::new();
        for index in 0..0x22 {
            let entry = at(0x00c3_5790 + index * 0x190 + 4)
                .ok_or("achievement record is outside FFX.exe")?;
            let pointer = bytes
                .get(entry..entry + 4)
                .ok_or("truncated achievement pointer")?;
            let pointer = u32::from_le_bytes(
                pointer
                    .try_into()
                    .map_err(|_| "invalid achievement pointer")?,
            );
            let start = at(pointer).ok_or("achievement name is outside FFX.exe")?;
            let tail = bytes
                .get(start..)
                .ok_or("invalid achievement name offset")?;
            let end = tail
                .iter()
                .take(128)
                .position(|&byte| byte == 0)
                .ok_or("achievement name lacks bounded terminator")?;
            let name = std::str::from_utf8(&tail[..end])
                .map_err(|_| "achievement API name is not UTF-8")?;
            if name.is_empty() || !unique.insert(name.to_owned()) {
                return Err("empty or duplicate achievement API name".into());
            }
            out.push(name.to_owned());
        }
        println!("achievement_names: {} from {}", out.len(), path.display());
        Ok(out)
    }
}

#[cfg(not(windows))]
fn main() -> std::process::ExitCode {
    eprintln!("steam-probe: steam_api64.dll is Windows-only (build for x86_64-pc-windows-msvc)");
    std::process::ExitCode::from(2)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn parse(words: &[&str], environment: Option<&str>) -> Result<Options, String> {
        parse_args(
            words.iter().map(|word| OsString::from(*word)),
            environment.map(OsString::from),
        )
    }

    #[test]
    fn exports_is_independent_of_dll_option_order() {
        for words in [
            vec!["candidate.dll", "--exports"],
            vec!["--exports", "candidate.dll"],
            vec!["--dll", "candidate.dll", "--exports"],
            vec!["--exports", "--dll", "candidate.dll"],
        ] {
            let options = parse(&words, Some("different.dll")).unwrap();
            assert!(options.exports_only);
            assert_eq!(options.path, PathBuf::from("candidate.dll"));
        }
    }

    #[test]
    fn malformed_options_never_produce_an_execution_mode() {
        for words in [
            vec!["--unknown"],
            vec!["candidate.dll", "--unknown"],
            vec!["--exports", "--unknown"],
            vec!["--exports", "--exports"],
            vec!["a.dll", "b.dll"],
            vec!["--dll"],
            vec!["--dll", "--exports"],
            vec!["--help", "--exports"],
        ] {
            assert!(parse(&words, None).is_err(), "{words:?}");
        }
    }

    #[test]
    fn defaults_environment_help_and_explicit_path_are_distinct() {
        assert_eq!(
            parse(&[], None).unwrap().path,
            PathBuf::from("steam_api64.dll")
        );
        assert!(!parse(&[], None).unwrap().exports_only);
        assert_eq!(
            parse(&["--exports"], Some("env.dll")).unwrap().path,
            PathBuf::from("env.dll")
        );
        assert!(parse(&[], Some("")).is_err());
        assert!(parse(&["--help"], None).unwrap().help);
    }

    #[test]
    fn stats_callback_requires_exact_layout_app_and_success() {
        let mut data = [0_u8; 24];
        data[..8].copy_from_slice(&359_870_u64.to_le_bytes());
        data[8..12].copy_from_slice(&1_u32.to_le_bytes());
        assert_eq!(check_stats_received(&data, 359_870), Ok((359_870, 1)));
        assert!(check_stats_received(&data[..12], 359_870).is_err());
        assert!(check_stats_received(&data, 480).is_err());
        data[8..12].copy_from_slice(&2_u32.to_le_bytes());
        assert!(check_stats_received(&data, 359_870).is_err());
    }
}
