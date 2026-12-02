//! What the launcher asks the system: the player's language, the primary
//! display's modes, the documents folder, fonts, and starting programs.

use std::path::{Path, PathBuf};

/// The game's folder below the documents folder
/// (`InitGlobalConfig`: `SQUARE ENIX\FINAL FANTASY X&X-2 HD Remaster\`;
/// `FFX.exe` spells the first part `Square Enix`).
pub const SETTINGS_DIRS: [&str; 2] = ["SQUARE ENIX", "FINAL FANTASY X&X-2 HD Remaster"];
/// The settings file (`PathConfig`'s `<IniFile>`).
pub const SETTINGS_FILE: &str = "GameSetting.ini";

/// The language assumed when the file names none
/// (`GetUserDefaultLangID` on Windows; elsewhere the locale's
/// environment variables, `LC_ALL`, `LC_MESSAGES`, `LANG`, and on macOS
/// the first of `AppleLanguages`).
#[must_use]
pub fn default_language() -> &'static str {
    #[cfg(windows)]
    {
        // SAFETY: no arguments.
        let id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultLangID() };
        crate::settings::language_from_langid(id)
    }
    #[cfg(not(windows))]
    {
        for var in ["LC_ALL", "LC_MESSAGES", "LANG"] {
            if let Ok(v) = std::env::var(var)
                && !v.is_empty()
                && v != "C"
                && v != "POSIX"
                && !v.starts_with("C.")
            {
                return crate::settings::language_from_locale(&v);
            }
        }
        #[cfg(target_os = "macos")]
        if let Ok(out) = std::process::Command::new("defaults")
            .args(["read", "-g", "AppleLanguages"])
            .output()
        {
            let text = String::from_utf8_lossy(&out.stdout);
            if let Some(first) = text.split('"').nth(1) {
                return crate::settings::language_from_locale(first);
            }
        }
        "en"
    }
}

/// The primary display's modes as `WxH`, each once
/// (`RetriveMonitorResolutions`: `EnumDisplayDevices` until the primary
/// device, then `EnumDisplaySettings` on it). Off Windows: `None`, and the
/// caller offers what fits the monitor.
#[must_use]
pub fn display_modes() -> Option<Vec<String>> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Graphics::Gdi::{
            DEVMODEW, DISPLAY_DEVICE_PRIMARY_DEVICE, DISPLAY_DEVICEW, EnumDisplayDevicesW,
            EnumDisplaySettingsW,
        };
        // SAFETY: zeroed plain-data structures with their size set, as the
        // calls require.
        unsafe {
            let mut dev: DISPLAY_DEVICEW = std::mem::zeroed();
            dev.cb = u32::try_from(std::mem::size_of::<DISPLAY_DEVICEW>()).ok()?;
            let mut i = 0;
            while EnumDisplayDevicesW(std::ptr::null(), i, &raw mut dev, 0) != 0
                && dev.StateFlags & DISPLAY_DEVICE_PRIMARY_DEVICE == 0
            {
                i += 1;
            }
            let mut mode: DEVMODEW = std::mem::zeroed();
            mode.dmSize = u16::try_from(std::mem::size_of::<DEVMODEW>()).ok()?;
            let mut out: Vec<String> = Vec::new();
            let mut n = 0;
            while EnumDisplaySettingsW(dev.DeviceName.as_ptr(), n, &raw mut mode) != 0 {
                let s = format!("{}x{}", mode.dmPelsWidth, mode.dmPelsHeight);
                if !out.contains(&s) {
                    out.push(s);
                }
                n += 1;
            }
            Some(out)
        }
    }
    #[cfg(not(windows))]
    None
}

/// The modes a monitor of `w` × `h` can show, for systems without a mode
/// list: every known resolution that fits.
#[must_use]
pub fn modes_up_to(w: u32, h: u32) -> Vec<String> {
    crate::settings::RESOLUTIONS
        .iter()
        .filter(|r| {
            r.split_once('x')
                .and_then(|(a, b)| Some((a.parse::<u32>().ok()?, b.parse::<u32>().ok()?)))
                .is_some_and(|(a, b)| a <= w && b <= h)
        })
        .map(|r| (*r).to_owned())
        .collect()
}

