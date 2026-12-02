//! The launcher's settings, read, changed, written and read again, against
//! the repository's own mods (the game fixes' registry and the FPS unlock
//! defaults): each setting of the settings screen
//! (`ffx_launcher::settings_window`) lands where the game reads it, a fresh
//! install shows the defaults, a key the launcher does not know stays in
//! the file, and a value a setting cannot have is its default.

use std::path::{Path, PathBuf};

use ffx_launcher::ini::Settings;
use ffx_launcher::mods::State;
use ffx_launcher::settings::{BACKENDS, Dialog, VOICE_LANGUAGES, backends};
use ffx_launcher::settings_window::{FIXES_MOD, FPS_MOD, fix_settings};
use ffx_mod_settings::Value;

/// The folder of a test's settings (`GameSetting.ini` and `mods/` beside
/// it), empty.
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("ffx-launcher-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn ini(&self) -> PathBuf {
        self.0.join("GameSetting.ini")
    }
    fn fixes_file(&self) -> PathBuf {
        self.0.join("mods").join(FIXES_MOD).join("settings.toml")
    }
    fn fps_file(&self) -> PathBuf {
        self.0.join("mods").join(FPS_MOD).join("settings.toml")
    }
    fn state(&self) -> State {
        State::load(&[repo_mods()], Some(&self.0))
    }
    fn dialog(&self) -> Dialog {
        Dialog::new(Settings::load(&self.ini()).as_ref(), &|_| None, &display())
    }
    /// What the launcher's OK does to the file.
    fn save(&self, d: &Dialog) {
        let mut s = Settings::load(&self.ini());
        d.save_into(&mut s);
        std::fs::write(self.ini(), s.unwrap().to_bytes()).unwrap();
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn repo_mods() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../mods")
}

/// A display with every resolution the dialog knows.
fn display() -> Vec<String> {
    ffx_launcher::settings::RESOLUTIONS
        .iter()
        .map(|r| (*r).to_owned())
        .collect()
}

fn key(table: &str, k: &str) -> (String, String) {
    (table.to_owned(), k.to_owned())
}

fn text(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap()
}

#[test]
fn a_fresh_install_shows_the_defaults_and_writes_nothing_new() {
    let f = Folder::new("fresh");
    let d = f.dialog();
    assert_eq!(backends()[d.backend].0, "auto");
    assert_eq!(VOICE_LANGUAGES[d.voice].0, "follow");
    assert_eq!(d.resolution_text(), "1280x720");
    assert_eq!(d.screen_modes[d.screen_mode].key, "SM_WINDOW");
    assert_eq!((d.volume, d.mute), (100, false));

    let state = f.state();
    // every fix is on, as the registry says
    let i = state.index(FIXES_MOD).expect("the fixes mod is in mods/");
    assert!(state.enabled[i], "the fixes switch is on");
    let fixes: Vec<_> = fix_settings(&state, i).collect();
    assert!(fixes.len() >= 8, "{} fixes", fixes.len());
    for s in &fixes {
        assert_eq!(s.default, Value::Bool(true), "{} defaults to on", s.key);
        assert_eq!(
            state.values[i][&key(&s.table, &s.key)],
            Value::Bool(true),
            "{} shows on",
            s.key
        );
        assert!(
            !s.label.is_empty() && !s.help.is_empty(),
            "{} has text",
            s.key
        );
    }
    let fps = state
        .index(FPS_MOD)
        .expect("the FPS unlock mod is in mods/");
    assert_eq!(
        state.values[fps][&key("frames", "target")],
        Value::Str("monitor".into())
    );

    // saving what was shown adds none of ffx-rust's keys to the ini and
    // makes no mod file
    let mut s = None;
    d.save_into(&mut s);
    let bytes = String::from_utf8(s.unwrap().to_bytes()).unwrap();
    assert!(
        !bytes.contains("Backend") && !bytes.contains("Voice"),
        "{bytes}"
    );
    let mut state = state;
    state.save().unwrap();
    assert!(!f.0.join("mods.toml").exists());
    assert!(!f.fixes_file().exists() && !f.fps_file().exists());
}

