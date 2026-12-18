//! The menu window (`MainForm`) and what holds the launcher together
//! (`Program`): the settings in memory, the language, the pictures and the
//! sound.

use crate::audio::{self, Pcm, Sound};
use crate::credits::Credits;
use crate::dialog::{DialogWindow, Outcome};
use crate::ini::Settings;
use crate::menu::{self, Action, Layout, Rect, Selector, Texts};
use crate::{settings, system};
use eframe::egui::{self, Color32, FontFamily, FontId, Pos2, TextureHandle, Vec2};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// The font families the launcher draws with (system fonts when found,
/// egui's own otherwise; CJK fonts behind each).
pub const SANS: &str = "sans";
pub const ARIAL: &str = "arial";
pub const ARIAL_BOLD: &str = "arial-bold";

/// The menu's layout when the player's `metamenu.vbf` can't be read: the
/// original's rectangles (`MenuActiveRects.xml`, 1280 × 720), labelled in
/// text.
const FALLBACK: [(Action, Rect, &str); 7] = [
    (Action::Ffx, rect(102, 129, 334, 60), "FINAL FANTASY X"),
    (
        Action::EternalCalm,
        rect(102, 211, 334, 60),
        "FINAL FANTASY X\nETERNAL CALM",
    ),
    (Action::Ffx2, rect(102, 293, 334, 60), "FINAL FANTASY X-2"),
    (
        Action::LastMission,
        rect(102, 375, 334, 60),
        "FINAL FANTASY X-2\nLAST MISSION",
    ),
    (
        Action::Credits,
        rect(102, 458, 334, 60),
        "CREDITS & BONUS AUDIO",
    ),
    (
        Action::Credits2014,
        rect(81, 523, 371, 27),
        "ADDITIONAL CREDITS",
    ),
    (Action::Settings, rect(81, 559, 371, 27), "SETTING"),
];

const fn rect(left: i32, top: i32, width: i32, height: i32) -> Rect {
    Rect {
        left,
        top,
        width,
        height,
    }
}

/// An egui rectangle of a menu rectangle.
#[must_use]
#[allow(clippy::cast_precision_loss)] // menu pixels
pub fn to_rect(r: Rect) -> egui::Rect {
    egui::Rect::from_min_size(
        Pos2::new(r.left as f32, r.top as f32),
        Vec2::new(r.width as f32, r.height as f32),
    )
}

/// The archive and the pictures read from it, as textures.
pub struct Assets {
    pub data: Option<menu::Data>,
    textures: HashMap<String, Option<TextureHandle>>,
}

impl Assets {
    /// No archive and no pictures: the dialog's tests draw with the fallbacks.
    #[cfg(test)]
    pub(crate) fn empty() -> Self {
        Self {
            data: None,
            textures: HashMap::new(),
        }
    }

    /// A picture of the archive (`Program.LoadVBFImage`, cached), `None`
    /// when it is missing.
    pub fn texture(&mut self, ctx: &egui::Context, path: &str) -> Option<TextureHandle> {
        if let Some(t) = self.textures.get(path) {
            return t.clone();
        }
        let t = self
            .data
            .as_ref()
            .and_then(|d| d.read(path))
            .and_then(|b| menu::decode_png(&b))
            .map(|p| {
                let img = egui::ColorImage::from_rgba_unmultiplied(
                    [p.width as usize, p.height as usize],
                    &p.rgba,
                );
                ctx.load_texture(path, img, egui::TextureOptions::LINEAR)
            });
        self.textures.insert(path.to_owned(), t.clone());
        t
    }

    /// The archive's XML file.
    #[must_use]
    pub fn xml(&self, path: &str) -> Option<menu::Element> {
        self.data.as_ref()?.xml(path)
    }
}

/// The menu's sounds once decoded (a thread decodes them at start).
#[derive(Default)]
struct Sounds {
    music: Option<Arc<Pcm>>,
    moved: Option<Arc<Pcm>>,
    confirm: Option<Arc<Pcm>>,
    started: bool,
}

