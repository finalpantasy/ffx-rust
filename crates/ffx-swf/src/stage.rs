//! One game Flash screen played by Ruffle, headless (wgpu, offscreen):
//! what Iggy's player did for `FFX.exe`, mapped onto Ruffle's API
//! (`docs/formats/pc-ui.md`, "Iggy calls" and "Ruffle").
//!
//! - `IggyPlayerCallFunctionRS(name, args)` calls an AS3 function the movie
//!   registered with `ExternalInterface.addCallback`: Ruffle's
//!   `Player::call_internal_interface`, the arguments fitted to the
//!   function's count first as Iggy does ([`crate::abc::Arity::fit`]: Ruffle
//!   throws on a missing one, and the game calls `addChangeParaPageItem`
//!   with 4 of its 5).
//! - The AS3 side's `ExternalInterface.call(name, args)` reaches the game's
//!   callback (`IggySetAS3ExternalFunctionCallbackUTF8`): here an
//!   [`ExternalInterfaceProvider`] that answers with what the game answered
//!   in the recording and keeps the calls for comparison.
//! - `IggyPlayerTickRS` runs one Flash frame: `Player::tick` by one frame
//!   period (timers advance by the same time).
//! - Fonts: the movies name `$NormalFont` / `$TitleFont`; Iggy resolves
//!   them to the one font the game loads (`TBUDGothic Std B`, `box.swf`),
//!   so that font is registered as a device font under both names.
//! - Iggy draws the movie with a transparent background over the scene;
//!   Ruffle's stage is put in transparent window mode.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::fmt::Write as _;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use anyhow::{Result, anyhow};
use ruffle_core::backend::ui::FontDefinition;
use ruffle_core::context::UpdateContext;
use ruffle_core::external::{ExternalInterfaceProvider, Value};
use ruffle_core::swf;
use ruffle_core::tag_utils::SwfMovieData;
use ruffle_core::{FloatDuration, Player, PlayerBuilder, ViewportDimensions};
use ruffle_render_wgpu::backend::{
    WgpuRenderBackend, create_wgpu_instance, request_adapter_and_device,
};
use ruffle_render_wgpu::descriptors::Descriptors;
use ruffle_render_wgpu::target::TextureTarget;
use ruffle_render_wgpu::wgpu;

use crate::abc::Arity;
use crate::log::Arg;

/// Ruffle's mouse buttons ([`Stage::mouse_button`]).
pub use ruffle_core::events::MouseButton;
/// Ruffle's external value, for users of [`CallOut`] (`ffx-host`).
pub use ruffle_core::external::Value as RuffleValue;

/// Microseconds spent in `Player::render` and in the read-back of the
/// image by [`Stage::capture_premultiplied`] since the process began (the
/// host's profile reads them as tallies).
pub static RENDER_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static CAPTURE_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// The part of [`CAPTURE_US`] spent copying the mapped rows into the
/// image's own bytes (the rest is the wait for the GPU and the map).
pub static COPY_US: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// The GPU device every stage shares.
pub struct Gpu {
    descriptors: Arc<Descriptors>,
}

impl Gpu {
    /// Any adapter wgpu finds (headless).
    ///
    /// # Errors
    /// No adapter.
    pub fn new() -> Result<Self> {
        let backends = wgpu::Backends::all();
        let instance = create_wgpu_instance(backends, wgpu::BackendOptions::default(), None);
        let (adapter, device, queue) = futures::executor::block_on(request_adapter_and_device(
            backends,
            &instance,
            None,
            wgpu::PowerPreference::HighPerformance,
        ))
        .map_err(|e| anyhow!("{e}"))?;
        let info = adapter.get_info();
        eprintln!(
            "ffx-swf: wgpu {:?} on {} ({:?})",
            info.backend, info.name, info.device_type
        );
        Ok(Self {
            descriptors: Arc::new(Descriptors::new(instance, adapter, device, queue)),
        })
    }
}

impl Gpu {
    /// The device's live resources and its memory, on one line (a
    /// diagnostic of the stage thread: textures, views, buffers and bind
    /// groups wgpu holds, and the allocator's used and reserved bytes).
    #[must_use]
    pub fn report(&self) -> String {
        let d = &self.descriptors;
        let mut s = String::new();
        if let Some(r) = d.wgpu_instance.generate_report() {
            let h = &r.hub;
            let _ = write!(
                s,
                "textures {} views {} buffers {} bind_groups {} samplers {} pipelines {} | ",
                h.textures.num_allocated,
                h.texture_views.num_allocated,
                h.buffers.num_allocated,
                h.bind_groups.num_allocated,
                h.samplers.num_allocated,
                h.render_pipelines.num_allocated,
            );
        }
        if let Some(a) = d.device.generate_allocator_report() {
            let _ = write!(
                s,
                "used {} MB reserved {} MB in {} blocks",
                a.total_allocated_bytes >> 20,
                a.total_reserved_bytes >> 20,
                a.blocks.len(),
            );
            let mut big: Vec<_> = a.allocations.iter().collect();
            big.sort_by_key(|x| std::cmp::Reverse(x.size));
            for x in big.iter().take(6) {
                let _ = write!(s, " [{} MB {}]", x.size >> 20, x.name);
            }
        }
        s
    }
}

/// An `ExternalInterface.call` the movie made.
#[derive(Debug, Clone, PartialEq)]
pub struct CallOut {
    pub name: String,
    pub args: Vec<Value>,
}