#[test]
fn the_graphics_api_round_trips() {
    let f = Folder::new("backend");
    for (i, (k, _)) in backends().iter().enumerate() {
        let d = Dialog {
            backend: i,
            ..f.dialog()
        };
        f.save(&d);
        assert_eq!(f.dialog().backend, i, "{k}");
    }
    // the ids are the ones ffx-host reads
    for (k, _) in BACKENDS {
        assert!(["auto", "d3d11", "dx12", "vulkan", "metal"].contains(&k));
    }
    // the last one chosen stays on file by its name
    let last = backends().len() - 1;
    let d = Dialog {
        backend: last,
        ..f.dialog()
    };
    f.save(&d);
    assert_eq!(
        Settings::load(&f.ini()).unwrap().get("GraphicsBackend"),
        Some(backends()[last].0)
    );
}

#[test]
fn resolution_window_mode_voice_and_volume_round_trip() {
    let f = Folder::new("ini");
    let base = f.dialog();
    let res = base
        .resolutions
        .iter()
        .position(|r| r == "1920x1080")
        .unwrap();
    let d = Dialog {
        resolution: Some(res),
        screen_mode: 2,
        voice: 1,
        volume: 35,
        mute: true,
        ..base
    };
    f.save(&d);
    let on_file = text(&f.ini());
    assert!(on_file.contains("Resolution=1920*1080"), "{on_file}");
    assert!(on_file.contains("ScreenMode=SM_BORDERLESS"), "{on_file}");
    assert!(on_file.contains("VoiceLanguage=jp"), "{on_file}");
    assert!(
        on_file.contains("MasterVolume=35") && on_file.contains("Mute=On"),
        "{on_file}"
    );
    let again = f.dialog();
    assert_eq!(again.resolution_text(), "1920x1080");
    assert_eq!(again.screen_modes[again.screen_mode].key, "SM_BORDERLESS");
    assert_eq!(VOICE_LANGUAGES[again.voice].0, "jp");
    assert_eq!((again.volume, again.mute), (35, true));
}

#[test]
fn the_frame_rate_target_round_trips() {
    let f = Folder::new("fps");
    for target in ["game", "fixed", "unlimited", "monitor"] {
        let mut state = f.state();
        let i = state.index(FPS_MOD).unwrap();
        state.values[i].insert(key("frames", "target"), Value::Str(target.into()));
        state.values[i].insert(key("frames", "fixed_fps"), Value::Float(90.0));
        state.save().unwrap();
        let again = f.state();
        assert_eq!(
            again.values[i][&key("frames", "target")],
            Value::Str(target.into())
        );
        assert_eq!(
            again.values[i][&key("frames", "fixed_fps")],
            Value::Float(90.0)
        );
    }
    // where the mod reads it
    let file = text(&f.fps_file());
    assert!(file.contains("target = \"monitor\""), "{file}");
    assert!(file.contains("fixed_fps = 90.0"), "{file}");
}

#[test]
fn every_fix_round_trips_alone() {
    let f = Folder::new("fixes");
    let state = f.state();
    let i = state.index(FIXES_MOD).unwrap();
    let all: Vec<(String, String)> = fix_settings(&state, i)
        .map(|s| (s.table.clone(), s.key.clone()))
        .collect();
    for off in &all {
        let mut state = f.state();
        state.values[i].insert(off.clone(), Value::Bool(false));
        state.save().unwrap();
        let again = f.state();
        for k in &all {
            assert_eq!(
                again.values[i][k],
                Value::Bool(k != off),
                "{} with {} off",
                k.1,
                off.1
            );
        }
        // the file the game reads says it
        assert!(
            text(&f.fixes_file()).contains(&format!("{} = false", off.1)),
            "{}",
            off.1
        );
        // and back on
        let mut state = f.state();
        state.values[i].insert(off.clone(), Value::Bool(true));
        state.save().unwrap();
        assert_eq!(f.state().values[i][off], Value::Bool(true));
    }
}

#[test]
fn mods_turn_on_and_off() {
    let f = Folder::new("mods");
    let state = f.state();
    for i in 0..state.mods.len() {
        let mut s = f.state();
        let was = s.enabled[i];
        s.enabled[i] = !was;
        s.save().unwrap();
        assert_eq!(f.state().enabled[i], !was, "{}", s.mods[i].id);
        let mut s = f.state();
        s.enabled[i] = was;
        s.save().unwrap();
        assert_eq!(f.state().enabled[i], was, "{}", s.mods[i].id);
    }
}