/// The launcher.
pub struct Launcher {
    game: Option<PathBuf>,
    pub assets: Assets,
    settings_path: Option<PathBuf>,
    /// `Program.mIniSettings`: the settings in memory (`None`: null).
    ini: Option<Settings>,
    /// `Program.mLanguage`.
    language: String,
    /// the screen is under 720 high: the 640 × 360 menu (`Program.IsSmall`)
    small: Option<bool>,
    /// when the launcher started (the screen size is looked at for a second)
    started: std::time::Instant,
    /// the window's size is fixed
    fixed: bool,
    layout: Layout,
    labels: Vec<&'static str>,
    hovered: Vec<bool>,
    texts: Texts,
    sound: Sound,
    sounds: Arc<Mutex<Sounds>>,
    music_volume: f32,
    effect_volume: f32,
    dialog: Option<DialogWindow>,
    /// the ffx-rust settings screen, opened from SETTING
    settings_window: Option<crate::settings_window::SettingsWindow>,
    /// the SETTING window's icon (`ConfigWindow`'s, icon.rs)
    setting_icon: Arc<egui::IconData>,
    /// the settings' language when the dialog opened (`OnConfigClicked`)
    language_before: String,
    credits: Option<Credits>,
    message: Option<String>,
    /// started a game: closes once the confirm sound ends
    closing: bool,
    version: String,
}

impl Launcher {
    /// The launcher as `Program.Main` and `InitGlobalConfig` set it up.
    #[must_use]
    pub fn new(cc: &eframe::CreationContext<'_>, icons: &crate::icon::Icons) -> Self {
        install_fonts(&cc.egui_ctx);
        cc.egui_ctx.set_visuals(egui::Visuals::light());
        // the dialog's lists open in the dialog's font
        cc.egui_ctx.all_styles_mut(|s| {
            for (style, id) in &mut s.text_styles {
                if matches!(style, egui::TextStyle::Body | egui::TextStyle::Button) {
                    *id = FontId::new(13.0, FontFamily::Name(SANS.into()));
                }
            }
        });
        let game = system::find_game();
        let data = game.as_deref().and_then(|g| {
            menu::Data::open(g)
                .map_err(|e| eprintln!("ffx-rust-launcher: {e}"))
                .ok()
        });
        let docs = system::documents(game.as_deref());
        let settings_path = docs.map(|d| system::settings_path(&d, true));
        let mut l = Self {
            game,
            assets: Assets {
                data,
                textures: HashMap::new(),
            },
            settings_path,
            ini: None,
            language: system::default_language().to_owned(),
            small: None,
            started: std::time::Instant::now(),
            fixed: false,
            layout: fallback_layout(),
            labels: FALLBACK.iter().map(|f| f.2).collect(),
            hovered: vec![false; FALLBACK.len()],
            texts: Texts::default(),
            sound: Sound::new(),
            sounds: Arc::default(),
            music_volume: 1.0,
            effect_volume: 1.0,
            dialog: None,
            settings_window: None,
            setting_icon: icon_data(&icons.setting),
            language_before: String::new(),
            credits: None,
            message: None,
            closing: false,
            version: format!("Version {}", env!("CARGO_PKG_VERSION")),
        };
        l.load_ini();
        // MusicVolume and SFXVolume, read once (float.Parse / 100)
        let pct = |k: &str| {
            crate::ini::get_or(l.ini.as_ref(), k, "100")
                .trim()
                .parse::<f32>()
                .unwrap_or(100.0)
                / 100.0
        };
        l.music_volume = pct("MusicVolume");
        l.effect_volume = pct("SFXVolume");
        l.apply_ini_volume();
        l.load_sounds(&cc.egui_ctx);
        l
    }

    /// `Program.LoadIniFile()`: the file again; its language, or ours
    /// written into the settings in memory when it names none.
    fn load_ini(&mut self) {
        self.ini = self.settings_path.as_deref().and_then(Settings::load);
        match self.ini.as_ref().and_then(|s| s.get("Language")) {
            Some(l) => l.clone_into(&mut self.language),
            None => self
                .ini
                .get_or_insert_with(Settings::default)
                .set("Language", &self.language),
        }
    }

    /// `Program.SaveIniFile()`.
    fn save_ini(&mut self) -> Result<(), String> {
        let (Some(path), Some(s)) = (&self.settings_path, &self.ini) else {
            return Ok(());
        };
        std::fs::write(path, s.to_bytes()).map_err(|e| format!("{}: {e}", path.display()))?;
        crate::ini::get_or(self.ini.as_ref(), "Language", "us").clone_into(&mut self.language);
        Ok(())
    }