/// A live answer to the movie's external calls: called with the name and
/// the arguments while the movie waits (`ffx-host` runs the game's callback
/// there); its value is the call's result in the movie.
pub type Live = Box<dyn FnMut(&str, &[Value]) -> Value>;

/// Answers the movie's external calls: with [`Answers::live`] set, live;
/// else with the recorded answers, in order per name, keeping what it was
/// asked.
#[derive(Default)]
pub struct Answers {
    pub queued: HashMap<String, VecDeque<Option<String>>>,
    pub asked: Vec<CallOut>,
    pub live: Option<Live>,
}

struct Provider(Rc<RefCell<Answers>>);

impl ExternalInterfaceProvider for Provider {
    fn call_method(&self, _context: &mut UpdateContext<'_>, name: &str, args: &[Value]) -> Value {
        let mut a = self.0.borrow_mut();
        if let Some(live) = a.live.as_mut() {
            return live(name, args);
        }
        a.asked.push(CallOut {
            name: name.to_owned(),
            args: args.to_vec(),
        });
        match a.queued.get_mut(name).and_then(VecDeque::pop_front) {
            Some(Some(s)) => Value::String(s),
            _ => Value::Undefined,
        }
    }

    fn on_callback_available(&self, _name: &str) {}

    fn get_id(&self) -> Option<String> {
        None
    }
}

/// The root timeline's frame (1-based, 0 before its first), if it is a
/// movie clip.
fn root_frame(p: &mut Player) -> Option<u16> {
    p.mutate_with_update_context(|ctx| {
        ctx.stage
            .root_clip()
            .and_then(|r| r.as_movie_clip())
            .map(|c| c.current_frame())
    })
}

/// Converts a recorded Iggy argument to Ruffle's external value.
#[must_use]
pub fn to_value(a: &Arg) -> Value {
    match a {
        Arg::Undefined | Arg::Other(_) => Value::Undefined,
        Arg::Bool(b) => Value::Bool(*b),
        Arg::Number(n) => Value::Number(*n),
        Arg::String(s) => Value::String(s.clone()),
        Arg::Strings(v) => Value::List(v.iter().cloned().map(Value::String).collect()),
    }
}

/// The font the game's movies draw their text with: a movie's first
/// `DefineFont2`/`DefineFont3`, read once. `box.swf`'s is 2.6 MB, 7,646
/// glyphs: reading the whole movie again for each new stage took about
/// 20 ms, reading the tag 30-40 ms (this machine), every create.
pub struct GameFont {
    /// The tag, its name left empty (the name is borrowed from the movie's
    /// bytes; each registration names its copy).
    font: swf::Font<'static>,
    /// The tag's own name.
    original: String,
}

impl GameFont {
    /// Takes the first `DefineFont2`/`DefineFont3` of `box.swf` (or any
    /// movie with one), scanning the top-level tags' headers only.
    ///
    /// # Errors
    /// Not a SWF, or no such tag (a movie without a font: no stage is
    /// built to find out), or a tag that does not read.
    pub fn from_swf(data: &[u8]) -> Result<Self> {
        let swf = swf::decompress_swf(data).map_err(|e| anyhow!("{e}"))?;
        let (font_version, tag) =
            find_font_tag(&swf.data).ok_or_else(|| anyhow!("no DefineFont2/3"))?;
        let f = swf::read::Reader::new(tag, swf.header.version())
            .read_define_font_2(font_version)
            .map_err(|e| anyhow!("{e}"))?;
        let original = f.name.to_str_lossy(swf::UTF_8).into_owned();
        let font = swf::Font {
            version: f.version,
            id: f.id,
            name: swf::SwfStr::from_utf8_str(""),
            language: f.language,
            layout: f.layout,
            glyphs: f.glyphs,
            flags: f.flags,
        };
        Ok(Self { font, original })
    }

    fn register(&self, player: &mut Player) {
        for alias in ["$NormalFont", "$TitleFont", self.original.as_str()] {
            let mut f = self.font.clone();
            f.name = swf::SwfStr::from_utf8_str(alias);
            player.register_device_font(FontDefinition::SwfTag(f, swf::UTF_8));
        }
    }
}

/// The first top-level `DefineFont2` (48) or `DefineFont3` (75) tag of a
/// decompressed tag stream: its version and body. A tag's header is a
/// little-endian u16, the code in its top 10 bits, the length in the low
/// 6 (63: a u32 length follows); `End` (0) ends the list.
fn find_font_tag(data: &[u8]) -> Option<(u8, &[u8])> {
    let mut at = 0usize;
    loop {
        let head = u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?);
        at += 2;
        let code = head >> 6;
        let mut len = usize::from(head & 0x3f);
        if len == 0x3f {
            len =
                usize::try_from(u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?)).ok()?;
            at += 4;
        }
        let body = data.get(at..at.checked_add(len)?)?;
        match code {
            0 => return None,
            48 => return Some((2, body)),
            75 => return Some((3, body)),
            _ => at += len,
        }
    }
}

/// How Ruffle draws (the pilot's round 2 measurements).
#[derive(Debug, Clone, Default)]
pub struct Render {
    /// A Ruffle stage quality (`low`, `medium`, `high`, `best`, `8x8`,
    /// `16x16`, ...); `None` leaves Ruffle's default (high: 4x MSAA).
    pub quality: Option<String>,
    /// Supersampling: Ruffle draws at `ss` times the display size and the
    /// image is box-filtered down (`compose::box_down`); 0 or 1 for none.
    pub ss: u32,
}

