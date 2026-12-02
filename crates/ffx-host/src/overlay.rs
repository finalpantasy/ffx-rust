//! The in-game overlay for mods (docs/mods.md, "The overlay"): the mod
//! window (F8), the mods' corner text, and the keys the mods read.
//!
//! - **On when** mods run in a run that shows a window to a player: not
//!   under the harness (`FFX_HARNESS`), not in replays, not without mods
//!   (the game fixes mod alone is no mod here, `Loaded::runs_other_mods`;
//!   [`init`]). `FFX_OVERLAY=0` turns it off, `FFX_OVERLAY=1` on under the
//!   harness too, `FFX_OVERLAY=open` with the window open from the start.
//!   Off, every entry point returns at once and nothing of
//!   the game changes.
//! - **Drawing** ([`draw`], the D3D11 layer's `Present`, before the
//!   back end presents): egui lays out the corner texts and the window,
//!   and the layer draws its triangles over the back buffer with objects
//!   of its own (`crate::gfx::overlay`: a vertex and an index buffer, the
//!   font atlas, a small shader), so the D3D11 device and the wgpu one
//!   show the same. Nothing to show: nothing is laid out or drawn. The
//!   same triangles as the last frame: the buffers stay, only the draws
//!   are made again.
//! - **Input** ([`message`], the `PeekMessage` port, the game's main
//!   thread): the window's key and mouse messages, on both platforms.
//!   F8 opens and closes the window and never reaches the game. While it
//!   is open the mouse goes to the window, and the keys too while a text
//!   field has the focus (then the keyboard's `GetDeviceState` reads no
//!   key held either, [`keyboard_taken`]); closed, the game gets every
//!   message as before.
//! - **The mods' keys** ([`frame`], `Renderer_PresentFlip`, the render
//!   thread): the keys held and the presses since the last frame, with
//!   the modifiers held at each press, handed to the SDK with the mods'
//!   `Frame` event, before the frame is presented (`Keys` in C#).
//! - **Settings** (the window): every mod with its settings as its
//!   `settings.default.toml` describes them (`ffx_mod_settings::schema`).
//!   A change reaches the mod at its next frame (the SDK's
//!   `SettingsChanged`, `ctx.Settings` holding the new values) and is
//!   written into the player's `settings.toml` once the control is let
//!   go (`ffx_mod_settings::write_changes`: the changed lines only, the
//!   comments kept). A mod's own live changes (its hotkeys) show in the
//!   window (`ModSettings.Show`, [`show_values`]). On and off write
//!   `mods.toml` and take effect at the next start.

// the window's and the messages' short names (x, y, w, h, s for the state)
#![allow(clippy::many_single_char_names)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::Instant;

use ffx_mod_settings::{Group, Kind, ModsFile, Setting, Value};

use crate::mods::Mod;

/// F8.
const VK_F8: u32 = 0x77;
const VK_SHIFT: u32 = 0x10;
const VK_CONTROL: u32 = 0x11;
const VK_MENU: u32 = 0x12;

const WM_KEYDOWN: u32 = 0x0100;
const WM_KEYUP: u32 = 0x0101;
const WM_CHAR: u32 = 0x0102;
const WM_SYSKEYDOWN: u32 = 0x0104;
const WM_SYSKEYUP: u32 = 0x0105;
const WM_SYSCHAR: u32 = 0x0106;
const WM_MOUSEMOVE: u32 = 0x0200;
const WM_LBUTTONDOWN: u32 = 0x0201;
const WM_LBUTTONUP: u32 = 0x0202;
const WM_RBUTTONDOWN: u32 = 0x0204;
const WM_RBUTTONUP: u32 = 0x0205;
const WM_MBUTTONDOWN: u32 = 0x0207;
const WM_MBUTTONUP: u32 = 0x0208;
const WM_MOUSEWHEEL: u32 = 0x020a;

/// A press as the SDK gets it: the virtual key, then [`PRESS_REPEAT`],
/// [`PRESS_CTRL`], [`PRESS_SHIFT`], [`PRESS_ALT`].
pub const PRESS_REPEAT: u16 = 0x100;
/// Ctrl was held.
pub const PRESS_CTRL: u16 = 0x200;
/// Shift was held.
pub const PRESS_SHIFT: u16 = 0x400;
/// Alt was held.
pub const PRESS_ALT: u16 = 0x800;

/// Seconds after the last change before the window writes the files.
const WRITE_DELAY: f64 = 0.4;

/// Whether the overlay is on (mods run, a player's run).
static ON: AtomicBool = AtomicBool::new(false);
/// Whether a text field of the window has the keyboard.
static KEYBOARD: AtomicBool = AtomicBool::new(false);
/// Whether the window is open.
static OPEN: AtomicBool = AtomicBool::new(false);
static STATE: Mutex<Option<State>> = Mutex::new(None);
static SAVE_NOTICE: Mutex<Option<(Instant, String)>> = Mutex::new(None);
static NOTICE_ON: AtomicBool = AtomicBool::new(false);

/// Pass a save warning from the file host to the next rendered frames.
pub(crate) fn save_notice(text: String) {
    if std::env::var("FFX_OVERLAY").as_deref() == Ok("0") {
        return;
    }
    if let Ok(mut notice) = SAVE_NOTICE.lock() {
        *notice = Some((Instant::now(), text));
        NOTICE_ON.store(true, Ordering::Release);
    }
}

pub(crate) fn wants_paint() -> bool {
    on() || NOTICE_ON.load(Ordering::Acquire)
}

fn active_save_notice() -> Option<String> {
    if !NOTICE_ON.load(Ordering::Acquire) {
        return None;
    }
    let mut notice = SAVE_NOTICE.lock().ok()?;
    if notice
        .as_ref()
        .is_some_and(|(at, _)| at.elapsed().as_secs() >= 12)
    {
        *notice = None;
        NOTICE_ON.store(false, Ordering::Release);
    }
    notice.as_ref().map(|(_, text)| text.clone())
}