    /// Ours, not the original's: with no settings file yet, a game start
    /// writes one holding the system's language (`load_ini` put it into the
    /// settings in memory), so the first run isn't in Japanese, the game's
    /// default without a file. The game fills in the other keys
    /// (docs/formats/launcher.md, "Differences").
    fn write_first_settings(&mut self) {
        if self.settings_path.as_deref().is_none_or(Path::exists) {
            return;
        }
        if let Err(e) = self.save_ini() {
            eprintln!("ffx-rust-launcher: {e}");
        }
    }

    /// The master volume of the settings: `MasterVolume`, 0 when muted.
    fn apply_ini_volume(&self) {
        let ini = self.ini.as_ref();
        let master = if crate::ini::get_or(ini, "Mute", "Off") == "Off" {
            crate::ini::get_or(ini, "MasterVolume", "100")
                .trim()
                .parse::<u8>()
                .unwrap_or(100)
        } else {
            0
        };
        self.set_master(master);
    }

    /// `OnVolumeChanged(val)`.
    fn set_master(&self, percent: u8) {
        let m = f32::from(percent) / 100.0;
        self.sound
            .set_volumes(self.music_volume * m, self.effect_volume * m);
    }

    fn load_sounds(&self, ctx: &egui::Context) {
        let Some(data) = &self.assets.data else {
            return;
        };
        let music = data.read(&format!("{}metamenu.ogg", menu::MENU));
        let moved = data.read(&format!("{}metaMenu_SFX_Move.VAG", menu::MENU));
        let confirm = data.read(&format!("{}metaMenu_SFX_Comfirme.VAG", menu::MENU));
        let sounds = self.sounds.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let moved = moved.as_deref().and_then(audio::decode_vag).map(Arc::new);
            let confirm = confirm.as_deref().and_then(audio::decode_vag).map(Arc::new);
            if let Ok(mut s) = sounds.lock() {
                s.moved = moved;
                s.confirm = confirm;
            }
            let music = music.as_deref().and_then(audio::decode_ogg).map(Arc::new);
            if let Ok(mut s) = sounds.lock() {
                s.music = music;
            }
            ctx.request_repaint();
        });
    }

    fn selector(&self) -> Selector {
        Selector {
            language: self.language.clone(),
            small: self.small.unwrap_or(false),
        }
    }

    /// `InitializeActiveRect` and the title (`MainForm_Load`): the layout,
    /// pictures and texts of the language.
    fn load_language(&mut self, ctx: &egui::Context) {
        let sel = self.selector();
        if let Some(root) = self.assets.xml(&format!("{}SettingsLoc.xml", menu::MENU)) {
            self.texts = Texts::parse(&root, &sel);
        }
        let layout = self
            .assets
            .xml(&format!("{}MenuActiveRects.xml", menu::MENU))
            .and_then(|r| Layout::parse(&r, &sel));
        match layout {
            Some(l) => {
                self.labels = l
                    .entries
                    .iter()
                    .map(|e| {
                        FALLBACK
                            .iter()
                            .find(|f| f.0 == e.action)
                            .map_or("", |f| f.2)
                    })
                    .collect();
                self.hovered = vec![false; l.entries.len()];
                self.layout = l;
            }
            None => {
                self.layout = fallback_layout();
                self.labels = FALLBACK.iter().map(|f| f.2).collect();
                self.hovered = vec![false; FALLBACK.len()];
                if self.small == Some(true) {
                    // the plain menu is drawn at half size
                    self.layout.width /= 2;
                    self.layout.height /= 2;
                    for e in &mut self.layout.entries {
                        e.rect = rect(
                            e.rect.left / 2,
                            e.rect.top / 2,
                            e.rect.width / 2,
                            e.rect.height / 2,
                        );
                    }
                }
            }
        }
        let title = self
            .texts
            .title
            .clone()
            .unwrap_or_else(|| "FINAL FANTASY X/X-2 Launcher".to_owned());
        ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
    }

    /// The picture folder of the language (`Program.LanguagePath`; English's
    /// when the language has none).
    fn picture(&mut self, ctx: &egui::Context, name: &str) -> Option<TextureHandle> {
        let lang = settings::language_path(&self.language).to_owned();
        self.assets
            .texture(ctx, &format!("{}{lang}/{name}", menu::MENU))
            .or_else(|| {
                self.assets
                    .texture(ctx, &format!("{}us/{name}", menu::MENU))
            })
    }

    fn play(&self, which: fn(&Sounds) -> Option<Arc<Pcm>>) {
        if let Some(p) = self.sounds.lock().ok().and_then(|s| which(&s)) {
            self.sound.play_effect(p);
        }
    }

    fn modal(&self) -> bool {
        self.dialog.is_some()
            || self.settings_window.is_some()
            || self.credits.is_some()
            || self.message.is_some()
            || self.closing
    }

    /// Whether this system can start what the entry starts.
    fn unavailable(action: Action) -> Option<&'static str> {
        if cfg!(windows) {
            return None;
        }
        match action {
            Action::Ffx2 | Action::LastMission => Some(
                "ffx-rust plays FINAL FANTASY X only. FINAL FANTASY X-2 and Last Mission need the original game on Windows.",
            ),
            Action::EternalCalm => {
                Some("ffx-rust can't play Eternal Calm yet. It needs the original game on Windows.")
            }
            Action::Credits => {
                Some("The credits and bonus audio need the original game on Windows.")
            }
            _ => None,
        }
    }

    /// `RunExeAndExit`: starts it and closes once the confirm sound ends,
    /// or says why it can't.
    fn run(&mut self, program: Option<PathBuf>, args: &[&str], in_game_dir: bool) {
        let Some(program) = program else {
            self.message = Some("The game was not found. Start the launcher from the game folder, or set FFX_GAME_DIR.".to_owned());
            return;
        };
        self.write_first_settings();
        let dir = if in_game_dir { self.game.clone() } else { None };
        match system::start(&program, args, dir.as_deref()) {
            Ok(()) => self.closing = true,
            Err(e) => self.message = Some(e),
        }
    }

    fn act(&mut self, action: Action, ctx: &egui::Context) {
        if let Some(why) = Self::unavailable(action) {
            self.message = Some(why.to_owned());
            return;
        }
        let in_game = |g: &Option<PathBuf>, exe: &str| {
            g.as_ref()
                .map(|g| menu::child_ci(g, exe).unwrap_or_else(|| g.join(exe)))
        };
        match action {
            // ffx-rust beside the launcher, no arguments: a player's run
            Action::Ffx => {
                // ffx-rust.exe without the Visual C++ runtime would not
                // start, and from here nothing would say why
                #[cfg(windows)]
                if let Some(text) = crate::shell::missing_vc_runtime() {
                    self.message = Some(text);
                    return;
                }
                self.run(system::ffx_rust(), &[], false);
            }
            Action::EternalCalm => self.run(in_game(&self.game, "FFX.exe"), &["_ECalm"], true),
            Action::Ffx2 => self.run(in_game(&self.game, "FFX-2.exe"), &[], true),
            Action::LastMission => self.run(
                in_game(&self.game, "FFX-2.exe"),
                &["FFX2_LASTMISSION"],
                true,
            ),
            Action::Credits => self.run(in_game(&self.game, "FFX&X-2_Will.exe"), &[], true),
            Action::Credits2014 => {
                self.credits = Credits::new(
                    ctx,
                    &mut self.assets,
                    &self.language,
                    self.small.unwrap_or(false),
                );
                if self.credits.is_none() {
                    self.message =
                        Some("The staff roll needs the game's data/metamenu.vbf.".to_owned());
                }
            }
            Action::Settings => {
                // OnConfigClicked remembers the language, then ConfigForm_Load
                // reads the file again
                self.language_before =
                    crate::ini::get_or(self.ini.as_ref(), "Language", "en").to_owned();
                self.load_ini();
                let display = system::display_modes().unwrap_or_else(|| {
                    // the monitor in pixels, as display modes are
                    let (size, ppp) = ctx.input(|i| {
                        let v = i.viewport();
                        (
                            v.monitor_size.unwrap_or(Vec2::new(1920.0, 1080.0)),
                            v.native_pixels_per_point.unwrap_or(1.0),
                        )
                    });
                    let size = size * ppp;
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    // a monitor's size
                    system::modes_up_to(size.x as u32, size.y as u32)
                });
                let mut d = DialogWindow::new(
                    self.ini.as_ref(),
                    &self.texts,
                    &display,
                    self.setting_icon.clone(),
                );
                d.mods_summary = self.mods_state().summary();
                self.dialog = Some(d);
            }
        }
    }

    /// The installed mods and the player's choices for them.
    fn mods_state(&self) -> crate::mods::State {
        let settings_dir = self.settings_path.as_deref().and_then(Path::parent);
        crate::mods::State::load(&crate::mods::roots(self.game.as_deref()), settings_dir)
    }

    fn after_dialog(&mut self, ctx: &egui::Context, language_before: &str) {
        self.dialog = None;
        self.settings_window = None;
        if crate::ini::get_or(self.ini.as_ref(), "Language", "en") != language_before {
            self.load_language(ctx);
        }
        self.load_ini();
        self.apply_ini_volume();
    }

    fn draw_menu(&mut self, ui: &egui::Ui) {
        let ctx = ui.ctx().clone();
        let painter = ui.painter().clone();
        let full = egui::Rect::from_min_size(Pos2::ZERO, size_of(&self.layout));
        let uv = egui::Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        let bg = self.layout.background.clone();
        if let Some(t) = self.picture(&ctx, &bg) {
            painter.image(t.id(), full, uv, Color32::WHITE);
        } else {
            plain_background(&painter, full);
        }
        let entries = self.layout.entries.clone();
        for (i, e) in entries.iter().enumerate() {
            let r = to_rect(e.rect);
            let tex = if self.assets.data.is_some() {
                self.picture(&ctx, &e.image)
            } else {
                None
            };
            let lit = self.hovered[i];
            match tex {
                Some(t) if lit => {
                    painter.image(t.id(), r, uv, Color32::WHITE);
                }
                Some(_) => {}
                None => plain_entry(&painter, r, self.labels.get(i).copied().unwrap_or(""), lit),
            }
            if lit && let Some(why) = Self::unavailable(e.action) {
                hint(&painter, full, why);
            }
        }
        // the version, bottom right (MainForm's constructor)
        let small = self.small.unwrap_or(false);
        let font = FontId::new(
            if small { 12.0 } else { 16.0 },
            FontFamily::Name(ARIAL.into()),
        );
        let g = painter.layout_no_wrap(self.version.clone(), font, Color32::WHITE);
        let pos = full.max - g.size() - Vec2::splat(4.0);
        let (edge_alpha, fill_alpha) = if small { (200, 240) } else { (128, 200) };
        outlined(
            &painter,
            pos,
            &g,
            Color32::from_black_alpha(edge_alpha),
            Color32::from_white_alpha(fill_alpha),
            if small { 0.75 } else { 1.0 },
        );
    }

    /// `Program.IsSmall` and the window's size: the menu at 640 x 360
    /// when the screen is under 720 high (in the points the menu is drawn
    /// in). The first frames may report another monitor, or none, before
    /// the window is placed and scaled, and the window manager may undo an
    /// early resize: both looked at again for up to two seconds, then the
    /// size is fixed (`FormBorderStyle.FixedSingle`, no maximize box).
    fn settle_size(&mut self, ctx: &egui::Context) {
        let (monitor, outer, inner) = ctx.input(|i| {
            let v = i.viewport();
            (v.monitor_size, v.outer_rect, v.inner_rect)
        });
        let small = monitor.is_some_and(|s| s.y < 720.0);
        let early = self.started.elapsed() < Duration::from_secs(1);
        if (early || self.small.is_none()) && self.small != Some(small) {
            self.small = Some(small);
            self.load_language(ctx);
            if let Some(outer) = outer {
                // keep it centred where it was
                let size = size_of(&self.layout);
                ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(
                    outer.center() - size / 2.0,
                ));
            }
        }
        let size = size_of(&self.layout);
        let right = inner.is_some_and(|r| (r.size() - size).length() < 1.5);
        if !right {
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
        }
        if (right && !early) || self.started.elapsed() > Duration::from_secs(2) {
            self.fixed = true;
            ctx.send_viewport_cmd(egui::ViewportCommand::Resizable(false));
        } else {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }

    fn input(&mut self, ctx: &egui::Context) {
        let (entered, action) = menu_pointer(ctx, &self.layout.entries, &mut self.hovered);
        if entered {
            self.play(|s| s.moved.clone());
        }
        if let Some(action) = action {
            self.play(|s| s.confirm.clone());
            self.act(action, ctx);
        }
    }
}