/// Draws every bitmap smoothed, as Iggy does (the Ruffle fork's
/// `FORCE_BITMAP_SMOOTHING`).
pub fn force_bitmap_smoothing(on: bool) {
    ruffle_render_wgpu::FORCE_BITMAP_SMOOTHING.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Gives every bitmap a full mip chain, sampled trilinear, as Iggy's `GDraw`
/// does (the Ruffle fork's `GDRAW_MIPMAPS`).
pub fn gdraw_mipmaps(on: bool) {
    ruffle_render_wgpu::GDRAW_MIPMAPS.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Makes `getTimer` read the player's own clock (the sum of the tick
/// times) instead of the wall clock (the Ruffle fork's
/// `DETERMINISTIC_GET_TIMER`): the replay no longer depends on how fast it
/// runs.
pub fn deterministic_get_timer(on: bool) {
    ruffle_core::DETERMINISTIC_GET_TIMER.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Reports `DisplayObject.width` / `height` in floating point, without
/// rounding to twips, as Iggy does (the fork's `IGGY_FLOAT_BOUNDS`): the
/// movies lay out bitmap glyphs with `x = int(x + glyph.width)`, and
/// twips-rounded widths moved text by a pixel here and there.
pub fn iggy_float_bounds(on: bool) {
    ruffle_core::IGGY_FLOAT_BOUNDS.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Keeps the sub-pixel position of objects drawn through the bitmap cache
/// (filters: the labels' glow), as `GDraw` draws them into screen-sized
/// targets (the fork's `IGGY_FILTER_PHASE`); stock Ruffle snaps them.
pub fn iggy_filter_phase(on: bool) {
    ruffle_core::IGGY_FILTER_PHASE.store(on, std::sync::atomic::Ordering::Relaxed);
}

/// Every `GDraw`-like switch on: mipmaps, forced smoothing, the
/// deterministic `getTimer`, float bounds and sub-pixel filter caches.
pub fn gdraw_like() {
    gdraw_mipmaps(true);
    force_bitmap_smoothing(true);
    deterministic_get_timer(true);
    iggy_float_bounds(true);
    iggy_filter_phase(true);
}

impl Render {
    /// How a movie of vector text without bitmaps draws ([`vector_text`]):
    /// 8 samples, close to `GDraw`'s one-pixel edge feathering.
    #[must_use]
    pub fn gdraw_vector_text() -> Self {
        Self {
            quality: Some("8x8".to_owned()),
            ss: 0,
        }
    }

    /// How `GDraw` draws (WP12 measurements, docs/formats/pc-ui.md
    /// "Ruffle"): one sample (stage quality `low`; `GDraw` has no MSAA).
    #[must_use]
    pub fn gdraw() -> Self {
        Self {
            quality: Some("low".to_owned()),
            ss: 0,
        }
    }

    /// [`Render::gdraw`] for a movie of vector shapes only (every top-level
    /// tag one of [`SHAPE_ONLY_TAGS`]: so no bitmap, text, font, video or
    /// binary data): drawn with 8 samples. `GDraw`
    /// has no MSAA, but it feathers every shape's edge over one pixel
    /// (docs/formats/pc-ui.md "How Iggy draws"), which is smooth where one
    /// sample is a staircase: the autosave chocobo (`chocobo.swf`, 11
    /// gradient-filled shapes) is 3.06 levels off the original per pixel
    /// with one sample and 1.99 with 8, the pixels off by more than 24
    /// levels 307 against 184 (docs/formats/pc-ui.md "Vector movies").
    /// Movies with bitmaps (the menus' glyphs) keep one sample: there it
    /// measured better than 4 (WP12); text is left as it was, not
    /// measured. `data` is the `.swf` as the game reads it; one that does
    /// not parse draws as [`Render::gdraw`].
    #[must_use]
    pub fn gdraw_for(data: &[u8]) -> Self {
        if swf::decompress_swf(data).is_ok_and(|s| shapes_only(&s.data)) {
            Self {
                quality: Some("8x8".to_owned()),
                ss: 0,
            }
        } else {
            Self::gdraw()
        }
    }
}

/// The tags a movie of shapes only may hold: the shape and morph shape
/// definitions (`DefineShape` 2, 22, 32, 83, `DefineMorphShape` 46, 84),
/// sprites (39) with their scaling grids (78), the control tags (`End` 0,
/// `ShowFrame` 1, `PlaceObject` 4, 26, 70, `RemoveObject` 5, 28,
/// `SetBackgroundColor` 9, `FrameLabel` 43, `Protect` 24, the scene and
/// frame labels 86) and the ones that draw nothing (`DoAction` 12,
/// `DoInitAction` 59, `DoABC` 82, `ExportAssets` 56, `SymbolClass` 76,
/// `FileAttributes` 69, `Metadata` 77). Any other tag, known or not, counts
/// as raster content (bitmaps 6, 20, 21, 35, 36, 90 and `JPEGTables` 8, text
/// 11, 33, 37, fonts 10, 48, 75, 91, video 60 and binary data 87 among
/// them), so a movie with one draws as [`Render::gdraw`].
const SHAPE_ONLY_TAGS: [u16; 26] = [
    0, 1, 2, 4, 5, 9, 12, 22, 24, 26, 28, 32, 39, 43, 46, 56, 59, 69, 70, 76, 77, 78, 82, 83, 84,
    86,
];

/// The codes of a decompressed tag stream's top-level tags up to the `End`
/// tag (not included), and whether it was read to the `End` tag (false: a
/// cut tag header or body, or no `End` tag). Sprites hold no definitions,
/// so their bodies are skipped.
fn top_level_tags(data: &[u8]) -> (Vec<u16>, bool) {
    let mut codes = Vec::new();
    let mut at = 0usize;
    while let Some(head) = data.get(at..at + 2) {
        let head = u16::from_le_bytes([head[0], head[1]]);
        at += 2;
        let code = head >> 6;
        let mut len = usize::from(head & 0x3f);
        if len == 0x3f {
            let Some(l) = data.get(at..at + 4) else {
                return (codes, false);
            };
            len = u32::from_le_bytes([l[0], l[1], l[2], l[3]]) as usize;
            at += 4;
        }
        if code == 0 {
            return (codes, true);
        }
        at = at.saturating_add(len);
        if at > data.len() {
            return (codes, false);
        }
        codes.push(code);
    }
    (codes, false)
}

/// Whether a decompressed tag stream is shapes only: read to its `End` tag
/// with every top-level tag in [`SHAPE_ONLY_TAGS`]. A tag stream that ends
/// early is not shapes only. Correctness for the game's own movies is
/// pinned by the test `of_the_games_movies_only_the_chocobo_is_shapes_only`
/// (the 19 movies of `FFX_Data.vbf`), not by the tag list alone.
fn shapes_only(data: &[u8]) -> bool {
    let (codes, whole) = top_level_tags(data);
    whole && codes.iter().all(|c| SHAPE_ONLY_TAGS.contains(c))
}

/// Whether a movie is vector text without bitmaps: read to its `End` tag,
/// at least one text tag (11, 33, 37) and no bitmap tag (6, 20, 21, 35, 36,
/// 90, `JPEGTables` 8). Of the game's 19 movies only the HUD tip's
/// `box.swf`, `box_ch.swf` and `box_kr.swf` are: an outlined font
/// (`DefineFont3`) drawn as shapes, and a frame of thin lines. `GDraw`
/// feathers those edges over a pixel; with one sample Ruffle drops the
/// tip's 1 px frame at the top and bottom and draws the glyphs hard
/// (iggy-hud shots), so these draw with 8 samples
/// ([`Render::gdraw_vector_text`]). `data` is the `.swf` as the game reads
/// it; one that does not parse is not vector text.
#[must_use]
pub fn vector_text(data: &[u8]) -> bool {
    let Ok(s) = swf::decompress_swf(data) else {
        return false;
    };
    let (codes, whole) = top_level_tags(&s.data);
    whole
        && codes.iter().any(|c| [11, 33, 37].contains(c))
        && !codes.iter().any(|c| [6, 8, 20, 21, 35, 36, 90].contains(c))
}

/// What a movie holds, for `swf-dump`: the counts of its top-level bitmap
/// (6, 20, 21, 35, 36, 90), text (11, 33, 37) and font (10, 48, 75, 91)
/// tags, and whether [`Render::gdraw_for`] draws it as shapes only. `None`
/// if `data` is no movie.
#[must_use]
pub fn movie_census(data: &[u8]) -> Option<(usize, usize, usize, bool)> {
    let s = swf::decompress_swf(data).ok()?;
    let (codes, _) = top_level_tags(&s.data);
    let n = |set: &[u16]| codes.iter().filter(|c| set.contains(c)).count();
    Some((
        n(&[6, 20, 21, 35, 36, 90]),
        n(&[11, 33, 37]),
        n(&[10, 48, 75, 91]),
        shapes_only(&s.data),
    ))
}

/// One movie in a Ruffle player.
pub struct Stage {
    player: Arc<Mutex<Player>>,
    pub answers: Rc<RefCell<Answers>>,
    frame: FloatDuration,
    pub ticks: u64,
    size: (u32, u32),
    ss: u32,
    /// The offered functions' argument counts (`crate::abc`).
    arities: BTreeMap<String, Arity>,
    /// Where the last mouse move put the pointer (stage pixels).
    mouse: (f64, f64),
}

impl Stage {
    /// Loads `data` (the `.swf` as the game reads it) at the display size.
    ///
    /// # Errors
    /// The SWF or the renderer.
    pub fn new(
        gpu: &Gpu,
        data: &[u8],
        url: &str,
        size: (u32, u32),
        font: Option<&GameFont>,
        render: &Render,
    ) -> Result<Self> {
        let ss = render.ss.max(1);
        // a movie whose AS3 the reader can't take is played unfitted
        let arities = crate::abc::Movie::from_swf(data)
            .map(|m| m.arities())
            .unwrap_or_default();
        let full = (size.0 * ss, size.1 * ss);
        let movie = SwfMovieData::from_data(data, url.to_owned(), None, None)
            .map_err(|e| anyhow!("{e}"))?;
        let fps = f64::from(movie.frame_rate().to_f32());
        let target =
            TextureTarget::new(&gpu.descriptors.device, full).map_err(|e| anyhow!("{e}"))?;
        let renderer =
            WgpuRenderBackend::new(gpu.descriptors.clone(), target).map_err(|e| anyhow!("{e}"))?;
        let answers = Rc::new(RefCell::new(Answers::default()));
        let player = PlayerBuilder::new()
            .with_renderer(renderer)
            .with_movie(movie)
            .with_viewport_dimensions(full.0, full.1, f64::from(ss))
            .with_external_interface(Box::new(Provider(answers.clone())))
            .with_autoplay(true)
            .build();
        {
            let mut p = player.lock().map_err(|_| anyhow!("poisoned"))?;
            if let Some(font) = font {
                font.register(&mut p);
            }
            p.set_window_mode("transparent");
            if let Some(q) = &render.quality {
                let q = q.parse().map_err(|_| anyhow!("unknown quality {q}"))?;
                p.set_quality(q);
            }
            p.set_is_playing(true);
        }
        Ok(Self {
            player,
            answers,
            frame: FloatDuration::from_millis(1000.0 / fps),
            ticks: 0,
            size,
            ss,
            arities,
            mouse: (0.0, 0.0),
        })
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Player> {
        match self.player.lock() {
            Ok(p) => p,
            Err(e) => e.into_inner(),
        }
    }

    /// The display size now.
    #[must_use]
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// `IggyPlayerSetDisplaySize`.
    pub fn set_size(&mut self, w: u32, h: u32) {
        if (w, h) != self.size && w > 0 && h > 0 {
            self.size = (w, h);
            let ss = self.ss;
            self.lock().set_viewport_dimensions(ViewportDimensions {
                width: w * ss,
                height: h * ss,
                scale_factor: f64::from(ss),
            });
        }
    }

    /// A mouse move (`IggyPlayerDispatchEventRS`), in display pixels.
    pub fn mouse_move(&mut self, x: i32, y: i32) {
        self.mouse = (
            f64::from(x) * f64::from(self.ss),
            f64::from(y) * f64::from(self.ss),
        );
        let (x, y) = self.mouse;
        self.lock()
            .handle_event(ruffle_core::PlayerEvent::MouseMove { x, y });
    }

    /// A mouse button pressed or let go (`IggyPlayerDispatchEventRS` of an
    /// `IggyMakeEventMouseButton` event) where the last move left the
    /// pointer, as Iggy places a button event (`iggy_w32.dll`
    /// `0x10012b38`: the player's last move position, `+0x22b8`/`+0x22bc`).
    pub fn mouse_button(&mut self, button: MouseButton, down: bool) {
        let (x, y) = self.mouse;
        let event = if down {
            ruffle_core::PlayerEvent::MouseDown {
                x,
                y,
                button,
                index: None,
            }
        } else {
            ruffle_core::PlayerEvent::MouseUp { x, y, button }
        };
        self.lock().handle_event(event);
    }

    /// A key pressed or let go, by name (`up`, `down`, `left`, `right`,
    /// `enter`, `escape`, `space`, or one letter), delivered to the stage
    /// (no focus): Ruffle's `KeyboardEvent`. Returns false for an unknown name.
    pub fn key(&mut self, name: &str, down: bool) -> bool {
        use ruffle_core::events::{KeyDescriptor, KeyLocation, LogicalKey, NamedKey, PhysicalKey};
        let (physical, logical) = match name {
            "up" => (PhysicalKey::ArrowUp, LogicalKey::Named(NamedKey::ArrowUp)),
            "down" => (PhysicalKey::ArrowDown, LogicalKey::Named(NamedKey::ArrowDown)),
            "left" => (PhysicalKey::ArrowLeft, LogicalKey::Named(NamedKey::ArrowLeft)),
            "right" => (PhysicalKey::ArrowRight, LogicalKey::Named(NamedKey::ArrowRight)),
            "enter" => (PhysicalKey::Enter, LogicalKey::Named(NamedKey::Enter)),
            "escape" => (PhysicalKey::Escape, LogicalKey::Named(NamedKey::Escape)),
            "space" => (PhysicalKey::Space, LogicalKey::Character(' ')),
            "x" => (PhysicalKey::KeyX, LogicalKey::Character('x')),
            _ => return false,
        };
        let key = KeyDescriptor {
            physical_key: physical,
            logical_key: logical,
            key_location: KeyLocation::Standard,
        };
        self.lock().handle_event(if down {
            ruffle_core::PlayerEvent::KeyDown { key }
        } else {
            ruffle_core::PlayerEvent::KeyUp { key }
        });
        true
    }

    /// The mouse wheel (`IggyMakeEventMouseWheel`): Iggy hands the game's
    /// value to AS3 as `MouseEvent.delta` unchanged (`0x10011eb0`; the
    /// game passes 120 a notch), which Ruffle's delta in lines is.
    pub fn mouse_wheel(&mut self, delta: i32) {
        self.lock()
            .handle_event(ruffle_core::PlayerEvent::MouseWheel {
                delta: ruffle_core::events::MouseWheelDelta::Lines(f64::from(delta)),
            });
    }

    /// One Flash frame (`IggyPlayerTickRS`). The first is
    /// `IggyPlayerInitializeAndTickRS`: Iggy leaves the root on its first
    /// frame with that frame's scripts run, so the AS3 callbacks they
    /// register (`box.swf`'s `OnPlay`) are callable at once; Ruffle's first
    /// frame leaves the root before its frame 1, so its next frame is run
    /// too.
    pub fn tick(&mut self) {
        let dt = self.frame;
        let mut p = self.lock();
        p.tick(dt);
        if self.ticks == 0 && root_frame(&mut p) == Some(0) {
            p.run_frame();
        }
        drop(p);
        self.ticks += 1;
    }

    /// `IggyPlayerGotoFrameRS(frame, stop)`: the root timeline to `frame` (0-based),
    /// stopped there when `stop`, else playing.
    pub fn goto_frame(&mut self, frame: u32, stop: bool) {
        self.lock().mutate_with_update_context(|ctx| {
            let Some(clip) = ctx.stage.root_clip().and_then(|r| r.as_movie_clip()) else {
                return;
            };
            let want = u16::try_from(frame.saturating_add(1)).unwrap_or(u16::MAX);
            while clip.current_frame() > want {
                let before = clip.current_frame();
                clip.prev_frame(ctx);
                if clip.current_frame() >= before {
                    break;
                }
            }
            while clip.current_frame() < want {
                let before = clip.current_frame();
                clip.next_frame(ctx);
                if clip.current_frame() <= before {
                    break;
                }
            }
            if !stop {
                clip.play();
            }
        });
    }

    /// `IggyPlayerCallFunctionRS`.
    pub fn call(&mut self, name: &str, args: &[Arg]) -> Value {
        let values: Vec<Value> = args.iter().map(to_value).collect();
        self.call_values(name, values)
    }

    /// `IggyPlayerCallFunctionRS` with Ruffle's values (string arrays as
    /// `Value::List`), fitted to the function's argument count.
    pub fn call_values(&mut self, name: &str, mut args: Vec<Value>) -> Value {
        if let Some(a) = self.arities.get(name) {
            a.fit(&mut args, &Value::Undefined);
        }
        self.lock().call_internal_interface(name, args)
    }

    /// The movie's image now, premultiplied RGBA rows (`width * 4` bytes
    /// each) as the renderer leaves them: what Iggy's `GDraw` blends over
    /// the scene (`ONE`, `INV_SRC_ALPHA`). Display size only (no
    /// supersampling).
    ///
    /// # Errors
    /// The renderer gave no image, or the stage is supersampled.
    pub fn capture_premultiplied(&mut self) -> Result<(u32, u32, Vec<u8>)> {
        self.capture_premultiplied_into(Vec::new())
    }

    /// [`Stage::capture_premultiplied`] into `spare`'s allocation (emptied
    /// first): a 4K image is 33 MB, and a new vector of that size is 8,000
    /// fresh pages the OS zeroes on first touch, 3 ms of the 4 a frame's
    /// copy took (`examples/stage-bench.rs`); the caller passes the
    /// previous image's bytes back.
    ///
    /// # Errors
    /// The renderer gave no image, or the stage is supersampled.
    pub fn capture_premultiplied_into(
        &mut self,
        mut spare: Vec<u8>,
    ) -> Result<(u32, u32, Vec<u8>)> {
        if self.ss > 1 {
            return Err(anyhow!("a supersampled stage has no premultiplied image"));
        }
        let mut p = self.lock();
        let t = std::time::Instant::now();
        p.render();
        RENDER_US.fetch_add(
            u64::try_from(t.elapsed().as_micros()).unwrap_or(u64::MAX),
            std::sync::atomic::Ordering::Relaxed,
        );
        let renderer =
            <dyn std::any::Any>::downcast_mut::<WgpuRenderBackend<TextureTarget>>(p.renderer_mut())
                .ok_or_else(|| anyhow!("not the wgpu texture renderer"))?;
        let device = renderer.descriptors().device.clone();
        let target = renderer.target();
        let (w, h) = (target.size.width, target.size.height);
        let info = target.buffer.as_ref().ok_or_else(|| anyhow!("no frame"))?;
        let (buffer, dims) = info.buffer.inner();
        let t = std::time::Instant::now();
        let rows =
            ruffle_render_wgpu::utils::capture_image(&device, buffer, dims, None, |rgba, _| {
                let t = std::time::Instant::now();
                spare.clear();
                let mut out = spare;
                out.reserve(dims.height * dims.unpadded_bytes_per_row);
                if dims.padded_bytes_per_row as usize == dims.unpadded_bytes_per_row {
                    // no row padding (a width of a multiple of 64): one copy
                    out.extend_from_slice(rgba);
                } else {
                    for row in rgba.chunks(dims.padded_bytes_per_row as usize) {
                        out.extend_from_slice(&row[..dims.unpadded_bytes_per_row.min(row.len())]);
                    }
                }
                COPY_US.fetch_add(
                    u64::try_from(t.elapsed().as_micros()).unwrap_or(u64::MAX),
                    std::sync::atomic::Ordering::Relaxed,
                );
                out
            });
        CAPTURE_US.fetch_add(
            u64::try_from(t.elapsed().as_micros()).unwrap_or(u64::MAX),
            std::sync::atomic::Ordering::Relaxed,
        );
        Ok((w, h, rows))
    }

    /// The movie's image now (straight alpha), as Iggy's draw would show it.
    ///
    /// # Errors
    /// The renderer gave no image.
    pub fn capture(&mut self) -> Result<image::RgbaImage> {
        let mut p = self.lock();
        p.render();
        let renderer =
            <dyn std::any::Any>::downcast_mut::<WgpuRenderBackend<TextureTarget>>(p.renderer_mut())
                .ok_or_else(|| anyhow!("not the wgpu texture renderer"))?;
        let img = renderer
            .capture_frame()
            .ok_or_else(|| anyhow!("no frame"))?;
        Ok(if self.ss > 1 {
            crate::compose::box_down(&img, self.ss)
        } else {
            img
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{find_font_tag, shapes_only};

    /// A tag header: short form below 63 bytes, else the long form.
    fn tag(code: u16, body: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        if body.len() < 0x3f {
            out.extend_from_slice(
                &((code << 6) | u16::try_from(body.len()).unwrap()).to_le_bytes(),
            );
        } else {
            out.extend_from_slice(&((code << 6) | 0x3f).to_le_bytes());
            out.extend_from_slice(&u32::try_from(body.len()).unwrap().to_le_bytes());
        }
        out.extend_from_slice(body);
        out
    }

    #[test]
    fn the_first_font_tag_is_found_past_long_and_short_tags() {
        let big = vec![7u8; 300];
        let data = [
            tag(69, &[1, 0, 0, 0]),
            tag(36, &big),
            tag(75, b"font3"),
            tag(48, b"font2"),
            tag(0, &[]),
        ]
        .concat();
        assert_eq!(find_font_tag(&data), Some((3, &b"font3"[..])));
        let data = [tag(48, &big), tag(0, &[])].concat();
        assert_eq!(find_font_tag(&data), Some((2, &big[..])));
    }

    #[test]
    fn a_movie_without_a_font_or_cut_short_has_none() {
        let data = [tag(1, &[]), tag(0, &[])].concat();
        assert_eq!(find_font_tag(&data), None);
        // a length past the end, or no End at all
        let mut cut = tag(75, b"font3");
        cut.truncate(4);
        assert_eq!(find_font_tag(&cut), None);
        assert_eq!(find_font_tag(&tag(1, &[])), None);
    }

    #[test]
    fn a_movie_of_shapes_is_told_from_one_with_bitmaps_text_or_fonts() {
        let shapes = [tag(69, &[1, 0, 0, 0]), tag(2, &[0; 40]), tag(39, &[0; 70])].concat();
        let end = tag(0, &[]);
        assert!(shapes_only(&[shapes.clone(), end.clone()].concat()));
        // cut short (no End tag, a cut body or header): not told to be shapes
        assert!(!shapes_only(&shapes));
        let cut = [shapes.clone(), tag(2, &[0; 40])].concat();
        assert!(!shapes_only(&cut[..cut.len() - 5]));
        assert!(!shapes_only(&[shapes.clone(), vec![0x3f, 0x00]].concat()));
        // bitmaps, JPEG tables, text, fonts, video, binary data and a tag
        // nobody listed are raster content
        for code in [
            6, 8, 10, 11, 20, 21, 33, 35, 36, 37, 48, 60, 75, 87, 90, 91, 200,
        ] {
            let big = vec![1u8; 300];
            let data = [shapes.clone(), tag(code, &big), end.clone()].concat();
            assert!(!shapes_only(&data), "tag {code}");
        }
        // a definition after the End tag is not read
        assert!(shapes_only(&[end, tag(20, &[0; 8])].concat()));
    }

    /// An uncompressed movie (`FWS`, version 9) around `tags`.
    fn movie(tags: &[u8]) -> Vec<u8> {
        let mut body = vec![0u8, 0, 0, 1, 0]; // empty RECT, 0 fps, 1 frame
        body.extend_from_slice(tags);
        let mut m = b"FWS	".to_vec();
        m.extend_from_slice(&u32::try_from(body.len() + 8).unwrap().to_le_bytes());
        m.extend_from_slice(&body);
        m
    }

    #[test]
    fn gdraw_for_picks_8_samples_for_shapes_and_one_for_the_rest() {
        let end = tag(0, &[]);
        let shapes = movie(&[tag(2, &[0; 20]), tag(1, &[]), end.clone()].concat());
        let bitmap = movie(&[tag(2, &[0; 20]), tag(20, &[0; 20]), tag(1, &[]), end].concat());
        assert_eq!(
            super::Render::gdraw_for(&shapes).quality.as_deref(),
            Some("8x8")
        );
        assert_eq!(
            super::Render::gdraw_for(&bitmap).quality.as_deref(),
            Some("low")
        );
        // not a movie at all: as before
        assert_eq!(
            super::Render::gdraw_for(b"junk").quality.as_deref(),
            Some("low")
        );
        assert_eq!(
            super::Render::gdraw_for(&[]).quality.as_deref(),
            Some("low")
        );
    }

    #[test]
    fn vector_text_is_text_without_bitmaps() {
        let end = tag(0, &[]);
        let text = movie(
            &[
                tag(75, &[0; 20]),
                tag(37, &[0; 20]),
                tag(1, &[]),
                end.clone(),
            ]
            .concat(),
        );
        let text_bitmap = movie(
            &[
                tag(37, &[0; 20]),
                tag(20, &[0; 20]),
                tag(1, &[]),
                end.clone(),
            ]
            .concat(),
        );
        let shapes = movie(&[tag(2, &[0; 20]), tag(1, &[]), end].concat());
        assert!(super::vector_text(&text));
        assert!(!super::vector_text(&text_bitmap));
        assert!(!super::vector_text(&shapes));
        assert!(!super::vector_text(b"junk"));
        assert_eq!(
            super::Render::gdraw_vector_text().quality.as_deref(),
            Some("8x8")
        );
    }

    /// The game's 19 movies: only the HUD tip's `box*.swf` are vector text
    /// (`FFX_GAME_DIR`; skipped without it).
    #[test]
    fn of_the_games_movies_only_the_tip_boxes_are_vector_text() {
        let Some(dir) = std::env::var_os("FFX_GAME_DIR") else {
            eprintln!("skipped: FFX_GAME_DIR is not set");
            return;
        };
        let vbf = std::path::Path::new(&dir).join("data/FFX_Data.vbf");
        let Ok(movies) = crate::flash_movies(&vbf) else {
            eprintln!("skipped: {}", vbf.display());
            return;
        };
        for (name, data) in &movies {
            let boxes = ["box.swf", "box_ch.swf", "box_kr.swf"].contains(&name.as_str());
            assert_eq!(super::vector_text(data), boxes, "{name}");
        }
    }

    /// The game's 19 movies: only the autosave chocobo is shapes only
    /// (`FFX_GAME_DIR`; skipped without it).
    #[test]
    fn of_the_games_movies_only_the_chocobo_is_shapes_only() {
        let Some(dir) = std::env::var_os("FFX_GAME_DIR") else {
            eprintln!("skipped: FFX_GAME_DIR is not set");
            return;
        };
        let vbf = std::path::Path::new(&dir).join("data/FFX_Data.vbf");
        let movies = match crate::flash_movies(&vbf) {
            Ok(m) => m,
            Err(e) => {
                eprintln!("skipped: {}: {e:#}", vbf.display());
                return;
            }
        };
        assert_eq!(movies.len(), 19);
        for (name, data) in &movies {
            let eight = super::Render::gdraw_for(data).quality.as_deref() == Some("8x8");
            assert_eq!(eight, name == "chocobo.swf", "{name}");
        }
    }
}

/// One display object of a stage's tree (the comparison with the native
/// player, `ffx-ui-rt`'s `Node`).
#[derive(Debug, Clone, PartialEq)]
pub struct Probe {
    /// Names from the root, `/`-joined (`@<depth>` for unnamed ones).
    pub path: String,
    pub id: u16,
    pub depth: i32,
    pub name: String,
    /// a, b, c, d.
    pub abcd: [f32; 4],
    /// tx, ty in twips.
    pub t: [i32; 2],
    pub text: Option<String>,
    pub text_width: Option<f64>,
    pub width: f64,
    /// A clip's current frame (1-based).
    pub frame: Option<u16>,
    /// Colour transform: `Fixed8` multipliers (raw), then additive terms;
    /// r, g, b, a.
    pub color: ([i16; 4], [i16; 4]),
    pub clip_depth: i32,
    pub visible: bool,
    /// Ruffle's blend mode name (`Normal`, `Layer` ..).
    pub blend: String,
    pub ratio: u16,
    /// Each filter's `Debug` (the `swf` crate's filter types).
    pub filters: Vec<String>,
}

impl Stage {
    /// The display tree now, depth first, children in render (depth) order.
    pub fn display_list(&mut self) -> Vec<Probe> {
        use ruffle_core::focus_tracker::{DisplayObject, TDisplayObject, TDisplayObjectContainer};
        // the clip type lives in a private Ruffle module: no method path
        #[allow(clippy::redundant_closure_for_method_calls)]
        fn walk<'gc>(
            ctx: &mut UpdateContext<'gc>,
            o: DisplayObject<'gc>,
            path: &str,
            out: &mut Vec<Probe>,
        ) {
            let m = o.base().matrix();
            let (text, text_width) = match o.as_edit_text() {
                Some(e) => (
                    Some(e.text().to_string()),
                    Some(e.measure_text(ctx).0.to_pixels()),
                ),
                None => (None, None),
            };
            out.push(Probe {
                path: path.to_owned(),
                id: o.id(),
                depth: o.depth(),
                name: o.name().map(|n| n.to_string()).unwrap_or_default(),
                abcd: [m.a, m.b, m.c, m.d],
                t: [m.tx.get(), m.ty.get()],
                text,
                text_width,
                width: o.width(),
                frame: o.as_movie_clip().map(|c| c.current_frame()),
                color: {
                    let c = o.base().color_transform();
                    (
                        [
                            c.r_multiply.get(),
                            c.g_multiply.get(),
                            c.b_multiply.get(),
                            c.a_multiply.get(),
                        ],
                        [c.r_add, c.g_add, c.b_add, c.a_add],
                    )
                },
                clip_depth: o.clip_depth(),
                visible: o.visible(),
                blend: format!("{:?}", o.blend_mode()),
                ratio: o.ratio(),
                filters: o.filters().iter().map(|f| format!("{f:?}")).collect(),
            });
            if let Some(c) = o.as_container() {
                let kids: Vec<DisplayObject<'gc>> = c.iter_render_list().collect();
                for k in kids {
                    let n = k.name().map(|n| n.to_string()).unwrap_or_default();
                    let seg = if n.is_empty() || n.starts_with("instance") {
                        format!("@{}", k.depth())
                    } else {
                        n
                    };
                    walk(ctx, k, &format!("{path}/{seg}"), out);
                }
            }
        }
        self.lock().mutate_with_update_context(|ctx| {
            let mut out = Vec::new();
            if let Some(r) = ctx.stage.root_clip() {
                walk(ctx, r, "root", &mut out);
            }
            out
        })
    }
}