fn draw_save_notice(ctx: &egui::Context, text: &str) {
    egui::Area::new(egui::Id::unique("ffx-save-warning"))
        .anchor(egui::Align2::CENTER_TOP, egui::vec2(0.0, 16.0))
        .interactable(false)
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            egui::Frame::new()
                .fill(egui::Color32::from_black_alpha(218))
                .corner_radius(4.0)
                .inner_margin(egui::Margin::symmetric(12, 8))
                .show(ui, |ui| {
                    ui.colored_label(egui::Color32::from_rgb(255, 222, 142), text);
                });
        });
}

/// The colours the mods' lines take (RGBA).
fn color(rgba: u32) -> egui::Color32 {
    let [r, g, b, a] = rgba.to_be_bytes();
    egui::Color32::from_rgba_unmultiplied(r, g, b, a)
}

/// A corner of the screen, or the mod's part of the mod window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
    /// Under the mod's settings in the mod window (`ModOverlay.ShowInWindow`).
    Window,
}

impl Corner {
    fn of(n: u32) -> Self {
        match n {
            0 => Self::TopLeft,
            2 => Self::BottomLeft,
            3 => Self::BottomRight,
            255 => Self::Window,
            _ => Self::TopRight,
        }
    }

    fn align(self) -> (egui::Align2, egui::Vec2) {
        const M: f32 = 10.0;
        match self {
            Self::TopLeft => (egui::Align2::LEFT_TOP, egui::vec2(M, M)),
            Self::TopRight => (egui::Align2::RIGHT_TOP, egui::vec2(-M, M)),
            Self::BottomLeft => (egui::Align2::LEFT_BOTTOM, egui::vec2(M, -M)),
            Self::BottomRight | Self::Window => (egui::Align2::RIGHT_BOTTOM, egui::vec2(-M, -M)),
        }
    }
}

/// A mod's text in a corner: its lines and their colours.
#[derive(Debug, Clone, PartialEq)]
struct Text {
    corner: Corner,
    lines: Vec<(u32, String)>,
}

/// One input event in the window's client area, as fractions of it.
#[derive(Debug, Clone)]
enum Input {
    Move(f32, f32),
    Button(f32, f32, egui::PointerButton, bool),
    Wheel(f32),
    Key(egui::Key, bool, bool),
    Text(String),
}

/// A mod as the window shows it.
#[derive(Debug)]
#[allow(clippy::struct_excessive_bools)] // what the window shows of it
struct ModView {
    id: String,
    name: String,
    version: String,
    description: String,
    /// Whether it runs now.
    running: bool,
    /// Whether its code runs (it gets the changes at once).
    code: bool,
    /// Its `mod.toml`'s `enabled`.
    manifest_on: bool,
    /// Whether it runs at the next start (`mods.toml`).
    next_on: bool,
    groups: Vec<Group>,
    values: BTreeMap<(String, String), Value>,
    /// Its `settings.default.toml`.
    defaults: Option<PathBuf>,
    /// The player's `settings.toml`.
    settings: PathBuf,
    /// Changes not written yet.
    unwritten: Vec<(String, String, Value)>,
    /// A problem writing its file, shown in the window.
    problem: Option<String>,
}

/// The overlay's state.
struct State {
    ctx: egui::Context,
    start: Instant,
    mods: Vec<ModView>,
    /// `mods.toml`, when there is a settings folder.
    mods_toml: Option<PathBuf>,
    mods_problem: Option<String>,
    texts: BTreeMap<String, Text>,
    input: Vec<Input>,
    /// The pointer (fractions of the client area).
    pointer: Option<(f32, f32)>,
    /// The fitted image size from the last overlay draw.
    fitted_back_buffer: Option<(u32, u32)>,
    modifiers: egui::Modifiers,
    held: [bool; 256],
    presses: Vec<u16>,
    /// Changes for the mods' code, delivered at the next frame.
    to_mods: Vec<(String, Vec<(String, String)>)>,
    last_change: Option<Instant>,
    /// `ShowCursor(TRUE)` calls made for the window, undone when it closes.
    cursor_shows: u32,
    /// The last frame's vertices and indices (the painter keeps its
    /// buffers while they stay the same) and draws.
    geometry: (Vec<u8>, Vec<u32>),
    draws: Vec<crate::gfx::overlay::Draw>,
    /// Whether the window was open at the last frame drawn.
    was_open: bool,
}

fn state() -> MutexGuard<'static, Option<State>> {
    STATE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Whether the overlay is on.
#[must_use]
pub fn on() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Whether the overlay is wanted in this run: mods run, no harness, no
/// replay (`FFX_OVERLAY` decides over that).
#[must_use]
pub fn wanted(mods: bool, harness: bool, replay: bool) -> bool {
    match std::env::var("FFX_OVERLAY").as_deref() {
        Ok("0") => false,
        Ok("1" | "open") => mods,
        _ => mods && !harness && !replay,
    }
}

/// Text of a value as the SDK's settings hold it (`monitor`, `true`,
/// `120.0`).
fn sdk_text(v: &Value) -> String {
    match v {
        Value::Str(s) => s.clone(),
        other => other.to_toml(),
    }
}

/// A value from the SDK's text, as the setting's kind has it.
fn from_sdk_text(kind: Option<&Kind>, text: &str) -> Value {
    match (kind, text) {
        (_, "true") => Value::Bool(true),
        (_, "false") => Value::Bool(false),
        (Some(Kind::Number { integer: true, .. }), t) => t
            .parse::<i64>()
            .map(Value::Int)
            .or_else(|_| t.parse::<f64>().map(Value::Float))
            .unwrap_or_else(|_| Value::Str(t.to_string())),
        (Some(Kind::Number { .. }), t) => t
            .parse::<f64>()
            .map_or_else(|_| Value::Str(t.to_string()), Value::Float),
        (_, t) => Value::Str(t.to_string()),
    }
}