fn menu_pointer(
    ctx: &egui::Context,
    entries: &[menu::Entry],
    hovered: &mut [bool],
) -> (bool, Option<Action>) {
    let (hover_pos, click_pos) = ctx.input(|i| {
        let mut releases = i.events.iter().filter_map(|event| match event {
            egui::Event::PointerButton {
                pos,
                button,
                pressed: false,
                ..
            } if i.pointer.button_clicked(*button) => Some(*pos),
            _ => None,
        });
        // A button can have more than one release in a frame. In that case
        // egui only tells us that at least one of them was a click.
        let click_pos = releases.next().filter(|_| releases.next().is_none());
        (i.pointer.hover_pos(), click_pos)
    });
    let mut entered = false;
    for (i, entry) in entries.iter().enumerate() {
        let inside = hover_pos.is_some_and(|p| to_rect(entry.rect).contains(p));
        entered |= inside && !hovered[i];
        hovered[i] = inside;
    }
    let action = click_pos.and_then(|pos| {
        entries
            .iter()
            .find(|entry| to_rect(entry.rect).contains(pos))
            .map(|entry| entry.action)
    });
    (entered, action)
}

impl eframe::App for Launcher {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if !self.fixed {
            self.settle_size(&ctx);
        }
        if let Ok(mut s) = self.sounds.lock()
            && !s.started
            && let Some(m) = s.music.clone()
        {
            s.started = true;
            self.sound.play_music(m);
        }
        if self.modal() {
            self.hovered.iter_mut().for_each(|h| *h = false);
        } else {
            self.input(&ctx);
        }
        self.draw_menu(ui);