#[test]
fn a_key_the_launcher_does_not_know_stays() {
    let f = Folder::new("unknown");
    // GameSetting.ini: the game's own keys and a newer one
    std::fs::write(
        f.ini(),
        "Language=fr\r\nVSync=On\r\nFutureThing=42\r\nResolution=1280*720\r\n",
    )
    .unwrap();
    let d = Dialog {
        backend: backends().len() - 1,
        voice: 1,
        ..f.dialog()
    };
    f.save(&d);
    let ini = Settings::load(&f.ini()).unwrap();
    assert_eq!(ini.get("VSync"), Some("On"));
    assert_eq!(ini.get("FutureThing"), Some("42"));
    assert_eq!(ini.get("Language"), Some("fr"));
    // a mod's settings.toml: an old key, an unknown table and the comments
    std::fs::create_dir_all(f.fixes_file().parent().unwrap()).unwrap();
    std::fs::write(
        f.fixes_file(),
        "# my notes\n[fixes]\nold-removed-fix = true\nfarplane-video = true\n\n[extra]\nthing = 7\n",
    )
    .unwrap();
    let mut state = f.state();
    let i = state.index(FIXES_MOD).unwrap();
    state.values[i].insert(key("fixes", "farplane-video"), Value::Bool(false));
    state.save().unwrap();
    let file = text(&f.fixes_file());
    for kept in [
        "# my notes",
        "old-removed-fix = true",
        "[extra]",
        "thing = 7",
    ] {
        assert!(file.contains(kept), "{kept} lost from:\n{file}");
    }
    assert!(file.contains("farplane-video = false"), "{file}");
    // mods.toml: a mod the launcher has never seen stays in the order
    std::fs::write(
        f.0.join("mods.toml"),
        "order = [\"other.mod\"]\ndisabled = []\n",
    )
    .unwrap();
    let mut state = f.state();
    let j = state.index(FPS_MOD).unwrap();
    state.enabled[j] = false;
    state.save().unwrap();
    let mods = text(&f.0.join("mods.toml"));
    assert!(mods.contains("other.mod"), "{mods}");
    assert!(mods.contains(FPS_MOD), "{mods}");
}

#[test]
fn a_value_a_setting_cannot_have_is_its_default() {
    let f = Folder::new("invalid");
    std::fs::write(
        f.ini(),
        "GraphicsBackend=opengl\r\nVoiceLanguage=klingon\r\nScreenMode=SM_NOPE\r\nMasterVolume=loud\r\n",
    )
    .unwrap();
    let d = f.dialog();
    assert_eq!(backends()[d.backend].0, "auto");
    assert_eq!(VOICE_LANGUAGES[d.voice].0, "follow");
    assert_eq!(d.screen_modes[d.screen_mode].key, "SM_WINDOW");
    assert_eq!(d.volume, 100);

    std::fs::create_dir_all(f.fixes_file().parent().unwrap()).unwrap();
    std::fs::write(
        f.fixes_file(),
        "[fixes]\nfarplane-video = \"banana\"\nrumble-graded = 3\n",
    )
    .unwrap();
    std::fs::create_dir_all(f.fps_file().parent().unwrap()).unwrap();
    std::fs::write(
        f.fps_file(),
        "[frames]\ntarget = \"turbo\"\nfixed_fps = 5\n",
    )
    .unwrap();
    let mut state = f.state();
    let i = state.index(FIXES_MOD).unwrap();
    let j = state.index(FPS_MOD).unwrap();
    assert_eq!(
        state.values[i][&key("fixes", "farplane-video")],
        Value::Bool(true)
    );
    assert_eq!(
        state.values[i][&key("fixes", "rumble-graded")],
        Value::Bool(true)
    );
    assert_eq!(
        state.values[j][&key("frames", "target")],
        Value::Str("monitor".into())
    );
    assert_eq!(
        state.values[j][&key("frames", "fixed_fps")],
        Value::Float(120.0)
    );
    // saving writes the defaults over the bad values
    state.save().unwrap();
    let fixes = text(&f.fixes_file());
    assert!(fixes.contains("farplane-video = true"), "{fixes}");
    assert!(fixes.contains("rumble-graded = true"), "{fixes}");
    assert!(text(&f.fps_file()).contains("target = \"monitor\""));
}