/// Turns the overlay on for `running` (the mods that run, in load order;
/// `found` every installed mod) with the settings folder `settings` (the
/// mods' `settings.toml` and `mods.toml`; `None`: each mod's own folder,
/// no `mods.toml`).
pub fn init(found: &[Mod], running: &[Mod], settings: Option<&Path>) {
    let mods_toml = settings.map(|d| d.join("mods.toml"));
    let file = mods_toml
        .as_deref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .map(|t| ModsFile::parse(&t))
        .unwrap_or_default();
    let mut mods = Vec::new();
    let others = found
        .iter()
        .filter(|m| !running.iter().any(|r| r.id == m.id));
    for (m, is_running) in running
        .iter()
        .map(|m| (m, true))
        .chain(others.map(|m| (m, false)))
    {
        let defaults = m.dir.join("settings.default.toml");
        let defaults_text = std::fs::read_to_string(&defaults).ok();
        let groups = defaults_text
            .as_deref()
            .map(ffx_mod_settings::schema)
            .unwrap_or_default();
        let data = settings.map_or_else(|| m.dir.clone(), |d| d.join("mods").join(&m.id));
        let settings_path = data.join("settings.toml");
        let mut values = defaults_text
            .as_deref()
            .map(ffx_mod_settings::values)
            .unwrap_or_default();
        if let Ok(t) = std::fs::read_to_string(&settings_path) {
            values.extend(ffx_mod_settings::values(&t));
        }
        let manifest_on = m.default_on();
        mods.push(ModView {
            id: m.id.clone(),
            name: m.name().to_string(),
            version: m.manifest.version.clone().unwrap_or_default(),
            description: m.manifest.description.clone().unwrap_or_default(),
            running: is_running,
            code: is_running && m.manifest.assembly.is_some(),
            manifest_on,
            next_on: file.enabled(&m.id, manifest_on),
            groups,
            values,
            defaults: defaults_text.is_some().then_some(defaults),
            settings: settings_path,
            unwritten: Vec::new(),
            problem: None,
        });
    }
    *state() = Some(make_state(mods, mods_toml));
    ON.store(true, Ordering::Release);
    // FFX_OVERLAY=open: the window open from the start (screenshots, tests)
    if std::env::var("FFX_OVERLAY").is_ok_and(|v| v == "open") {
        OPEN.store(true, Ordering::Relaxed);
    }
    crate::log::note("overlay: on (F8: the mods' window)");
}

fn make_state(mods: Vec<ModView>, mods_toml: Option<PathBuf>) -> State {
    let ctx = egui::Context::default();
    ctx.set_visuals(egui::Visuals::dark());
    State {
        ctx,
        start: Instant::now(),
        mods,
        mods_toml,
        mods_problem: None,
        texts: BTreeMap::new(),
        input: Vec::new(),
        pointer: None,
        fitted_back_buffer: None,
        modifiers: egui::Modifiers::default(),
        held: [false; 256],
        presses: Vec::new(),
        to_mods: Vec::new(),
        last_change: None,
        cursor_shows: 0,
        geometry: (Vec::new(), Vec::new()),
        draws: Vec::new(),
        was_open: false,
    }
}

/// What [`message`] does with a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Taken {
    /// The game gets it.
    No,
    /// The overlay keeps it.
    Yes,
    /// The overlay keeps it, and the characters of the key are wanted
    /// (`TranslateMessage`).
    Translate,
}

fn is_input(message: u32) -> bool {
    matches!(message, WM_KEYDOWN..=0x0109 | WM_MOUSEMOVE..=0x020e)
}

/// Whether the overlay would keep `message` (without taking it): the
/// `PeekMessage` port then takes it off the queue for [`message`].
#[must_use]
pub fn would_take(message: u32, wparam: u32) -> bool {
    if !on() || !is_input(message) {
        return false;
    }
    let key = matches!(message, WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP);
    if key && wparam == VK_F8 {
        return true;
    }
    if !OPEN.load(Ordering::Relaxed) {
        return false;
    }
    if matches!(message, WM_MOUSEMOVE..=0x020e) {
        return true;
    }
    KEYBOARD.load(Ordering::Relaxed)
}

/// Whether the mod window is open.
#[must_use]
pub fn window_open() -> bool {
    on() && OPEN.load(Ordering::Relaxed)
}

/// Whether a text field of the window has the keyboard: the game's
/// keyboard then reads no key held.
#[must_use]
pub fn keyboard_taken() -> bool {
    on() && OPEN.load(Ordering::Relaxed) && KEYBOARD.load(Ordering::Relaxed)
}

/// The egui key of a virtual key (the ones egui's widgets use).
fn egui_key(vk: u32) -> Option<egui::Key> {
    use egui::Key as K;
    Some(match vk {
        0x08 => K::Backspace,
        0x09 => K::Tab,
        0x0d => K::Enter,
        0x1b => K::Escape,
        0x20 => K::Space,
        0x21 => K::PageUp,
        0x22 => K::PageDown,
        0x23 => K::End,
        0x24 => K::Home,
        0x25 => K::ArrowLeft,
        0x26 => K::ArrowUp,
        0x27 => K::ArrowRight,
        0x28 => K::ArrowDown,
        0x2e => K::Delete,
        0x41 => K::A,
        0x43 => K::C,
        0x56 => K::V,
        0x58 => K::X,
        0x5a => K::Z,
        _ => return None,
    })
}

/// The `lParam` point (client coordinates, signed 16-bit halves).
#[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)] // the halves
fn point(lparam: u32) -> (i32, i32) {
    (
        i32::from(lparam as u16 as i16),
        i32::from((lparam >> 16) as u16 as i16),
    )
}