        if let Some(c) = &mut self.credits
            && !c.show(ui, size_of(&self.layout))
        {
            self.credits = None;
        }

        if let Some(d) = &mut self.dialog {
            let before = self.language_before.clone();
            let main = ctx.input(|i| i.viewport().outer_rect);
            let out = d.show(&ctx, &mut self.assets, main);
            let snapshot = d.dialog.clone();
            if let Some(v) = out.volume {
                self.set_master(v);
            }
            match out.outcome {
                Outcome::Open => {}
                Outcome::Apply | Outcome::Ok => {
                    if let Some(d) = &self.dialog {
                        d.dialog.save_into(&mut self.ini);
                    }
                    if let Err(e) = self.save_ini() {
                        self.message = Some(e);
                    }
                    // Apply keeps the dialog (and its texts) open; the menu
                    // follows a new language when it closes
                    if out.outcome == Outcome::Ok {
                        self.after_dialog(&ctx, &before);
                    }
                }
                Outcome::Cancel => self.after_dialog(&ctx, &before),
                Outcome::Mods => {
                    if self.settings_window.is_none() {
                        self.settings_window = Some(crate::settings_window::SettingsWindow::new(
                            snapshot,
                            self.mods_state(),
                            self.setting_icon.clone(),
                        ));
                    }
                }
            }
        }

