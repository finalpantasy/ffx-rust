//! The SETTING dialog's choices and how it fills and saves them
//! (`ConfigForm` in `FFX&X-2_LAUNCHER.exe`: `ConfigForm_Load`,
//! `LoadConfiguration`, `SaveConfiguration`, `SetComboBoxSelected`;
//! docs/formats/launcher.md, "The SETTING dialog").

use crate::ini::Settings;

/// The languages, in the dialog's order: the key written to
/// `Language=` and the name shown (fixed, in each language's own script).
pub const LANGUAGES: [(&str, &str); 8] = [
    ("en", "English"),
    ("fr", "Français"),
    ("de", "Deutsch"),
    ("it", "Italiano"),
    ("es", "Español"),
    ("jp", "日本語"),
    ("ch", "繁體中文"),
    ("kr", "한국어"),
];

/// The voice languages (ffx-rust's `VoiceLanguage=` key,
/// `docs/voice-language.md`): `follow` plays the voices, sound effects and
/// movies of the text language, as the original; `jp` the Japanese ones
/// whatever the text.
pub const VOICE_LANGUAGES: [(&str, &str); 2] =
    [("follow", "Same as text"), ("jp", "日本語 (Japanese)")];

/// The key of the voice language.
pub const VOICE_KEY: &str = "VoiceLanguage";

/// The graphics APIs ffx-rust can draw with: the key written to
/// `GraphicsBackend=` (`ffx_host::graphics_api`, which reads it) and the
/// name shown. [`backends`] keeps those this system can run.
pub const BACKENDS: [(&str, &str); 5] = [
    ("auto", "Automatic (recommended)"),
    ("d3d11", "Direct3D 11"),
    ("dx12", "Direct3D 12"),
    ("vulkan", "Vulkan"),
    ("metal", "Metal"),
];

/// The key of the graphics API.
pub const BACKEND_KEY: &str = "GraphicsBackend";

/// The graphics APIs this system can run, `auto` first.
#[must_use]
pub fn backends() -> Vec<(&'static str, &'static str)> {
    BACKENDS
        .iter()
        .copied()
        .filter(|(k, _)| match *k {
            "d3d11" | "dx12" => cfg!(windows),
            "vulkan" => cfg!(any(windows, target_os = "linux")),
            "metal" => cfg!(target_os = "macos"),
            _ => true,
        })
        .collect()
}

/// The screen modes: key and the built-in name (`SettingsLoc.xml` names
/// them per language).
pub const SCREEN_MODES: [(&str, &str); 3] = [
    ("SM_WINDOW", "Window Mode"),
    ("SM_FULLSCREEN", "Full Mode"),
    ("SM_BORDERLESS", "Borderless Mode"),
];

/// The video quality presets; `VQ_CUSTOM` stays in the list only when the
/// file has it.
pub const QUALITIES: [(&str, &str); 4] = [
    ("VQ_LOW", "Low"),
    ("VQ_MEDIUM", "Medium"),
    ("VQ_HIGH", "High"),
    ("VQ_CUSTOM", "Custom"),
];

/// The resolutions the dialog knows (`comboBox3`'s items, in its order;
/// 2560x1440 is in it twice), before those the primary display can't show
/// are taken out.
pub const RESOLUTIONS: [&str; 26] = [
    "640x480",
    "720x480",
    "720x576",
    "800x600",
    "1024x768",
    "1152x864",
    "1280x720",
    "1280x768",
    "1280x800",
    "1280x960",
    "1280x1024",
    "1360x768",
    "1366x768",
    "1600x900",
    "1600x1024",
    "1600x1200",
    "1680x1050",
    "1920x1080",
    "1920x1200",
    "1920x1440",
    "2560x1440",
    "1664x936",
    "1440x576",
    "1440x900",
    "2560x1440",
    "3840x2160",
];

