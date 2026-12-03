//! The graphics API a player's run draws with (`docs/host.md`, "The wgpu
//! back end"): `GraphicsBackend=` in `GameSetting.ini`, which the
//! launcher's settings screen writes.
//!
//! | Value | Run |
//! | --- | --- |
//! | `auto` (default, or the key missing) | the platform's own: Direct3D 11 on Windows, wgpu's primary API elsewhere |
//! | `d3d11` | Direct3D 11 on Windows (the same as `auto` there) |
//! | `dx12` | wgpu on Direct3D 12 (Windows) |
//! | `vulkan` | wgpu on Vulkan (Windows, Linux) |
//! | `metal` | wgpu on Metal (macOS) |
//!
//! `FFX_HOST_GFX` and `FFX_HOST_WGPU_BACKEND` win over the file in every
//! kind of run (a set variable means the file is not read), and the file is
//! read in a player's run only: the harness, the replays and their gates
//! keep their own back end, as for the fixes (`docs/fixes.md`). A value the
//! platform cannot run, or one that is not in the table, is `auto` with a
//! warning in the log.

use std::path::Path;

use crate::gfx::Choice;

/// The key in `GameSetting.ini`.
pub const KEY: &str = "GraphicsBackend";

/// What the file asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Api {
    /// The platform's own.
    #[default]
    Auto,
    /// Direct3D 11 (the original's, Windows).
    D3d11,
    /// wgpu on Direct3D 12.
    Dx12,
    /// wgpu on Vulkan.
    Vulkan,
    /// wgpu on Metal.
    Metal,
}

impl Api {
    /// The value as the file writes it.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::D3d11 => "d3d11",
            Self::Dx12 => "dx12",
            Self::Vulkan => "vulkan",
            Self::Metal => "metal",
        }
    }

    /// The API a value names, whatever its case.
    #[must_use]
    pub fn from_id(s: &str) -> Option<Self> {
        [
            Self::Auto,
            Self::D3d11,
            Self::Dx12,
            Self::Vulkan,
            Self::Metal,
        ]
        .into_iter()
        .find(|a| a.id().eq_ignore_ascii_case(s.trim()))
    }

    /// Whether this platform can run it.
    #[must_use]
    pub const fn available(self) -> bool {
        match self {
            Self::Auto => true,
            Self::D3d11 | Self::Dx12 => cfg!(windows),
            Self::Vulkan => cfg!(any(windows, target_os = "linux")),
            Self::Metal => cfg!(target_os = "macos"),
        }
    }
}

/// What a run does about the file's value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    /// The wgpu API to draw with (`dx12`, `vulkan`, `metal`), or `None`:
    /// the platform's own back end stays.
    pub wgpu: Option<&'static str>,
    /// What to tell the log.
    pub warnings: Vec<String>,
}

/// The run's choice. `ini` is the text of `GameSetting.ini` (read only in a
/// player's run), `env_set` whether `FFX_HOST_GFX` or
/// `FFX_HOST_WGPU_BACKEND` is set.
#[must_use]
pub fn resolve(player_run: bool, ini: Option<&str>, env_set: bool) -> Resolved {
    let mut warnings = Vec::new();
    let mut asked = Api::Auto;
    if player_run
        && !env_set
        && let Some(v) = ini.and_then(|t| crate::voice::ini_value(t, KEY))
    {
        match Api::from_id(v) {
            Some(a) if a.available() => asked = a,
            Some(a) => warnings.push(format!(
                "GameSetting.ini: {KEY}={} is not available on this system, using auto",
                a.id()
            )),
            None => warnings.push(format!(
                "GameSetting.ini: {KEY}={v} is unknown (auto, d3d11, dx12, vulkan, metal), using auto"
            )),
        }
    }
    let wgpu = match asked {
        Api::Dx12 => Some("dx12"),
        Api::Vulkan => Some("vulkan"),
        Api::Metal => Some("metal"),
        Api::Auto | Api::D3d11 => None,
    };
    // a build without the wgpu back end would draw nothing
    let wgpu = if wgpu.is_some() && !cfg!(feature = "gfx-wgpu") {
        warnings.push(format!(
            "GameSetting.ini: {KEY}={} needs the wgpu back end, which this build lacks, using auto",
            asked.id()
        ));
        None
    } else {
        wgpu
    };
    Resolved { wgpu, warnings }
}