        if let Some(w) = &mut self.settings_window {
            use crate::settings_window::Outcome as S;
            let over = ctx.input(|i| i.viewport().outer_rect);
            let outcome = w.show(&ctx, over);
            if matches!(outcome, S::Ok | S::Apply) {
                // the SETTING window follows what was chosen here
                if let Some(d) = &mut self.dialog {
                    d.dialog = w.dialog.clone();
                    d.dialog.save_into(&mut self.ini);
                    d.mods_summary = w.state.summary();
                }
                let volume = if w.dialog.mute { 0 } else { w.dialog.volume };
                if let Err(e) = w.state.save() {
                    self.message = Some(e);
                }
                if let Err(e) = self.save_ini() {
                    self.message = Some(e);
                }
                self.set_master(volume);
            }
            if matches!(outcome, S::Ok | S::Cancel) {
                self.settings_window = None;
            }
        }

        if let Some(text) = self.message.clone() {
            let r = egui::Modal::new(egui::Id::unique("message")).show(&ctx, |ui| {
                ui.set_max_width(360.0);
                ui.label(text);
                ui.add_space(8.0);
                ui.vertical_centered(|ui| ui.button("OK").clicked()).inner
            });
            if r.inner || r.should_close() {
                self.message = None;
                if self.closing {
                    self.closing = false;
                }
            }
        }

