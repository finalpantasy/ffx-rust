//! `UiPlayer`: what a movie's player does for the `IggyPlayer*` imports, with
//! two impls (docs/formats/pc-ui-abc.md, "Milestone 1b"): [`Ruffle`] (the
//! default: Ruffle's image blended by `Gfx::composite`) and the native one
//! (`ffx-ui-rt` runs the movie, `ffx-ui-draw` draws it through [`GuestSink`]
//! into the game's own GDraw). `FFX_UI_NATIVE=box,chocobo|all|none` (default
//! none) picks per movie when the player is created; a movie that is not
//! translated, or whose bytes the archive does not hold, stays on Ruffle.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ffx_bridge::Mem as _;

use super::Value;
use crate::exec::Exec;

/// One movie's player, behind the `IggyPlayer*` imports.
pub trait UiPlayer: Send {
    /// `IggyPlayerCallFunctionRS`.
    fn call(&mut self, e: &mut Exec, p: u32, name: &str, args: Vec<Value>);
    /// One frame (`IggyPlayerTickRS`, `InitializeAndTickRS`).
    fn tick(&mut self, e: &mut Exec, p: u32);
    /// `IggyPlayerGotoFrameRS`.
    fn goto_frame(&mut self, e: &mut Exec, p: u32, frame: u32, stop: bool);
    /// `IggyPlayerSetDisplaySize`.
    fn set_display_size(&mut self, e: &mut Exec, p: u32, size: (u32, u32));
    /// `IggyPlayerDraw`, on the render thread: composites an image or makes
    /// the GDraw calls.
    fn draw(&mut self, e: &mut Exec, p: u32);
}

/// Ruffle's players (`iggy/swf.rs`); stateless, the stage lives there.
pub struct Ruffle;

impl UiPlayer for Ruffle {
    fn call(&mut self, e: &mut Exec, p: u32, name: &str, args: Vec<Value>) {
        #[cfg(feature = "swf")]
        super::swf::call(e, p, name, args);
        #[cfg(not(feature = "swf"))]
        let _ = (e, p, name, args);
    }
    fn tick(&mut self, e: &mut Exec, p: u32) {
        #[cfg(feature = "swf")]
        super::swf::tick(e, p);
        #[cfg(not(feature = "swf"))]
        let _ = (e, p);
    }
    fn goto_frame(&mut self, e: &mut Exec, p: u32, frame: u32, stop: bool) {
        #[cfg(feature = "swf")]
        super::swf::goto_frame(e, p, frame, stop);
        #[cfg(not(feature = "swf"))]
        let _ = (e, p, frame, stop);
    }
    fn set_display_size(&mut self, e: &mut Exec, p: u32, size: (u32, u32)) {
        #[cfg(feature = "swf")]
        super::swf::set_size(e, p, size);
        #[cfg(not(feature = "swf"))]
        let _ = (e, p, size);
    }
    fn draw(&mut self, e: &mut Exec, p: u32) {
        #[cfg(feature = "swf")]
        {
            let image = super::swf::draw(e, p);
            super::composite(e, image.as_ref());
        }
        #[cfg(not(feature = "swf"))]
        let _ = (e, p);
    }
}

type Slot = Arc<Mutex<Box<dyn UiPlayer>>>;

/// The players that are not Ruffle's, by player handle.
#[derive(Default)]
pub struct Registry(Mutex<HashMap<u32, Slot>>);

impl std::fmt::Debug for Registry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Registry({} native)", self.0.lock().map_or(0, |m| m.len()))
    }
}

impl Registry {
    fn get(&self, p: u32) -> Option<Slot> {
        self.0.lock().ok()?.get(&p).cloned()
    }
    /// A player is gone.
    pub fn remove(&self, p: u32) {
        if let Ok(mut m) = self.0.lock() {
            m.remove(&p);
        }
    }
}