/// The documents folder ffx-rust uses (`ffx_host::player::documents`):
/// Windows' (`SHGetFolderPathW(CSIDL_PERSONAL)`), else the game's Proton
/// prefix on Linux, else ffx-rust's own.
#[must_use]
pub fn documents(game: Option<&Path>) -> Option<PathBuf> {
    #[cfg(windows)]
    let platform = crate::shell::documents();
    #[cfg(not(windows))]
    let platform = None;
    match game {
        Some(g) => crate::player::documents(platform, g),
        None => platform.or_else(crate::player::own_documents),
    }
}

/// The settings file under `documents`, each folder matched without case
/// when it exists (ffx-rust matches them so off Windows), created with
/// the launcher's spelling when not (`SHCreateDirectory`).
#[must_use]
pub fn settings_path(documents: &Path, create: bool) -> PathBuf {
    let mut dir = documents.to_path_buf();
    for name in SETTINGS_DIRS {
        dir = crate::menu::child_ci(&dir, name).unwrap_or_else(|| dir.join(name));
    }
    if create {
        let _ = std::fs::create_dir_all(&dir);
    }
    crate::menu::child_ci(&dir, SETTINGS_FILE).unwrap_or_else(|| dir.join(SETTINGS_FILE))
}

/// The game folder ffx-rust would play (`ffx_host::player::find_game`).
#[must_use]
pub fn find_game() -> Option<PathBuf> {
    let cwd = std::env::current_dir().ok();
    let exe_dir = exe_dir();
    crate::player::find_game(
        std::env::var_os("FFX_GAME_DIR").map(PathBuf::from),
        cwd.as_deref(),
        exe_dir.as_deref(),
        &crate::player::steam_roots(),
    )
}

/// The launcher's own folder.
#[must_use]
pub fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
}

/// `ffx-rust` beside the launcher.
#[must_use]
pub fn ffx_rust() -> Option<PathBuf> {
    let name = if cfg!(windows) {
        "ffx-rust.exe"
    } else {
        "ffx-rust"
    };
    Some(exe_dir()?.join(name))
}

/// Starts `program` with `args` in `dir` (the launcher's `ShellExecute`
/// with no verb and `SW_SHOWNORMAL`; its working folder is the
/// launcher's, the game folder when Steam starts it).
///
/// # Errors
/// The system's reason, in its words, when the program can't start.
pub fn start(program: &Path, args: &[&str], dir: Option<&Path>) -> Result<(), String> {
    let mut cmd = std::process::Command::new(program);
    cmd.args(args);
    if let Some(d) = dir {
        cmd.current_dir(d);
    }
    if std::env::var_os("SteamAppId").is_none_or(|v| v.is_empty()) {
        cmd.env("SteamAppId", crate::player::STEAM_APP_ID);
    }
    cmd.spawn()
        .map(drop)
        .map_err(|e| format!("{}: {e}", program.display()))
}

/// A font file for each script the launcher shows: Latin (the dialog's
/// Microsoft Sans Serif or a look-alike, the menu's Arial and Arial Bold),
/// Japanese, Chinese and Korean. Only what this system has.
#[derive(Debug, Default)]
pub struct Fonts {
    pub sans: Option<PathBuf>,
    pub arial: Option<PathBuf>,
    pub arial_bold: Option<PathBuf>,
    pub cjk: Vec<PathBuf>,
}

fn first(paths: &[PathBuf]) -> Option<PathBuf> {
    paths.iter().find(|p| p.is_file()).cloned()
}