/// The language the launcher assumes when the file names none, from
/// Windows' `GetUserDefaultLangID` (`InitGlobalConfig`): Chinese of
/// Taiwan, Hong Kong and Macao `ch`, then by the primary language
/// (`id & 0x3f`): French `fr`, German `de`, Italian `it`, Spanish `es`,
/// Japanese `jp`, Korean `kr`, anything else (Simplified Chinese too) `en`.
#[must_use]
pub fn language_from_langid(id: u16) -> &'static str {
    if matches!(id, 0x1404 | 0x0c04 | 0x0404) {
        return "ch";
    }
    match id & 0x3f {
        0x0c => "fr",
        0x07 => "de",
        0x10 => "it",
        0x0a => "es",
        0x11 => "jp",
        0x12 => "kr",
        _ => "en",
    }
}

/// The same choice from a POSIX locale name (`fr_FR.UTF-8`, `zh_TW`,
/// `ja`), for systems without language ids: `zh` of TW, HK and MO (or
/// `Hant`) `ch`, other `zh` `en`, as the original.
#[must_use]
pub fn language_from_locale(locale: &str) -> &'static str {
    let lower = locale.to_ascii_lowercase();
    let mut parts = lower.split(|c: char| !c.is_ascii_alphanumeric());
    let lang = parts.next().unwrap_or("");
    let rest: Vec<&str> = parts.collect();
    match lang {
        "zh" if rest
            .iter()
            .any(|p| matches!(*p, "tw" | "hk" | "mo" | "hant")) =>
        {
            "ch"
        }
        "fr" => "fr",
        "de" => "de",
        "it" => "it",
        "es" => "es",
        "ja" => "jp",
        "ko" => "kr",
        _ => "en",
    }
}

/// The folder of a language's pictures in `metamenu.vbf`
/// (`Program.LanguagePath`): `en` → `us`, `es` → `sp`, others as they are.
#[must_use]
pub fn language_path(lang: &str) -> &str {
    match lang {
        "en" => "us",
        "es" => "sp",
        other => other,
    }
}

/// The resolutions the dialog offers: [`RESOLUTIONS`] the display has a
/// mode for (`ConfigForm_Load`; `display` as `"WxH"`), in their order.
#[must_use]
pub fn offered_resolutions(display: &[String]) -> Vec<String> {
    RESOLUTIONS
        .iter()
        .filter(|r| display.iter().any(|d| d == *r))
        .map(|r| (*r).to_owned())
        .collect()
}

/// One combo box item: the key written to the file and the text shown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub key: String,
    pub text: String,
}

/// The dialog's state, from the file and the localised names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dialog {
    pub language: usize,
    /// The voice language: an index into [`VOICE_LANGUAGES`].
    pub voice: usize,
    /// The graphics API: an index into [`backends`] (0, automatic, when the
    /// file's value is missing, unknown or not for this system).
    pub backend: usize,
    pub resolutions: Vec<String>,
    /// `None` only when no resolution is offered (the original's
    /// `SelectedItem` is null and its OK throws; ours keeps the file's).
    pub resolution: Option<usize>,
    pub resolution_fallback: String,
    pub screen_modes: Vec<Item>,
    pub screen_mode: usize,
    pub qualities: Vec<Item>,
    pub quality: usize,
    pub volume: u8,
    pub mute: bool,
}

/// `SetComboBoxSelected(cb, key, defaultKey, defaultText)`: the item with
/// `key`; else the one with `default_key` (always in the list); else, with
/// no default key, a new item `key` shown as `default_text`, added and
/// chosen.
fn select(
    items: &mut Vec<Item>,
    key: &str,
    default_key: Option<&str>,
    default_text: &str,
) -> usize {
    if let Some(i) = items.iter().position(|it| it.key == key) {
        return i;
    }
    if let Some(d) = default_key {
        return items.iter().position(|it| it.key == d).unwrap_or(0);
    }
    items.push(Item {
        key: key.to_owned(),
        text: default_text.to_owned(),
    });
    items.len() - 1
}