/// Runs `f` on player `p`'s [`UiPlayer`]: the native one when it has one, else Ruffle.
pub fn with(e: &mut Exec, p: u32, f: impl FnOnce(&mut dyn UiPlayer, &mut Exec)) {
    match e.shared().iggy.ui.get(p) {
        Some(slot) => {
            if let Ok(mut g) = slot.lock() {
                f(&mut **g, e);
            }
        }
        None => f(&mut Ruffle, e),
    }
}

/// `FFX_UI_NATIVE`: movie names (`box`, `speed_2`), `all`, or none.
fn wanted() -> &'static (bool, Vec<String>) {
    static W: std::sync::OnceLock<(bool, Vec<String>)> = std::sync::OnceLock::new();
    W.get_or_init(|| {
        let v = std::env::var("FFX_UI_NATIVE").unwrap_or_default();
        let names: Vec<String> = v
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty() && s != "none")
            .collect();
        (names.iter().any(|s| s == "all"), names)
    })
}

/// At `IggyPlayerCreateFromMemory`: starts a native player for `swf` when
/// `FFX_UI_NATIVE` names its movie.
pub fn maybe_native(e: &mut Exec, p: u32, swf: &[u8], display: (u32, u32)) {
    let (all, names) = wanted();
    if !*all && names.is_empty() {
        return;
    }
    #[cfg(feature = "ui-native")]
    {
        let candidates: Vec<String> = if *all {
            ffx_ui_native::MOVIES.iter().map(|(n, _)| (*n).to_owned()).collect()
        } else {
            names.iter().map(|n| format!("{}.swf", n.trim_end_matches(".swf"))).collect()
        };
        for name in candidates {
            if ffx_ui_native::movie(&name).is_none() {
                continue;
            }
            // the movie is the archive's (the game hands over its bytes, no name)
            match ffx_ui_draw::movie_bytes(&name) {
                Ok(b) if b == swf => {}
                _ => continue,
            }
            match native::NativeUi::new(&name, swf, display) {
                Ok(n) => {
                    crate::log::note(&format!("ui: {p:#x} {name} plays natively (FFX_UI_NATIVE)"));
                    let boxed: Box<dyn UiPlayer> = Box::new(n);
                    if let Ok(mut m) = e.shared().iggy.ui.0.lock() {
                        m.insert(p, Arc::new(Mutex::new(boxed)));
                    }
                    return;
                }
                Err(err) => crate::log::note(&format!("ui: {name} stays on Ruffle: {err:#}")),
            }
        }
    }
    #[cfg(not(feature = "ui-native"))]
    let _ = (e, p, swf, display);
}

#[cfg(feature = "ui-native")]
mod native {
    use super::{UiPlayer, Value};
    use crate::exec::Exec;
    use ffx_ui_draw::Native;
    use ffx_ui_draw::sink::{Draw, GdrawSink};

    /// A movie played by `ffx-ui-rt` and drawn into the game's GDraw.
    pub struct NativeUi {
        native: Native,
        name: String,
        aa_sent: bool,
        draws: u64,
        failed: bool,
    }

    // SAFETY: `Rt` holds `Rc`s that never leave it; the registry reaches a
    // `NativeUi` only through its `Mutex`, so one thread at a time.
    unsafe impl Send for NativeUi {}

    impl NativeUi {
        pub fn new(name: &str, swf: &[u8], display: (u32, u32)) -> Result<Self, String> {
            let native = Native::with_bytes(name, swf, display, &mut Discard).map_err(|e| format!("{e:#}"))?;
            Ok(Self { native, name: name.to_owned(), aa_sent: false, draws: 0, failed: false })
        }
    }