/// Applies the file's choice to the run's back end, once at start, before
/// the game boots. `settings` is the folder with `GameSetting.ini`.
pub fn load(settings: Option<&Path>, player_run: bool, backend: &mut Choice) {
    let env_set = ["FFX_HOST_GFX", "FFX_HOST_WGPU_BACKEND"]
        .iter()
        .any(|k| std::env::var_os(k).is_some_and(|v| !v.is_empty()));
    // a run that already named its back end (--gfx-null) keeps it
    if *backend != Choice::Default {
        return;
    }
    let ini = settings
        .filter(|_| player_run && !env_set)
        .and_then(|d| std::fs::read(d.join("GameSetting.ini")).ok())
        .map(|b| String::from_utf8_lossy(&b).into_owned());
    let r = resolve(player_run, ini.as_deref(), env_set);
    for w in &r.warnings {
        crate::log::note(&format!("graphics: {w}"));
    }
    if let Some(name) = r.wgpu {
        #[cfg(feature = "gfx-wgpu")]
        {
            crate::gfx::wgpu::prefer_api(name);
            *backend = Choice::Wgpu;
        }
        crate::log::note(&format!("graphics: {name} through wgpu (GameSetting.ini)"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_key_or_file_is_the_platforms_own() {
        assert_eq!(resolve(true, None, false).wgpu, None);
        assert_eq!(resolve(true, Some("Language=en\n"), false).wgpu, None);
        let r = resolve(true, Some("GraphicsBackend=auto\n"), false);
        assert_eq!((r.wgpu, r.warnings.len()), (None, 0));
    }

    #[test]
    fn other_runs_and_the_variables_leave_the_file_unread() {
        let ini = "GraphicsBackend=vulkan\n";
        assert_eq!(resolve(false, Some(ini), false).wgpu, None);
        assert_eq!(resolve(true, Some(ini), true).wgpu, None);
        assert_eq!(
            resolve(true, Some(ini), true).warnings,
            Vec::<String>::new()
        );
    }

    #[test]
    fn an_unknown_value_warns_and_is_auto() {
        let r = resolve(true, Some("GraphicsBackend=opengl\n"), false);
        assert_eq!((r.wgpu, r.warnings.len()), (None, 1));
        assert!(r.warnings[0].contains("opengl"));
    }

    #[test]
    fn the_names_round_trip_whatever_their_case() {
        for a in [Api::Auto, Api::D3d11, Api::Dx12, Api::Vulkan, Api::Metal] {
            assert_eq!(Api::from_id(a.id()), Some(a));
            assert_eq!(Api::from_id(&a.id().to_uppercase()), Some(a));
        }
        assert_eq!(Api::from_id(" Vulkan "), Some(Api::Vulkan));
        assert_eq!(Api::from_id("gl"), None);
    }

    #[cfg(all(windows, feature = "gfx-wgpu"))]
    #[test]
    fn dx12_and_vulkan_choose_wgpu_on_windows() {
        let r = resolve(true, Some("GraphicsBackend=dx12\r\n"), false);
        assert_eq!((r.wgpu, r.warnings.len()), (Some("dx12"), 0));
        let r = resolve(true, Some("graphicsbackend = Vulkan\r\n"), false);
        assert_eq!(r.wgpu, Some("vulkan"));
        // Metal is not on Windows
        let r = resolve(true, Some("GraphicsBackend=metal\r\n"), false);
        assert_eq!((r.wgpu, r.warnings.len()), (None, 1));
    }
}