        if self.closing {
            if self.sound.effect_playing() {
                ctx.request_repaint_after(Duration::from_millis(50));
            } else {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }
}

/// The menu's size in points.
#[must_use]
#[allow(clippy::cast_precision_loss)]
pub fn size_of(l: &Layout) -> Vec2 {
    Vec2::new(l.width as f32, l.height as f32)
}

fn fallback_layout() -> Layout {
    Layout {
        width: 1280,
        height: 720,
        background: "titlemenu.png".to_owned(),
        entries: FALLBACK
            .iter()
            .map(|(action, rect, _)| menu::Entry {
                rect: *rect,
                image: String::new(),
                action: *action,
            })
            .collect(),
    }
}

fn plain_background(p: &egui::Painter, r: egui::Rect) {
    p.rect_filled(r, 0.0, Color32::from_rgb(12, 18, 36));
    let panel = egui::Rect::from_min_max(
        Pos2::new(r.min.x + r.width() * 0.065, r.min.y),
        Pos2::new(r.min.x + r.width() * 0.355, r.max.y),
    );
    p.rect_filled(panel, 0.0, Color32::from_rgb(30, 30, 34));
    p.text(
        Pos2::new(r.min.x + r.width() * 0.68, r.min.y + r.height() * 0.25),
        egui::Align2::CENTER_CENTER,
        "FINAL FANTASY X | X-2\nHD Remaster",
        FontId::new(r.height() / 18.0, FontFamily::Name(ARIAL.into())),
        Color32::from_gray(230),
    );
}

fn plain_entry(p: &egui::Painter, r: egui::Rect, label: &str, lit: bool) {
    let tall = r.height() > 40.0 || r.height() > 20.0 && r.width() < 200.0;
    if tall {
        p.rect_filled(r, 2.0, Color32::from_rgb(10, 10, 14));
        let stroke = if lit {
            Color32::from_rgb(110, 150, 255)
        } else {
            Color32::from_gray(150)
        };
        p.rect_stroke(
            r,
            2.0,
            egui::Stroke::new(1.5, stroke),
            egui::StrokeKind::Inside,
        );
    }
    let color = if lit {
        Color32::WHITE
    } else {
        Color32::from_gray(200)
    };
    let size = (r.height() / if tall { 3.4 } else { 2.0 }).min(20.0);
    let align = if tall {
        egui::Align2::CENTER_CENTER
    } else {
        egui::Align2::RIGHT_CENTER
    };
    let at = if tall {
        r.center()
    } else {
        Pos2::new(r.max.x - 4.0, r.center().y)
    };
    p.text(
        at,
        align,
        label,
        FontId::new(size, FontFamily::Name(ARIAL.into())),
        color,
    );
}

/// Why an entry can't start here, at the bottom of the menu.
fn hint(p: &egui::Painter, full: egui::Rect, text: &str) {
    let font = FontId::new(
        (full.height() / 40.0).max(11.0),
        FontFamily::Name(SANS.into()),
    );
    let g = p.layout(text.to_owned(), font, Color32::WHITE, full.width() * 0.6);
    let at = Pos2::new(
        full.center().x - g.size().x / 2.0 + full.width() * 0.15,
        full.max.y - g.size().y - 20.0,
    );
    p.rect_filled(
        egui::Rect::from_min_size(at, g.size()).expand(8.0),
        4.0,
        Color32::from_black_alpha(190),
    );
    p.galley(at, g, Color32::WHITE);
}

/// Text with an outline (the original draws a path's outline, then fills
/// it).
pub fn outlined(
    p: &egui::Painter,
    pos: Pos2,
    g: &Arc<egui::Galley>,
    edge: Color32,
    fill: Color32,
    width: f32,
) {
    for (dx, dy) in [
        (-1.0, 0.0),
        (1.0, 0.0),
        (0.0, -1.0),
        (0.0, 1.0),
        (-0.7, -0.7),
        (0.7, -0.7),
        (-0.7, 0.7),
        (0.7, 0.7),
    ] {
        p.galley_with_override_text_color(pos + Vec2::new(dx, dy) * width, g.clone(), edge);
    }
    p.galley_with_override_text_color(pos, g.clone(), fill);
}

/// The fonts: the system's look-alikes of the original's (Microsoft Sans
/// Serif, Arial, Arial Bold), CJK fonts behind them, egui's own last.
fn install_fonts(ctx: &egui::Context) {
    let found = system::fonts();
    let mut defs = egui::FontDefinitions::default();
    let mut add = |name: &str, path: &PathBuf| -> bool {
        let Ok(bytes) = std::fs::read(path) else {
            return false;
        };
        defs.font_data
            .insert(name.to_owned(), Arc::new(egui::FontData::from_owned(bytes)));
        true
    };
    let mut cjk = Vec::new();
    for (i, p) in found.cjk.iter().enumerate() {
        let n = format!("cjk{i}");
        if add(&n, p) {
            cjk.push(n);
        }
    }
    let base: Vec<String> = defs
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    for (family, file) in [
        (SANS, &found.sans),
        (ARIAL, &found.arial),
        (ARIAL_BOLD, &found.arial_bold),
    ] {
        let mut list = Vec::new();
        if let Some(f) = file
            && add(family, f)
        {
            list.push(family.to_owned());
        }
        list.extend(cjk.iter().cloned());
        list.extend(base.iter().cloned());
        defs.families.insert(FontFamily::Name(family.into()), list);
    }
    if let Some(p) = defs.families.get_mut(&FontFamily::Proportional) {
        p.extend(cjk);
    }
    ctx.set_fonts(defs);
}

/// A picture as a window icon.
#[must_use]
pub fn icon_data(p: &menu::Picture) -> Arc<egui::IconData> {
    Arc::new(egui::IconData {
        rgba: p.rgba.clone(),
        width: p.width,
        height: p.height,
    })
}

#[cfg(test)]
mod pointer_tests {
    use super::*;