/// A message the game's window got (taken off the queue): the overlay's
/// input and the mods' keys. `window` is the message's window.
#[allow(clippy::too_many_lines)] // one arm per message
pub fn message(window: u32, message: u32, wparam: u32, lparam: u32) -> Taken {
    if !on() || !is_input(message) {
        return Taken::No;
    }
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return Taken::No;
    };
    let open = OPEN.load(Ordering::Relaxed);
    if !open && s.cursor_shows > 0 {
        // closed by its button (the render thread): the cursor as before
        let p = crate::platform::get();
        for _ in 0..s.cursor_shows {
            p.show_cursor(0);
        }
        s.cursor_shows = 0;
    }
    let typing = open && KEYBOARD.load(Ordering::Relaxed);
    match message {
        WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP => {
            let down = matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN);
            let repeat = down && lparam & (1 << 30) != 0;
            let vk = wparam & 0xff;
            if down {
                crate::input::trace::window_key(vk);
            }
            let alt = lparam & (1 << 29) != 0;
            s.held[vk as usize] = down;
            s.held[VK_MENU as usize] = alt || (vk == VK_MENU && down);
            s.modifiers = egui::Modifiers {
                alt: s.held[VK_MENU as usize],
                ctrl: s.held[VK_CONTROL as usize],
                shift: s.held[VK_SHIFT as usize],
                mac_cmd: false,
                command: s.held[VK_CONTROL as usize],
            };
            if vk == VK_F8 {
                if down && !repeat {
                    toggle(s);
                }
                return Taken::Yes;
            }
            if down && !typing {
                let mut p = u16::try_from(vk).unwrap_or(0);
                if repeat {
                    p |= PRESS_REPEAT;
                }
                if s.modifiers.ctrl {
                    p |= PRESS_CTRL;
                }
                if s.modifiers.shift {
                    p |= PRESS_SHIFT;
                }
                if s.modifiers.alt {
                    p |= PRESS_ALT;
                }
                s.presses.push(p);
            }
            if open && let Some(k) = egui_key(vk) {
                s.input.push(Input::Key(k, down, repeat));
            }
            if typing {
                return if down { Taken::Translate } else { Taken::Yes };
            }
            Taken::No
        }
        WM_CHAR | WM_SYSCHAR => {
            if !typing {
                return Taken::No;
            }
            if let Some(c) = char::from_u32(wparam).filter(|c| !c.is_control()) {
                s.input.push(Input::Text(c.to_string()));
            }
            Taken::Yes
        }
        _ if !open => Taken::No,
        WM_MOUSEWHEEL => {
            #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)] // the high half
            let delta = f32::from((wparam >> 16) as u16 as i16) / 120.0;
            s.input.push(Input::Wheel(delta));
            Taken::Yes
        }
        _ => {
            let (_, r) = crate::platform::get().client_rect(window);
            let (w, h) = ((r.right - r.left).max(1), (r.bottom - r.top).max(1));
            let (x, y) = point(lparam);
            let (fx, fy) = pointer_fraction(s.fitted_back_buffer, (w, h), (x, y));
            s.pointer = Some((fx, fy));
            let button = match message {
                WM_LBUTTONDOWN | WM_LBUTTONUP => Some(egui::PointerButton::Primary),
                WM_RBUTTONDOWN | WM_RBUTTONUP => Some(egui::PointerButton::Secondary),
                WM_MBUTTONDOWN | WM_MBUTTONUP => Some(egui::PointerButton::Middle),
                _ => None,
            };
            let down = matches!(message, WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN);
            s.input.push(match button {
                Some(b) => Input::Button(fx, fy, b, down),
                None => Input::Move(fx, fy),
            });
            Taken::Yes
        }
    }
}

#[allow(clippy::cast_precision_loss, clippy::cast_sign_loss)] // client extents are positive pixels
fn pointer_fraction(
    fitted_back_buffer: Option<(u32, u32)>,
    (w, h): (i32, i32),
    (x, y): (i32, i32),
) -> (f32, f32) {
    let (x, y) = (x as f32, y as f32);
    match fitted_back_buffer.and_then(|source| {
        crate::gfx::present_viewport::Viewport::fit(source, (w as u32, h as u32))
    }) {
        Some(fit) => fit.fractions(x, y),
        None => (x / w as f32, y / h as f32),
    }
}

/// Opens or closes the window (the game's main thread: the cursor shows
/// while it is open).
fn toggle(s: &mut State) {
    let open = !OPEN.load(Ordering::Relaxed);
    OPEN.store(open, Ordering::Relaxed);
    let p = crate::platform::get();
    if open {
        // until the display count is visible
        for _ in 0..16 {
            s.cursor_shows += 1;
            if p.show_cursor(1) >= 0 {
                break;
            }
        }
    } else {
        for _ in 0..s.cursor_shows {
            p.show_cursor(0);
        }
        s.cursor_shows = 0;
        KEYBOARD.store(false, Ordering::Relaxed);
        s.input.clear();
        s.pointer = None;
    }
    crate::log::note(&format!(
        "overlay: the mods' window {}",
        if open { "opened" } else { "closed" }
    ));
}

/// What [`frame`] hands the mods: the keys held (256 bytes, 0x80 per
/// held key), the presses since the last frame, the changes of each mod's
/// settings.
#[derive(Debug, Default)]
pub struct Frame {
    /// The keys held, by virtual key.
    pub held: Vec<u8>,
    /// The presses ([`PRESS_REPEAT`] and the modifiers above the key).
    pub presses: Vec<u16>,
    /// Each mod's changed settings: its id, then (dotted key, value as
    /// text).
    pub settings: Vec<(String, Vec<(String, String)>)>,
}

/// Before a frame is presented (the render thread): the keys and the
/// settings changes for the mods' code. `None` when the overlay is off.
#[must_use]
pub fn frame() -> Option<Frame> {
    if !on() {
        return None;
    }
    let mut guard = state();
    let s = guard.as_mut()?;
    Some(Frame {
        held: s.held.iter().map(|&h| if h { 0x80 } else { 0 }).collect(),
        presses: std::mem::take(&mut s.presses),
        settings: std::mem::take(&mut s.to_mods),
    })
}