    impl UiPlayer for NativeUi {
        fn call(&mut self, _: &mut Exec, p: u32, name: &str, args: Vec<Value>) {
            let args: Vec<ffx_ui_rt::Value> = args
                .iter()
                .map(|v| match v {
                    Value::Bool(b) => ffx_ui_rt::Value::Bool(*b),
                    Value::Number(n) => ffx_ui_rt::Value::Number(*n),
                    Value::String(s) => ffx_ui_rt::Value::str(s),
                    _ => ffx_ui_rt::Value::Undefined,
                })
                .collect();
            if self.native.rt.call(name, &args).is_none() {
                crate::log::note(&format!("ui: {p:#x} {}: no function {name}", self.name));
            }
        }
        fn tick(&mut self, _: &mut Exec, _: u32) {
            self.native.rt.tick();
            // calls out to the game (ExternalInterface) are not routed yet
            drop(self.native.rt.take_calls());
        }
        fn goto_frame(&mut self, _: &mut Exec, _: u32, frame: u32, stop: bool) {
            self.native.rt.goto_frame(frame, stop);
        }
        fn set_display_size(&mut self, _: &mut Exec, _: u32, size: (u32, u32)) {
            self.native.set_display(size);
        }
        fn draw(&mut self, e: &mut Exec, p: u32) {
            let mut sink = super::GuestSink::new(e);
            if !self.aa_sent {
                sink.set_antialias_texture(&[0, 0xffff_ffff]);
                self.aa_sent = true;
            }
            let r = self.native.draw(&mut sink);
            sink.finish();
            self.draws += 1;
            if let Err(err) = r
                && !self.failed
            {
                self.failed = true;
                crate::log::note(&format!("ui: {p:#x} {}: native draw failed: {err:#}", self.name));
            } else if self.draws.is_power_of_two() {
                crate::log::note(&format!("ui: {p:#x} {} native draw {}", self.name, self.draws));
            }
        }
    }

    /// Takes the calls `Native::new` makes (the player's own, not the game's).
    struct Discard;
    impl GdrawSink for Discard {
        fn set_antialias_texture(&mut self, _: &[u32]) {}
        fn get_info(&mut self) {}
        fn set_view_size_and_world_scale(&mut self, _: u32, _: u32, _: f32, _: f32) {}
        fn rendering_begin(&mut self) {}
        fn rendering_end(&mut self) {}
        fn render_tile_begin(&mut self, _: [i32; 4], _: i32) {}
        fn render_tile_end(&mut self) {}
        fn make_vertex_buffer(&mut self, _: u32, _: &[u8], _: &[u8]) -> u32 {
            0
        }
        fn make_texture(&mut self, _: u32, _: u32, _: u32, _: u32) -> u32 {
            0
        }
        fn draw_indexed_triangles(&mut self, _: &Draw) {}
    }
}

/// The game's GDraw function table (`gdraw_createContext_00a35780` fills it).
const GDRAW_TABLE: u32 = 0x01a8_5828;

/// A [`GdrawSink`](ffx_ui_draw::sink::GdrawSink) that calls the game's GDraw
/// through its function table (`Exec::call_stdcall`), on the thread of the
/// `Exec` it holds: the render thread, inside `IggyPlayerDraw`. Arguments
/// live in guest heap blocks freed by [`GuestSink::finish`].
pub struct GuestSink<'a> {
    e: &'a mut Exec,
    stats: u32,
    owned: Vec<u32>,
}

impl<'a> GuestSink<'a> {
    pub fn new(e: &'a mut Exec) -> Self {
        let mut s = Self { e, stats: 0, owned: Vec::new() };
        // the `GDrawStats` every slot takes last
        s.stats = s.block(&[0u8; 0x40]);
        s
    }

    /// Frees the argument blocks.
    pub fn finish(self) {
        for p in self.owned {
            self.e.release(p);
        }
    }

    fn block(&mut self, bytes: &[u8]) -> u32 {
        let p = self.e.alloc(u32::try_from(bytes.len()).unwrap_or(0).max(8));
        let mut mem = self.e.mem();
        mem.write_bytes(p, bytes);
        drop(mem);
        self.owned.push(p);
        p
    }

    fn call(&mut self, slot: u32, words: &[u32]) -> u32 {
        let f: u32 = self.e.mem().read(GDRAW_TABLE + 4 * slot);
        if f == 0 {
            return 0;
        }
        self.e.call_stdcall(f, words).unwrap_or(0)
    }
}