    #[test]
    fn play_dispatches_on_release_when_pointer_gone() {
        let layout = fallback_layout();
        let ctx = egui::Context::default();
        let mut hovered = vec![false; layout.entries.len()];
        let mut dispatch = |events, time| {
            let mut result = (false, None);
            // egui 0.37 asserts on a dropped, unhandled texture upload
            ctx.run_ui(
                egui::RawInput {
                    events,
                    time: Some(time),
                    ..Default::default()
                },
                |ui| result = menu_pointer(ui.ctx(), &layout.entries, &mut hovered),
            )
            .textures_delta
            .clear();
            result
        };
        let play = to_rect(layout.entries[0].rect).center();
        let button = |pos, pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };

        // Hovering alone is not an activation.
        assert_eq!(
            dispatch(vec![egui::Event::PointerMoved(play)], 0.0),
            (true, None)
        );
        assert_eq!(dispatch(vec![button(play, true)], 0.02), (false, None));
        assert_eq!(
            dispatch(vec![button(play, false), egui::Event::PointerGone], 0.04),
            (false, Some(Action::Ffx))
        );
        assert_eq!(dispatch(vec![], 0.06), (false, None));

        let outside = Pos2::new(580.0, 350.0);
        assert_eq!(
            dispatch(
                vec![egui::Event::PointerMoved(outside), button(outside, true)],
                0.08
            ),
            (false, None)
        );
        assert_eq!(dispatch(vec![button(outside, false)], 0.1), (false, None));

        // Real Windows delivery can batch all five events in one frame.
        let start = play - egui::vec2(1.0, 0.0);
        assert_eq!(
            dispatch(
                vec![
                    egui::Event::PointerMoved(start),
                    button(start, true),
                    egui::Event::PointerMoved(play),
                    button(play, false),
                    egui::Event::PointerGone,
                ],
                0.12
            ),
            (false, Some(Action::Ffx))
        );
        // A later move into Play cannot turn an outside release into Play.
        assert_eq!(
            dispatch(
                vec![
                    egui::Event::PointerMoved(outside),
                    button(outside, true),
                    button(outside, false),
                    egui::Event::PointerMoved(play),
                    egui::Event::PointerGone,
                ],
                0.14
            ),
            (false, None)
        );
        // Losing the pointer during a press cannot activate Play.
        assert_eq!(
            dispatch(
                vec![
                    egui::Event::PointerMoved(play),
                    button(play, true),
                    egui::Event::PointerGone,
                ],
                0.16
            ),
            (false, None)
        );
    }
}