/// A mod's corner text `id` (its own id first): `data` holds the corner
/// and the lines (`u32` corner, `u32` count, then per line `u32` RGBA,
/// `u32` length and that many bytes of UTF-8); empty hides it.
pub fn set_text(id: &str, data: &[u8]) {
    if !on() {
        return;
    }
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return;
    };
    if data.is_empty() {
        s.texts.remove(id);
        return;
    }
    let word = |at: usize| -> Option<u32> {
        data.get(at..at + 4)
            .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    };
    let (Some(corner), Some(n)) = (word(0), word(4)) else {
        return;
    };
    let mut at = 8;
    let mut lines = Vec::new();
    for _ in 0..n.min(64) {
        let (Some(rgba), Some(len)) = (word(at), word(at + 4)) else {
            break;
        };
        at += 8;
        let Some(bytes) = data.get(at..at + len as usize) else {
            break;
        };
        at += len as usize;
        lines.push((rgba, String::from_utf8_lossy(bytes).into_owned()));
    }
    s.texts.insert(
        id.to_string(),
        Text {
            corner: Corner::of(corner),
            lines,
        },
    );
}

/// A mod's live values (`ModSettings.Show`: its hotkeys changed them):
/// the window shows them. `pairs` are (dotted key, value as text).
pub fn show_values(mod_id: &str, pairs: &[(String, String)]) {
    if !on() {
        return;
    }
    let mut guard = state();
    let Some(s) = guard.as_mut() else {
        return;
    };
    let Some(m) = s.mods.iter_mut().find(|m| m.id == mod_id) else {
        return;
    };
    for (dotted, text) in pairs {
        let (table, key) = dotted
            .rsplit_once('.')
            .map_or((String::new(), dotted.clone()), |(t, k)| {
                (t.to_string(), k.to_string())
            });
        let kind = m
            .groups
            .iter()
            .flat_map(|g| &g.settings)
            .find(|st| st.table == table && st.key == key)
            .map(|st| &st.kind);
        m.values.insert((table, key), from_sdk_text(kind, text));
    }
}

/// Draws the overlay over the back buffer (the D3D11 layer's `Present`):
/// `paint` draws egui's meshes and texture changes on the layer's back end
/// (`crate::gfx::overlay`). `size` is the back buffer's.
pub fn draw(size: (u32, u32), paint: impl FnOnce(&crate::gfx::overlay::Paint<'_>)) {
    draw_with_aspect_fit(size, false, paint);
}

#[allow(clippy::too_many_lines)] // one frame of egui, in order
pub(crate) fn draw_with_aspect_fit(
    size: (u32, u32),
    aspect_fit: bool,
    paint: impl FnOnce(&crate::gfx::overlay::Paint<'_>),
) {
    if !wants_paint() || size.0 == 0 || size.1 == 0 {
        return;
    }
    let notice = active_save_notice();
    let mut guard = state();
    if notice.is_some() && guard.is_none() {
        *guard = Some(make_state(Vec::new(), None));
    }
    let Some(s) = guard.as_mut() else {
        return;
    };
    s.fitted_back_buffer = aspect_fit.then_some(size);
    let open = OPEN.load(Ordering::Relaxed);
    let corner_text = s.texts.values().any(|t| t.corner != Corner::Window);
    if !corner_text && !open && !s.was_open && notice.is_none() {
        flush(s, false);
        return;
    }
    s.was_open = open;
    // points: the screen's height in 720ths, at least one pixel a point
    #[allow(clippy::cast_precision_loss)]
    let ppp = (size.1 as f32 / 720.0).clamp(1.0, 4.0);
    #[allow(clippy::cast_precision_loss)]
    let points = egui::vec2(size.0 as f32 / ppp, size.1 as f32 / ppp);
    let to_pos = |fx: f32, fy: f32| egui::pos2(fx * points.x, fy * points.y);
    let mods = s.modifiers;
    let mut events: Vec<egui::Event> = s
        .input
        .drain(..)
        .map(|i| match i {
            Input::Move(x, y) => egui::Event::PointerMoved(to_pos(x, y)),
            Input::Button(x, y, button, pressed) => egui::Event::PointerButton {
                pos: to_pos(x, y),
                button,
                pressed,
                modifiers: mods,
            },
            Input::Wheel(d) => egui::Event::MouseWheel {
                unit: egui::MouseWheelUnit::Line,
                delta: egui::vec2(0.0, d),
                phase: egui::TouchPhase::Move,
                source: egui::MouseWheelSource::Wheel,
                modifiers: mods,
            },
            Input::Key(key, pressed, repeat) => egui::Event::Key {
                key,
                physical_key: None,
                pressed,
                repeat,
                modifiers: mods,
            },
            Input::Text(t) => egui::Event::Text(t),
        })
        .collect();
    events.insert(0, egui::Event::ModifiersChanged(mods));
    if !open {
        events.push(egui::Event::PointerGone);
    }
    let raw = egui::RawInput {
        screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, points)),
        time: Some(s.start.elapsed().as_secs_f64()),
        events,
        focused: true,
        max_texture_side: Some(4096),
        ..egui::RawInput::default()
    };
    let ctx = s.ctx.clone();
    #[allow(clippy::float_cmp)] // set once per size
    if ctx.zoom_factor() != ppp {
        ctx.set_zoom_factor(ppp);
    }
    let mut changed = Vec::new();
    let mut toggles = Vec::new();
    let mut still_open = open;
    let out = ctx.run_ui(raw, |ui| {
        corner_texts(ui.ctx(), &s.texts);
        if let Some(text) = &notice {
            draw_save_notice(ui.ctx(), text);
        }
        if open {
            window(
                ui.ctx(),
                &mut still_open,
                &mut s.mods,
                &s.texts,
                s.mods_toml.is_some(),
                s.mods_problem.as_deref(),
                &mut changed,
                &mut toggles,
            );
        }
    });
    let typing = open && ctx.text_edit_focused();
    KEYBOARD.store(typing, Ordering::Relaxed);
    if !still_open && open {
        // the window's close button: as F8 (the cursor is the main
        // thread's, which the next message toggles back; here only the
        // state)
        OPEN.store(false, Ordering::Relaxed);
        KEYBOARD.store(false, Ordering::Relaxed);
    }
    for (i, table, key, value) in changed {
        apply(s, i, table, key, value);
    }
    for (i, on) in toggles {
        set_next_on(s, i, on);
    }
    flush(s, ctx.egui_is_using_pointer() || typing);
    let prims = ctx.tessellate(out.shapes, out.pixels_per_point);
    let (vertices, indices, draws) = meshes(&prims, out.pixels_per_point, size);
    let same = s.geometry.0 == vertices && s.geometry.1 == indices;
    if !same {
        s.geometry = (vertices, indices);
    }
    s.draws = draws;
    paint(&crate::gfx::overlay::Paint {
        textures: &out.textures_delta,
        geometry: (!same).then_some((&s.geometry.0[..], &s.geometry.1[..])),
        draws: &s.draws,
    });
}