impl Dialog {
    /// The dialog as `ConfigForm_Load` fills it: `names` are the
    /// localised texts by key (`<Text Key=...>`), `display` the display's
    /// modes, `file` the settings just re-read from the file.
    #[must_use]
    pub fn new(
        file: Option<&Settings>,
        names: &dyn Fn(&str) -> Option<String>,
        display: &[String],
    ) -> Self {
        let item = |(k, t): &(&str, &str)| Item {
            key: (*k).to_owned(),
            text: names(k).unwrap_or_else(|| (*t).to_owned()),
        };
        let mut screen_modes: Vec<Item> = SCREEN_MODES.iter().map(item).collect();
        let mut qualities: Vec<Item> = QUALITIES.iter().map(item).collect();
        let get = |k: &str, d: &'static str| crate::ini::get_or(file, k, d).to_owned();
        let lang = get("Language", "en");
        let language = LANGUAGES
            .iter()
            .position(|(k, _)| *k == lang)
            .or_else(|| LANGUAGES.iter().position(|(k, _)| *k == "en"))
            .unwrap_or(0);
        // an unknown value follows the text
        let voice = VOICE_LANGUAGES
            .iter()
            .position(|(k, _)| k.eq_ignore_ascii_case(get(VOICE_KEY, "follow").trim()))
            .unwrap_or(0);
        let backend = backends()
            .iter()
            .position(|(k, _)| k.eq_ignore_ascii_case(get(BACKEND_KEY, "auto").trim()))
            .unwrap_or(0);
        let resolutions = offered_resolutions(display);
        let res = get("Resolution", "1280x720");
        // ComboBox.Text on a drop-down list: the item with that text (exact,
        // then without case), else the selection stays on the first item
        let resolution = (!resolutions.is_empty()).then(|| {
            resolutions
                .iter()
                .position(|r| *r == res)
                .or_else(|| {
                    resolutions
                        .iter()
                        .position(|r| r.eq_ignore_ascii_case(&res))
                })
                .unwrap_or(0)
        });
        let screen_mode = select(
            &mut screen_modes,
            &get("ScreenMode", "SM_WINDOW"),
            Some("SM_WINDOW"),
            "",
        );
        let quality = select(&mut qualities, &get("Quality", "VQ_MEDIUM"), None, "Custom");
        // VQ_CUSTOM leaves the list unless it is the one chosen
        let quality = if qualities[quality].key == "VQ_CUSTOM" {
            quality
        } else {
            let custom = qualities.iter().position(|q| q.key == "VQ_CUSTOM");
            if let Some(c) = custom {
                qualities.remove(c);
                if c < quality { quality - 1 } else { quality }
            } else {
                quality
            }
        };
        // int.Parse; the track bar takes 0..=100 (the original throws
        // outside both)
        let volume = get("MasterVolume", "100")
            .trim()
            .parse::<i64>()
            .unwrap_or(100)
            .clamp(0, 100);
        Self {
            language,
            voice,
            backend,
            resolutions,
            resolution,
            resolution_fallback: res,
            screen_modes,
            screen_mode,
            qualities,
            quality,
            volume: u8::try_from(volume).unwrap_or(100),
            mute: get("Mute", "Off") != "Off",
        }
    }

    /// The resolution shown, as `WxH`.
    #[must_use]
    pub fn resolution_text(&self) -> &str {
        self.resolution
            .and_then(|i| self.resolutions.get(i))
            .map_or(self.resolution_fallback.as_str(), String::as_str)
    }