/// The system's fonts for [`Fonts`].
#[must_use]
pub fn fonts() -> Fonts {
    let p = |s: &str| PathBuf::from(s);
    if cfg!(windows) {
        let dir = std::env::var_os("WINDIR")
            .map_or_else(|| p("C:\\Windows"), PathBuf::from)
            .join("Fonts");
        let f = |n: &str| dir.join(n);
        Fonts {
            sans: first(&[f("micross.ttf"), f("arial.ttf")]),
            arial: first(&[f("arial.ttf")]),
            arial_bold: first(&[f("arialbd.ttf")]),
            cjk: [f("msgothic.ttc"), f("msyh.ttc"), f("malgun.ttf")]
                .into_iter()
                .filter(|x| x.is_file())
                .collect(),
        }
    } else if cfg!(target_os = "macos") {
        let s = "/System/Library/Fonts/Supplemental/";
        Fonts {
            sans: first(&[
                p(&format!("{s}Microsoft Sans Serif.ttf")),
                p(&format!("{s}Arial.ttf")),
            ]),
            arial: first(&[p(&format!("{s}Arial.ttf"))]),
            arial_bold: first(&[p(&format!("{s}Arial Bold.ttf"))]),
            cjk: [
                "/System/Library/Fonts/ヒラギノ角ゴシック W3.ttc",
                "/System/Library/Fonts/Hiragino Sans GB.ttc",
                "/System/Library/Fonts/AppleSDGothicNeo.ttc",
                "/System/Library/Fonts/Supplemental/AppleGothic.ttf",
            ]
            .iter()
            .map(|x| p(x))
            .filter(|x| x.is_file())
            .collect(),
        }
    } else {
        let roots = ["/usr/share/fonts", "/usr/local/share/fonts"];
        let find = |names: &[&str]| -> Option<PathBuf> {
            names
                .iter()
                .find_map(|n| roots.iter().find_map(|r| find_file(Path::new(r), n, 4)))
        };
        Fonts {
            sans: find(&["LiberationSans-Regular.ttf", "DejaVuSans.ttf"]),
            arial: find(&["LiberationSans-Regular.ttf", "Arimo-Regular.ttf"]),
            arial_bold: find(&[
                "LiberationSans-Bold.ttf",
                "Arimo-Bold.ttf",
                "DejaVuSans-Bold.ttf",
            ]),
            cjk: find(&[
                "NotoSansCJK-Regular.ttc",
                "NotoSansCJKjp-Regular.otf",
                "NotoSansCJK-VF.ttc",
                "wqy-zenhei.ttc",
                "wqy-microhei.ttc",
                "DroidSansFallbackFull.ttf",
            ])
            .into_iter()
            .collect(),
        }
    }
}

/// `name` somewhere under `dir`, at most `depth` folders down.
fn find_file(dir: &Path, name: &str, depth: u32) -> Option<PathBuf> {
    let entries: Vec<_> = std::fs::read_dir(dir).ok()?.flatten().collect();
    if let Some(e) = entries.iter().find(|e| e.file_name() == name) {
        return Some(e.path());
    }
    if depth == 0 {
        return None;
    }
    entries
        .iter()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .find_map(|e| find_file(&e.path(), name, depth - 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn modes_that_fit() {
        let m = modes_up_to(1366, 768);
        assert!(m.contains(&"1366x768".to_owned()));
        assert!(m.contains(&"640x480".to_owned()));
        assert!(!m.contains(&"1280x800".to_owned()));
    }

    #[test]
    fn settings_folder_without_case() {
        let t = std::env::temp_dir().join(format!("ffx-launcher-docs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&t);
        std::fs::create_dir_all(t.join("Square Enix")).unwrap();
        let p = settings_path(&t, true);
        // on a case-insensitive file system (Windows, macOS) the existing
        // folder answers to any spelling, so `SQUARE ENIX` comes back as
        // such: compare without case there
        let spelled = |p: &Path| p.to_string_lossy().replace('\\', "/").to_lowercase();
        assert_eq!(
            spelled(&p),
            spelled(&t.join("Square Enix/FINAL FANTASY X&X-2 HD Remaster/GameSetting.ini"))
        );
        assert!(p.parent().unwrap().is_dir());
        std::fs::write(p.parent().unwrap().join("gamesetting.INI"), b"").unwrap();
        if !t.join("square enix").exists() {
            // a case-sensitive file system: the existing file is found
            assert_eq!(
                settings_path(&t, false),
                t.join("Square Enix/FINAL FANTASY X&X-2 HD Remaster/gamesetting.INI")
            );
        }
        let _ = std::fs::remove_dir_all(&t);
    }
}