/// egui's meshes for the painter: the vertices in the back buffer's
/// pixels (`crate::gfx::overlay::VERTEX_BYTES` each), the indices, one
/// draw per mesh with its clip rectangle in pixels inside the `screen`.
fn meshes(
    prims: &[egui::ClippedPrimitive],
    ppp: f32,
    screen: (u32, u32),
) -> (Vec<u8>, Vec<u32>, Vec<crate::gfx::overlay::Draw>) {
    let mut vertices = Vec::new();
    let mut indices = Vec::new();
    let mut draws = Vec::new();
    for p in prims {
        let egui::epaint::Primitive::Mesh(m) = &p.primitive else {
            continue;
        };
        if m.indices.is_empty() {
            continue;
        }
        let c = p.clip_rect;
        #[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)] // screen pixels
        let clip = [
            ((c.min.x * ppp).floor() as i32).max(0),
            ((c.min.y * ppp).floor() as i32).max(0),
            ((c.max.x * ppp).ceil() as i32).min(screen.0 as i32),
            ((c.max.y * ppp).ceil() as i32).min(screen.1 as i32),
        ];
        if clip[0] >= clip[2] || clip[1] >= clip[3] {
            continue;
        }
        let (Ok(base), Ok(first), Ok(count)) = (
            u32::try_from(vertices.len() / crate::gfx::overlay::VERTEX_BYTES),
            u32::try_from(indices.len()),
            u32::try_from(m.indices.len()),
        ) else {
            break;
        };
        for v in &m.vertices {
            for f in [v.pos.x * ppp, v.pos.y * ppp, v.uv.x, v.uv.y] {
                vertices.extend_from_slice(&f.to_le_bytes());
            }
            vertices.extend_from_slice(&v.color.to_array());
        }
        indices.extend_from_slice(&m.indices);
        draws.push(crate::gfx::overlay::Draw {
            texture: m.texture_id,
            clip,
            first,
            count,
            base,
        });
    }
    (vertices, indices, draws)
}

/// The mods' corner texts: one box per text, stacked in its corner.
fn corner_texts(ctx: &egui::Context, texts: &BTreeMap<String, Text>) {
    let mut by_corner: BTreeMap<Corner, Vec<&Text>> = BTreeMap::new();
    for t in texts.values().filter(|t| t.corner != Corner::Window) {
        by_corner.entry(t.corner).or_default().push(t);
    }
    for (corner, list) in by_corner {
        let (align, offset) = corner.align();
        egui::Area::new(egui::Id::unique(("ffx-overlay-corner", corner as u8)))
            .anchor(align, offset)
            .interactable(false)
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                for t in list {
                    egui::Frame::new()
                        .fill(egui::Color32::from_black_alpha(140))
                        .corner_radius(4.0)
                        .inner_margin(egui::Margin::symmetric(8, 5))
                        .show(ui, |ui| {
                            for (rgba, line) in &t.lines {
                                let text =
                                    egui::RichText::new(line).monospace().color(color(*rgba));
                                ui.add(
                                    egui::Label::new(text).wrap_mode(egui::TextWrapMode::Extend),
                                );
                            }
                        });
                    ui.add_space(4.0);
                }
            });
    }
}

/// The value a setting has now.
fn current(m: &ModView, st: &Setting) -> Value {
    m.values
        .get(&(st.table.clone(), st.key.clone()))
        .cloned()
        .unwrap_or_else(|| st.default.clone())
}

/// The mods' window.
#[allow(clippy::too_many_arguments)]
fn window(
    ctx: &egui::Context,
    open: &mut bool,
    mods: &mut [ModView],
    texts: &BTreeMap<String, Text>,
    can_toggle: bool,
    mods_problem: Option<&str>,
    changed: &mut Vec<(usize, String, String, Value)>,
    toggles: &mut Vec<(usize, bool)>,
) {
    egui::Window::new("Mods")
        .id(egui::Id::unique("ffx-overlay-mods"))
        .open(open)
        .collapsible(false)
        .default_size([560.0, 520.0])
        .default_pos([60.0, 60.0])
        .vscroll(true)
        .show(ctx, |ui| {
            if mods.is_empty() {
                ui.label("No mods are installed.");
            }
            for (i, m) in mods.iter_mut().enumerate() {
                let title = if m.version.is_empty() {
                    m.name.clone()
                } else {
                    format!("{}  {}", m.name, m.version)
                };
                egui::CollapsingHeader::new(egui::RichText::new(title).strong())
                    .id_salt(("ffx-overlay-mod", &m.id))
                    .default_open(i == 0)
                    .show(ui, |ui| {
                        mod_section(ui, i, m, can_toggle, changed, toggles);
                        if let Some(t) = texts.get(&format!("{}/#window", m.id))
                            && t.corner == Corner::Window
                        {
                            ui.add_space(4.0);
                            for (rgba, line) in &t.lines {
                                ui.label(egui::RichText::new(line).small().color(color(*rgba)));
                            }
                        }
                    });
            }
            if let Some(p) = mods_problem {
                ui.colored_label(egui::Color32::from_rgb(255, 115, 100), p);
            }
            ui.separator();
            ui.label(
                egui::RichText::new(
                    "Changes apply at once and are saved for your next game. F8 closes this window.",
                )
                .weak(),
            );
        });
}