    /// `SaveConfiguration`: the six keys in its order, into the launcher's
    /// settings (created when null), ready to be written.
    pub fn save_into(&self, s: &mut Option<Settings>) {
        let s = s.get_or_insert_with(Settings::default);
        s.set("Language", LANGUAGES[self.language].0);
        s.set("Resolution", self.resolution_text());
        s.set("ScreenMode", &self.screen_modes[self.screen_mode].key);
        s.set("Quality", &self.qualities[self.quality].key);
        s.set("Mute", if self.mute { "On" } else { "Off" });
        s.set("MasterVolume", &self.volume.to_string());
        // ffx-rust's key: written only when the player chose Japanese or the
        // file has it already, so a default save is the original's bytes
        if self.voice != 0 || s.get(VOICE_KEY).is_some() {
            s.set(VOICE_KEY, VOICE_LANGUAGES[self.voice].0);
        }
        // the same for the graphics API: automatic adds nothing
        if self.backend != 0 || s.get(BACKEND_KEY).is_some() {
            let list = backends();
            s.set(BACKEND_KEY, list.get(self.backend).map_or("auto", |b| b.0));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all() -> Vec<String> {
        RESOLUTIONS.iter().map(|r| (*r).to_owned()).collect()
    }

    #[test]
    fn languages_from_ids() {
        assert_eq!(language_from_langid(0x0409), "en");
        assert_eq!(language_from_langid(0x040c), "fr");
        assert_eq!(language_from_langid(0x0c0c), "fr");
        assert_eq!(language_from_langid(0x0407), "de");
        assert_eq!(language_from_langid(0x0807), "de");
        assert_eq!(language_from_langid(0x0410), "it");
        assert_eq!(language_from_langid(0x0c0a), "es");
        assert_eq!(language_from_langid(0x0411), "jp");
        assert_eq!(language_from_langid(0x0412), "kr");
        assert_eq!(language_from_langid(0x0404), "ch");
        assert_eq!(language_from_langid(0x0c04), "ch");
        assert_eq!(language_from_langid(0x1404), "ch");
        // Simplified Chinese: English, as the original
        assert_eq!(language_from_langid(0x0804), "en");
        assert_eq!(language_from_langid(0x0416), "en");
    }

    #[test]
    fn languages_from_locales() {
        assert_eq!(language_from_locale("fr_FR.UTF-8"), "fr");
        assert_eq!(language_from_locale("de_AT"), "de");
        assert_eq!(language_from_locale("ja_JP.UTF-8"), "jp");
        assert_eq!(language_from_locale("ko"), "kr");
        assert_eq!(language_from_locale("zh_TW.UTF-8"), "ch");
        assert_eq!(language_from_locale("zh-Hant-HK"), "ch");
        assert_eq!(language_from_locale("zh_CN.UTF-8"), "en");
        assert_eq!(language_from_locale("C"), "en");
        assert_eq!(language_from_locale(""), "en");
    }

    #[test]
    fn picture_folders() {
        assert_eq!(language_path("en"), "us");
        assert_eq!(language_path("es"), "sp");
        assert_eq!(language_path("jp"), "jp");
    }

    #[test]
    fn resolutions_follow_the_display() {
        let display = [
            "2560x1440".to_owned(),
            "800x600".to_owned(),
            "1x1".to_owned(),
        ];
        assert_eq!(
            offered_resolutions(&display),
            ["800x600", "2560x1440", "2560x1440"]
        );
    }

    #[test]
    fn defaults_without_a_file() {
        let d = Dialog::new(None, &|_| None, &all());
        assert_eq!(LANGUAGES[d.language].0, "en");
        assert_eq!(d.resolution_text(), "1280x720");
        assert_eq!(d.screen_modes[d.screen_mode].key, "SM_WINDOW");
        assert_eq!(d.qualities[d.quality].key, "VQ_MEDIUM");
        assert_eq!(d.qualities.len(), 3, "Custom left the list");
        assert_eq!((d.volume, d.mute), (100, false));
        let mut s = None;
        d.save_into(&mut s);
        assert_eq!(
            s.unwrap().to_bytes(),
            b"Language=en\r\nResolution=1280*720\r\nScreenMode=SM_WINDOW\r\nQuality=VQ_MEDIUM\r\nMute=Off\r\nMasterVolume=100\r\n"
        );
    }

    #[test]
    fn file_values_and_fallbacks() {
        let f = Settings::parse(
            b"Language=us\nResolution=1920*1080\nScreenMode=SM_SOMETHING\nQuality=VQ_CUSTOM\nMute=Yes\nMasterVolume=40\n",
        )
        .unwrap();
        let names = |k: &str| (k == "SM_FULLSCREEN").then(|| "Full Screen Mode".to_owned());
        let d = Dialog::new(Some(&f), &names, &all());
        // an unknown language: English; an unknown screen mode: window
        assert_eq!(LANGUAGES[d.language].0, "en");
        assert_eq!(d.resolution_text(), "1920x1080");
        assert_eq!(d.screen_modes[d.screen_mode].key, "SM_WINDOW");
        assert_eq!(d.screen_modes[1].text, "Full Screen Mode");
        assert_eq!(d.qualities[d.quality].key, "VQ_CUSTOM");
        assert_eq!(d.qualities.len(), 4);
        // anything but Off is muted
        assert_eq!((d.volume, d.mute), (40, true));
    }

    #[test]
    fn unknown_quality_is_kept_as_custom() {
        let f = Settings::parse(b"Quality=VQ_ULTRA\n").unwrap();
        let d = Dialog::new(Some(&f), &|_| None, &all());
        assert_eq!(d.qualities[d.quality].key, "VQ_ULTRA");
        assert_eq!(d.qualities[d.quality].text, "Custom");
        assert!(d.qualities.iter().all(|q| q.key != "VQ_CUSTOM"));
    }

    #[test]
    fn resolution_the_display_lacks_becomes_the_first_offered() {
        let f = Settings::parse(b"Resolution=3440*1440\n").unwrap();
        let display = ["800x600".to_owned(), "1920x1080".to_owned()];
        let d = Dialog::new(Some(&f), &|_| None, &display);
        assert_eq!(d.resolution_text(), "800x600");
        // no offered resolution at all: the file's stays
        let d = Dialog::new(Some(&f), &|_| None, &[]);
        assert_eq!(d.resolution_text(), "3440x1440");
    }

    #[test]
    fn the_voice_language_follows_the_text_unless_chosen() {
        let d = Dialog::new(None, &|_| None, &all());
        assert_eq!(VOICE_LANGUAGES[d.voice].0, "follow");
        let f = Settings::parse(
            b"Language=en
VoiceLanguage=JP
",
        )
        .unwrap();
        let d = Dialog::new(Some(&f), &|_| None, &all());
        assert_eq!(VOICE_LANGUAGES[d.voice].0, "jp");
        // an unknown value follows the text
        let f = Settings::parse(
            b"VoiceLanguage=klingon
",
        )
        .unwrap();
        assert_eq!(Dialog::new(Some(&f), &|_| None, &all()).voice, 0);
    }

    #[test]
    fn the_voice_key_is_written_only_when_it_matters() {
        // a default save never adds it (the original launcher's bytes)
        let mut s = None;
        Dialog::new(None, &|_| None, &all()).save_into(&mut s);
        assert!(
            !String::from_utf8(s.unwrap().to_bytes())
                .unwrap()
                .contains("Voice")
        );
        // Japanese is written, after the original's six keys
        let mut s = None;
        let d = Dialog {
            voice: 1,
            ..Dialog::new(None, &|_| None, &all())
        };
        d.save_into(&mut s);
        assert!(
            s.unwrap()
                .to_bytes()
                .ends_with(b"MasterVolume=100\r\nVoiceLanguage=jp\r\n")
        );
        // back to following the text rewrites a key the file has
        let mut s = Settings::parse(b"VoiceLanguage=jp\r\nLanguage=en\r\n");
        Dialog::new(s.as_ref(), &|_| None, &all()).save_into(&mut s);
        let d = Dialog {
            voice: 0,
            ..Dialog::new(s.as_ref(), &|_| None, &all())
        };
        d.save_into(&mut s);
        assert_eq!(s.unwrap().get("VoiceLanguage"), Some("follow"));
    }

    #[test]
    fn save_keeps_the_other_keys_in_place() {
        let mut s = Settings::parse(b"Language=jp\nVSync=On\nResolution=1280*720\n");
        let d = Dialog {
            language: 2,
            ..Dialog::new(s.as_ref(), &|_| None, &all())
        };
        d.save_into(&mut s);
        assert_eq!(
            s.unwrap().to_bytes(),
            b"Language=de\r\nVSync=On\r\nResolution=1280*720\r\nScreenMode=SM_WINDOW\r\nQuality=VQ_MEDIUM\r\nMute=Off\r\nMasterVolume=100\r\n"
        );
    }
}