#[cfg(feature = "ui-native")]
impl ffx_ui_draw::sink::GdrawSink for GuestSink<'_> {
    fn set_antialias_texture(&mut self, texels: &[u32]) {
        let bytes: Vec<u8> = texels.iter().flat_map(|t| t.to_le_bytes()).collect();
        let p = self.block(&bytes);
        self.call(4, &[u32::try_from(texels.len()).unwrap_or(0), p]);
    }
    fn get_info(&mut self) {
        let info = self.block(&[0u8; 0x20]);
        self.call(0, &[info]);
    }
    fn set_view_size_and_world_scale(&mut self, w: u32, h: u32, sx: f32, sy: f32) {
        self.call(1, &[w, h, sx.to_bits(), sy.to_bits()]);
    }
    fn rendering_begin(&mut self) {
        self.call(30, &[]);
    }
    fn rendering_end(&mut self) {
        self.call(31, &[]);
    }
    fn render_tile_begin(&mut self, r: [i32; 4], pad: i32) {
        let s = self.stats;
        self.call(2, &[r[0].cast_unsigned(), r[1].cast_unsigned(), r[2].cast_unsigned(), r[3].cast_unsigned(), pad.cast_unsigned(), s]);
    }
    fn render_tile_end(&mut self) {
        let s = self.stats;
        self.call(3, &[s]);
    }
    fn make_vertex_buffer(&mut self, fmt: u32, v: &[u8], i: &[u8]) -> u32 {
        let info = self.block(&[0u8; 0x20]);
        let s = self.stats;
        let (vs, is) = (u32::try_from(v.len()).unwrap_or(0), u32::try_from(i.len()).unwrap_or(0));
        if self.call(12, &[0, fmt, vs, is, info, s]) == 0 {
            return 0;
        }
        let (vp, ip): (u32, u32) = {
            let m = self.e.mem();
            (m.read(info), m.read(info + 4))
        };
        let mut m = self.e.mem();
        m.write_bytes(vp, v);
        m.write_bytes(ip, i);
        drop(m);
        self.call(14, &[info, s])
    }
    fn make_texture(&mut self, w: u32, h: u32, fmt: u32, flags: u32) -> u32 {
        let px = vec![0u8; (w * h * 4) as usize];
        self.make_texture_data(w, h, fmt, flags, &px)
    }
    fn make_texture_data(&mut self, w: u32, h: u32, fmt: u32, flags: u32, texels: &[u8]) -> u32 {
        let info = self.block(&[0u8; 0x20]);
        let s = self.stats;
        if self.call(9, &[0, w, h, fmt, flags, info, s]) == 0 {
            return 0;
        }
        let (base, pitch): (u32, u32) = {
            let m = self.e.mem();
            (m.read(info), m.read(info + 8))
        };
        let row = (w * 4) as usize;
        let mut m = self.e.mem();
        for (y, line) in texels.chunks(row.max(1)).take(h as usize).enumerate() {
            m.write_bytes(base + y as u32 * pitch, line);
        }
        drop(m);
        self.call(11, &[info, s])
    }
    fn draw_indexed_triangles(&mut self, d: &ffx_ui_draw::sink::Draw) {
        let st = &d.state;
        let mut w = st.words();
        w[7] = st.tex;
        if let Some(a) = st.cx_add {
            let b: Vec<u8> = a.iter().flat_map(|v| v.to_le_bytes()).collect();
            w[6] = self.block(&b);
        }
        let f = |v: &[f32]| v.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<u8>>();
        w[10] = self.block(&f(&st.c28));
        w[11] = self.block(&f(&st.matrix));
        let rs: Vec<u8> = w.iter().flat_map(|x| x.to_le_bytes()).collect();
        let rs = self.block(&rs);
        let prim: Vec<u8> = [0, 0, d.nv, d.ni, d.fmt, 0, 0, 0].iter().flat_map(|x: &u32| x.to_le_bytes()).collect();
        let prim = self.block(&prim);
        let s = self.stats;
        self.call(8, &[rs, prim, d.vb, s]);
    }
}

/// Whether player `p` is a native one.
pub fn is_native(e: &Exec, p: u32) -> bool {
    e.shared().iggy.ui.get(p).is_some()
}