fn mod_section(
    ui: &mut egui::Ui,
    i: usize,
    m: &mut ModView,
    can_toggle: bool,
    changed: &mut Vec<(usize, String, String, Value)>,
    toggles: &mut Vec<(usize, bool)>,
) {
    if !m.description.is_empty() {
        ui.label(egui::RichText::new(&m.description).weak());
    }
    ui.horizontal(|ui| {
        let mut on = m.next_on;
        let r = ui.add_enabled(can_toggle, egui::Checkbox::new(&mut on, "Use this mod"));
        if r.changed() {
            toggles.push((i, on));
        }
        let note = match (m.running, m.next_on) {
            (true, true) => "",
            (true, false) => "off from your next game",
            (false, true) => "on from your next game",
            (false, false) => "off",
        };
        if !note.is_empty() {
            ui.label(egui::RichText::new(note).weak());
        }
    });
    if let Some(p) = &m.problem {
        ui.colored_label(egui::Color32::from_rgb(255, 115, 100), p);
    }
    if m.groups.is_empty() {
        return;
    }
    if !m.running {
        ui.label(egui::RichText::new("Its settings are saved for when it runs.").weak());
    }
    let groups = m.groups.clone();
    let mut advanced: Vec<(&Group, Vec<&Setting>)> = Vec::new();
    for g in &groups {
        let plain: Vec<&Setting> = g.settings.iter().filter(|s| !s.advanced).collect();
        let adv: Vec<&Setting> = g.settings.iter().filter(|s| s.advanced).collect();
        if !plain.is_empty() {
            ui.add_space(4.0);
            if !g.label.is_empty() {
                ui.label(egui::RichText::new(&g.label).strong());
            }
            for st in plain {
                setting(ui, i, m, st, changed);
            }
        }
        if !adv.is_empty() {
            advanced.push((g, adv));
        }
    }
    if !advanced.is_empty() {
        ui.add_space(4.0);
        egui::CollapsingHeader::new("Advanced")
            .id_salt(("ffx-overlay-advanced", &m.id))
            .default_open(false)
            .show(ui, |ui| {
                for (g, list) in advanced {
                    if !g.label.is_empty() {
                        ui.label(egui::RichText::new(&g.label).strong());
                    }
                    for st in list {
                        setting(ui, i, m, st, changed);
                    }
                }
            });
    }
}

/// One setting's control.
#[allow(clippy::too_many_lines)] // one arm per kind
fn setting(
    ui: &mut egui::Ui,
    i: usize,
    m: &ModView,
    st: &Setting,
    changed: &mut Vec<(usize, String, String, Value)>,
) {
    let now = current(m, st);
    let mut push = |v: Value| changed.push((i, st.table.clone(), st.key.clone(), v));
    let id = egui::Id::unique(("ffx-overlay-setting", &m.id, &st.table, &st.key));
    let r = ui.horizontal(|ui| {
        let r = match &st.kind {
            Kind::Bool => {
                let mut b = matches!(now, Value::Bool(true));
                let r = ui.checkbox(&mut b, &st.label);
                if r.changed() {
                    push(Value::Bool(b));
                }
                r
            }
            Kind::Choice(choices) => {
                let cur = sdk_text(&now);
                let shown = choices
                    .iter()
                    .find(|(v, _)| *v == cur)
                    .map_or(cur.clone(), |(_, l)| l.clone());
                let mut pick = cur.clone();
                let r = egui::ComboBox::from_id_salt(id)
                    .selected_text(shown)
                    .show_ui(ui, |ui| {
                        for (v, l) in choices {
                            ui.selectable_value(&mut pick, v.clone(), l);
                        }
                    })
                    .response;
                ui.label(&st.label);
                if pick != cur {
                    push(Value::Str(pick));
                }
                r
            }
            Kind::Number {
                range,
                step,
                integer,
            } => {
                let mut f = now.as_f64().unwrap_or(0.0);
                let before = f;
                let r = if let Some((lo, hi)) = *range {
                    let mut s = egui::Slider::new(&mut f, lo..=hi).text(&st.label);
                    if lo > 0.0 && hi / lo >= 100.0 {
                        s = s.logarithmic(true);
                    }
                    if let Some(step) = step {
                        s = s.step_by(*step);
                    }
                    if *integer {
                        s = s.integer();
                    }
                    ui.add(s)
                } else {
                    let mut d = egui::DragValue::new(&mut f);
                    if let Some(step) = step {
                        d = d.speed(*step);
                    }
                    if *integer {
                        d = d.fixed_decimals(0);
                    }
                    let r = ui.add(d);
                    ui.label(&st.label);
                    r
                };
                #[allow(clippy::float_cmp)] // a change of the control
                if f != before {
                    #[allow(clippy::cast_possible_truncation)] // a whole setting
                    push(if *integer {
                        Value::Int(f.round() as i64)
                    } else {
                        Value::Float(f)
                    });
                }
                r
            }
            Kind::Text => {
                ui.label(&st.label);
                let mut t = ui
                    .data(|d| d.get_temp::<String>(id))
                    .unwrap_or_else(|| sdk_text(&now));
                let r = ui.text_edit_singleline(&mut t);
                if r.lost_focus() {
                    ui.data_mut(|d| d.remove::<String>(id));
                    if t != sdk_text(&now) {
                        push(Value::Str(t));
                    }
                } else if r.has_focus() {
                    ui.data_mut(|d| d.insert_temp(id, t));
                }
                r
            }
        };
        if st.restart {
            ui.label(egui::RichText::new("(from your next game)").weak());
        }
        r
    });
    if !st.help.is_empty() {
        r.inner.on_hover_text(&st.help);
    }
}

/// A change from the window: the value now, the mod's code at its next
/// frame, the file once the control is let go.
fn apply(s: &mut State, i: usize, table: String, key: String, value: Value) {
    let Some(m) = s.mods.get_mut(i) else {
        return;
    };
    m.values.insert((table.clone(), key.clone()), value.clone());
    if m.code {
        let dotted = if table.is_empty() {
            key.clone()
        } else {
            format!("{table}.{key}")
        };
        let text = sdk_text(&value);
        match s.to_mods.iter_mut().find(|(id, _)| *id == m.id) {
            Some((_, list)) => {
                list.retain(|(k, _)| *k != dotted);
                list.push((dotted, text));
            }
            None => s.to_mods.push((m.id.clone(), vec![(dotted, text)])),
        }
    }
    m.unwritten.retain(|(t, k, _)| !(*t == table && *k == key));
    m.unwritten.push((table, key, value));
    s.last_change = Some(Instant::now());
}

/// Writes the changes into the mods' `settings.toml` once nothing has
/// changed for [`WRITE_DELAY`] and no control is held (`busy`).
fn flush(s: &mut State, busy: bool) {
    let Some(at) = s.last_change else {
        return;
    };
    if busy || at.elapsed().as_secs_f64() < WRITE_DELAY {
        return;
    }
    s.last_change = None;
    for m in &mut s.mods {
        if m.unwritten.is_empty() {
            continue;
        }
        let changes = std::mem::take(&mut m.unwritten);
        m.problem = write_settings(m, &changes).err();
        if let Some(p) = &m.problem {
            crate::log::note(&format!("overlay: {}: {p}", m.id));
        }
    }
}

/// Writes `changes` into a mod's `settings.toml` (made from its defaults
/// when it has none yet).
fn write_settings(m: &ModView, changes: &[(String, String, Value)]) -> Result<(), String> {
    let text = match std::fs::read_to_string(&m.settings) {
        Ok(t) => t,
        Err(_) => m
            .defaults
            .as_deref()
            .and_then(|d| std::fs::read_to_string(d).ok())
            .unwrap_or_default(),
    };
    let next = ffx_mod_settings::write_changes(&text, changes);
    if next == text {
        return Ok(());
    }
    write_file(&m.settings, &next)
        .map_err(|e| format!("cannot save the settings in {}: {e}", m.settings.display()))
}

/// Writes `text` into `path` through a temporary file beside it.
fn write_file(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

/// Turns mod `i` on or off from the next start (`mods.toml`).
fn set_next_on(s: &mut State, i: usize, on: bool) {
    let (Some(path), Some(m)) = (s.mods_toml.as_deref(), s.mods.get_mut(i)) else {
        return;
    };
    let mut file = std::fs::read_to_string(path)
        .map(|t| ModsFile::parse(&t))
        .unwrap_or_default();
    file.set_enabled(&m.id, on);
    if on && !m.manifest_on && !file.order.contains(&m.id) {
        file.order.push(m.id.clone());
    }
    match write_file(path, &file.to_text()) {
        Ok(()) => {
            m.next_on = file.enabled(&m.id, m.manifest_on);
            s.mods_problem = None;
        }
        Err(e) => {
            let p = format!("cannot save {}: {e}", path.display());
            crate::log::note(&format!("overlay: {p}"));
            s.mods_problem = Some(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_cross_the_sdk_as_its_text() {
        assert_eq!(sdk_text(&Value::Str("monitor".into())), "monitor");
        assert_eq!(sdk_text(&Value::Float(120.0)), "120.0");
        assert_eq!(sdk_text(&Value::Bool(true)), "true");
        let int = Kind::Number {
            range: None,
            step: None,
            integer: true,
        };
        let float = Kind::Number {
            range: None,
            step: None,
            integer: false,
        };
        assert_eq!(from_sdk_text(Some(&int), "100"), Value::Int(100));
        assert_eq!(from_sdk_text(Some(&float), "0.25"), Value::Float(0.25));
        assert_eq!(from_sdk_text(None, "false"), Value::Bool(false));
        assert_eq!(from_sdk_text(None, "on"), Value::Str("on".into()));
    }

    #[test]
    fn the_overlay_is_for_players_runs_with_mods() {
        // FFX_OVERLAY is not set in the tests' environment
        if std::env::var_os("FFX_OVERLAY").is_some() {
            return;
        }
        assert!(wanted(true, false, false));
        assert!(!wanted(false, false, false));
        assert!(!wanted(true, true, false));
        assert!(!wanted(true, false, true));
    }

    #[test]
    fn corner_text_is_read_from_its_words() {
        let mut data = Vec::new();
        data.extend(1u32.to_le_bytes());
        data.extend(2u32.to_le_bytes());
        for (c, t) in [(0xffff_ffffu32, "100 fps"), (0xb3b3_b3ff, "vsync on")] {
            data.extend(c.to_le_bytes());
            data.extend(u32::try_from(t.len()).unwrap().to_le_bytes());
            data.extend(t.as_bytes());
        }
        ON.store(true, Ordering::Release);
        {
            let mut g = state();
            if g.is_none() {
                drop(g);
                init(&[], &[], None);
                g = state();
            }
            drop(g);
        }
        set_text("t.fps", &data);
        let g = state();
        let t = g.as_ref().unwrap().texts.get("t.fps").cloned().unwrap();
        drop(g);
        // off again: the other tests run without the overlay
        ON.store(false, Ordering::Release);
        assert_eq!(t.corner, Corner::TopRight);
        assert_eq!(t.lines[1], (0xb3b3_b3ff, "vsync on".to_string()));
    }
}
