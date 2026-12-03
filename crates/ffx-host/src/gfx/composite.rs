//! Iggy's image over the game's target (docs/host.md, "Iggy"): where the
//! original's `IggyPlayerDraw` has `GDraw` draw the movie into the view
//! `gdraw_setRenderTargetView_00a38300` set (the back buffer, after the
//! scene: `IggyMenuManager_Render_00a267f0`), the layer draws the Flash
//! player's image there, on the immediate context, in the same place of
//! the render thread's commands:
//!
//! - a texture of the image (`R8G8B8A8_UNORM`, premultiplied, updated with
//!   each draw that brings a new image) and its view, one pair for each
//!   image size in use (the HUD's movie and the compass's differ, and both
//!   draw every frame: a single pair was made again at each draw, and with
//!   the render worker each `create` waits for the worker to run everything
//!   queued). A draw of the image the texture already holds (the stage
//!   hands the same [`Image`] out again until the player changes:
//!   `crate::iggy::swf`, `Drawn`) updates nothing: at 4K that is a 33 MB
//!   upload, and with the render worker a 33 MB record copied on the render
//!   thread, at every frame between the movie's ticks;
//! - a quad over the image's rectangle (the viewport at `GDraw`'s origin,
//!   one texel per pixel: `Load`, no filtering), no depth target;
//! - `GDraw`'s blend for every draw the pilot logged (blend state 1,
//!   `ONE`, `INV_SRC_ALPHA`: premultiplied alpha; docs/formats/pc-ui.md,
//!   "How Iggy draws"), no culling, no scissor;
//! - then everything it changed goes back to what the game had bound (the
//!   layer's [`super::Bound`]), so the game's next calls see their own
//!   state, as after `GDraw`.
//!
//! The objects are the layer's own (ids from [`OWN`] up, never a game
//! handle: those are arena addresses below the stub regions), made on the
//! back end directly and left out of the recording: the stream holds what
//! the game drew, and the original's `GDraw` draws stay the allowed
//! difference (`docs/host.md`, "The first comparison").
//!
//! The shaders are `composite.hlsl` beside this file, compiled with the
//! Windows SDK's `fxc` (`tools/host-composite-shaders.sh` prints the
//! arrays below): `vs_4_0` / `ps_4_0`, `/O3`.

use std::sync::{Arc, Weak};

use super::{Create, Gfx, Op};
use crate::com_methods::class;
use ffx_gfx::{DrawKind, StateKind};

/// A premultiplied image: width, height, RGBA rows (`crate::iggy::swf`'s
/// `Image`).
pub type Image = Arc<(u32, u32, Vec<u8>)>;
/// What a slot keeps of the image its texture holds.
type Held = Weak<(u32, u32, Vec<u8>)>;

/// The layer's own object ids.
const OWN: u32 = 0xffff_ff00;
const VS: u32 = OWN;
const PS: u32 = OWN + 1;
const BLEND: u32 = OWN + 2;
const RASTER: u32 = OWN + 3;
/// The first texture and view of the composite's images; [`texture`] and
/// [`view`] give the ones of each slot.
const IMAGES: u32 = OWN + 4;
/// Image textures kept, one per size: a game with two movies of different
/// sizes (the full screen HUD and the 150 x 150 compass) draws both every
/// frame, and one texture would be made again at each draw.
const SLOTS: usize = 6;
// the overlay's ids start at 0xffff_ff20
const _: () = assert!(SLOTS < 8 && IMAGES + 2 * 8 <= OWN + 0x20);

// (`slot` is below `SLOTS`)
#[allow(clippy::cast_possible_truncation)]
const fn texture(slot: usize) -> u32 {
    IMAGES + 2 * slot as u32
}

#[allow(clippy::cast_possible_truncation)]
const fn view(slot: usize) -> u32 {
    IMAGES + 2 * slot as u32 + 1
}

/// `DXGI_FORMAT_R8G8B8A8_UNORM`.
const RGBA8: u32 = 28;
/// `D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP`.
const STRIP: u32 = 5;

/// The objects once made: whether the shaders and states are, and the size
/// of each image texture (0 x 0: none), the next one to give up when a size
/// is new and every slot is in use.
#[derive(Debug, Default)]
pub(super) struct Objects {
    made: bool,
    sizes: [(u32, u32); SLOTS],
    next: usize,
    /// The image each slot's texture holds. A `Weak` keeps the image's
    /// allocation (not its bytes): no other image can have its address
    /// while it is here, so the same address is the same image.
    held: [Option<Held>; SLOTS],
}

/// What [`Objects::pick`] decided for an image size.
#[derive(Debug, PartialEq, Eq)]
enum Pick {
    /// The slot's texture has this size: update it.
    Have(usize),
    /// Make a texture in the slot; `evict`: release the one it holds.
    New { slot: usize, evict: bool },
}

impl Objects {
    /// The slot for an image of `size`: its own if it has one, else an
    /// unused one, else the one given up longest ago.
    fn pick(&mut self, size: (u32, u32)) -> Pick {
        if let Some(slot) = self.sizes.iter().position(|&s| s == size) {
            return Pick::Have(slot);
        }
        let (slot, evict) = match self.sizes.iter().position(|&s| s == (0, 0)) {
            Some(slot) => (slot, false),
            None => {
                let slot = self.next;
                self.next = (slot + 1) % SLOTS;
                (slot, true)
            }
        };
        self.sizes[slot] = (0, 0);
        self.held[slot] = None;
        Pick::New { slot, evict }
    }

    /// Whether the slot's texture holds `image` (its bytes not given to a
    /// later draw since).
    fn holds(&self, slot: usize, image: &Image) -> bool {
        self.held[slot]
            .as_ref()
            .is_some_and(|w| w.strong_count() > 0 && Weak::ptr_eq(w, &Arc::downgrade(image)))
    }
}

/// `D3D11_BLEND_DESC`: no alpha to coverage, one target: `ONE`,
/// `INV_SRC_ALPHA`, `ADD` for colour and alpha, all channels written.
pub(super) fn blend_desc() -> Vec<u8> {
    let mut words = vec![0u32, 0];
    // BlendEnable, Src ONE (2), Dest INV_SRC_ALPHA (6), ADD (1), the same
    // for alpha, write mask 0xf
    words.extend([1, 2, 6, 1, 2, 6, 1, 0xf]);
    // targets 1-7 unused
    words.extend(std::iter::repeat_n(0, 8 * 7));
    words.iter().flat_map(|w| w.to_le_bytes()).collect()
}

/// `D3D11_RASTERIZER_DESC`: solid (3), no culling (1), depth clip on,
/// no scissor, no multisampling.
pub(super) fn raster_desc() -> Vec<u8> {
    [3u32, 1, 0, 0, 0, 0, 1, 0, 0, 0]
        .iter()
        .flat_map(|w| w.to_le_bytes())
        .collect()
}

impl Gfx {
    /// The slot whose texture holds the `w` x `h` image `rows` now (its
    /// texture is made, or updated when the size has one), or `None`.
    fn composite_objects(&mut self, image: &Image) -> Option<usize> {
        let (w, h, ref rows) = **image;
        let ok = |hr: u32| hr >> 31 == 0;
        if !self.composite.made {
            let made = ok(self.backend.create(
                VS,
                &Create::Shader {
                    stage: b'v',
                    bytecode: &VS_DXBC,
                },
            )) && ok(self.backend.create(
                PS,
                &Create::Shader {
                    stage: b'p',
                    bytecode: &PS_DXBC,
                },
            )) && ok(self.backend.create(
                BLEND,
                &Create::State {
                    kind: StateKind::Blend,
                    desc: &blend_desc(),
                },
            )) && ok(self.backend.create(
                RASTER,
                &Create::State {
                    kind: StateKind::Raster,
                    desc: &raster_desc(),
                },
            ));
            if !made {
                return None;
            }
            self.composite.made = true;
        }
        let (slot, evict) = match self.composite.pick((w, h)) {
            Pick::Have(slot) => {
                if self.composite.holds(slot, image) {
                    crate::perf::tally("composite_kept", 1);
                } else {
                    self.backend
                        .op(&Op::Update(texture(slot), 0, None, rows, w * 4, 0));
                    self.composite.held[slot] = Some(Arc::downgrade(image));
                }
                return Some(slot);
            }
            Pick::New { slot, evict } => (slot, evict),
        };
        if evict {
            self.backend.release(view(slot));
            self.backend.release(texture(slot));
        }
        crate::perf::tally("composite_new_size", 1);
        // width, height, 1 mip, 1 layer, RGBA8, 1 sample, DEFAULT,
        // SHADER_RESOURCE, no CPU access, no flags
        let desc = [w, h, 1, 1, RGBA8, 1, 0, 0, 0x8, 0, 0];
        let init = [(w * 4, 0, rows.clone())];
        if !ok(self.backend.create(
            texture(slot),
            &Create::Texture {
                dims: 2,
                desc: &desc,
                init: &init,
            },
        )) {
            return None;
        }
        if !ok(self.backend.create(
            view(slot),
            &Create::View {
                class: class::SRV,
                resource: texture(slot),
                desc: None,
            },
        )) {
            // the slot stays unused ((0, 0)): give its texture back so the
            // next pick of it does not make a second one under the same id
            self.backend.release(texture(slot));
            return None;
        }
        self.composite.sizes[slot] = (w, h);
        self.composite.held[slot] = Some(Arc::downgrade(image));
        Some(slot)
    }

    /// Draws `image` (`w` x `h`, premultiplied RGBA) over the render target
    /// view `target` with its top left at `origin`, then rebinds what the
    /// game had bound. False when the image or the objects are missing.
    pub fn composite(&mut self, target: u32, origin: (i32, i32), image: &Image) -> bool {
        let (w, h, ref rows) = **image;
        if w == 0 || h == 0 || rows.len() < (w as usize) * (h as usize) * 4 {
            return false;
        }
        let Some(slot) = self.composite_objects(image) else {
            return false;
        };
        #[allow(clippy::cast_precision_loss)]
        let viewport = [
            origin.0 as f32,
            origin.1 as f32,
            w as f32,
            h as f32,
            0.0,
            1.0,
        ];
        let b = &mut self.backend;
        b.op(&Op::Targets(&[target], 0));
        b.op(&Op::Viewports(&[viewport]));
        b.op(&Op::Raster(RASTER));
        b.op(&Op::Blend(BLEND, [1.0; 4], u32::MAX));
        b.op(&Op::InputLayout(0));
        b.op(&Op::Topology(STRIP));
        b.op(&Op::Shader(b'v', VS));
        b.op(&Op::Shader(b'g', 0));
        b.op(&Op::Shader(b'p', PS));
        b.op(&Op::Resources(b'p', 0, &[view(slot)]));
        b.op(&Op::Draw(DrawKind::Plain, [4, 0, 0, 0, 0]));
        self.rebind();
        true
    }

    /// Binds again what the composite changed, from the layer's record of
    /// the game's state.
    fn rebind(&mut self) {
        // in the UI of a split frame, the derived blend (`super::split`)
        let blend = self.split_bound_blend();
        let s = &self.bound;
        let b = &mut self.backend;
        b.op(&Op::Resources(b'p', 0, &[s.ps_srv[0]]));
        let n = s.rtv.iter().rposition(|&v| v != 0).map_or(0, |i| i + 1);
        b.op(&Op::Targets(&s.rtv[..n], s.dsv));
        b.op(&Op::Viewports(&[s.viewport]));
        b.op(&Op::Raster(s.raster));
        b.op(&Op::Blend(blend, s.blend_factor, s.sample_mask));
        b.op(&Op::InputLayout(s.layout));
        b.op(&Op::Topology(s.topology));
        b.op(&Op::Shader(b'v', s.vs));
        b.op(&Op::Shader(b'g', s.gs));
        b.op(&Op::Shader(b'p', s.ps));
    }
}

/// `composite.hlsl`'s `vs_main`, `vs_4_0`.
#[rustfmt::skip]
pub(super) const VS_DXBC: [u8; 688] = [
    0x44, 0x58, 0x42, 0x43, 0x1e, 0x60, 0x01, 0x06, 0x64, 0xab, 0xba, 0x51,
    0xbf, 0x64, 0x19, 0x10, 0x38, 0x3a, 0x4d, 0x2b, 0x01, 0x00, 0x00, 0x00,
    0xb0, 0x02, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x34, 0x00, 0x00, 0x00,
    0x80, 0x00, 0x00, 0x00, 0xb4, 0x00, 0x00, 0x00, 0x0c, 0x01, 0x00, 0x00,
    0x34, 0x02, 0x00, 0x00, 0x52, 0x44, 0x45, 0x46, 0x44, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x1c, 0x00, 0x00, 0x00, 0x00, 0x04, 0xfe, 0xff, 0x00, 0x81, 0x00, 0x00,
    0x1c, 0x00, 0x00, 0x00, 0x4d, 0x69, 0x63, 0x72, 0x6f, 0x73, 0x6f, 0x66,
    0x74, 0x20, 0x28, 0x52, 0x29, 0x20, 0x48, 0x4c, 0x53, 0x4c, 0x20, 0x53,
    0x68, 0x61, 0x64, 0x65, 0x72, 0x20, 0x43, 0x6f, 0x6d, 0x70, 0x69, 0x6c,
    0x65, 0x72, 0x20, 0x31, 0x30, 0x2e, 0x31, 0x00, 0x49, 0x53, 0x47, 0x4e,
    0x2c, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00,
    0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x01, 0x00, 0x00,
    0x53, 0x56, 0x5f, 0x56, 0x65, 0x72, 0x74, 0x65, 0x78, 0x49, 0x44, 0x00,
    0x4f, 0x53, 0x47, 0x4e, 0x50, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
    0x08, 0x00, 0x00, 0x00, 0x38, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x0f, 0x00, 0x00, 0x00, 0x44, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x03, 0x0c, 0x00, 0x00, 0x53, 0x56, 0x5f, 0x50, 0x6f, 0x73, 0x69, 0x74,
    0x69, 0x6f, 0x6e, 0x00, 0x54, 0x45, 0x58, 0x43, 0x4f, 0x4f, 0x52, 0x44,
    0x00, 0xab, 0xab, 0xab, 0x53, 0x48, 0x44, 0x52, 0x20, 0x01, 0x00, 0x00,
    0x40, 0x00, 0x01, 0x00, 0x48, 0x00, 0x00, 0x00, 0x60, 0x00, 0x00, 0x04,
    0x12, 0x10, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00,
    0x67, 0x00, 0x00, 0x04, 0xf2, 0x20, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x65, 0x00, 0x00, 0x03, 0x32, 0x20, 0x10, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x68, 0x00, 0x00, 0x02, 0x01, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x07, 0x12, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x0a, 0x10, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x40, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x56, 0x00, 0x00, 0x05, 0x12, 0x00, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x0a, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x32, 0x00, 0x00, 0x09, 0x12, 0x20, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x0a, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x40, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x40, 0x01, 0x40, 0x00, 0x00, 0x00, 0x00, 0x80, 0xbf,
    0x55, 0x00, 0x00, 0x07, 0x42, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x0a, 0x10, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x40, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x56, 0x00, 0x00, 0x05, 0x22, 0x00, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x2a, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x32, 0x00, 0x00, 0x0a, 0x22, 0x20, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x1a, 0x00, 0x10, 0x80, 0x41, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x40, 0x01, 0x40, 0x00, 0x00,
    0x00, 0x00, 0x80, 0x3f, 0x36, 0x00, 0x00, 0x05, 0x32, 0x20, 0x10, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x46, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x36, 0x00, 0x00, 0x08, 0xc2, 0x20, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x02, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0x3f, 0x3e, 0x00, 0x00, 0x01,
    0x53, 0x54, 0x41, 0x54, 0x74, 0x00, 0x00, 0x00, 0x09, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00,
    0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00,
];

/// `composite.hlsl`'s `ps_main`, `ps_4_0`.
#[rustfmt::skip]
pub(super) const PS_DXBC: [u8; 656] = [
    0x44, 0x58, 0x42, 0x43, 0x37, 0x93, 0xff, 0xd1, 0x0f, 0xd1, 0x2c, 0xd4,
    0x97, 0x17, 0xa7, 0xba, 0xc8, 0x55, 0xd0, 0x37, 0x01, 0x00, 0x00, 0x00,
    0x90, 0x02, 0x00, 0x00, 0x05, 0x00, 0x00, 0x00, 0x34, 0x00, 0x00, 0x00,
    0xa8, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x34, 0x01, 0x00, 0x00,
    0x14, 0x02, 0x00, 0x00, 0x52, 0x44, 0x45, 0x46, 0x6c, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x1c, 0x00, 0x00, 0x00, 0x00, 0x04, 0xff, 0xff, 0x00, 0x81, 0x00, 0x00,
    0x42, 0x00, 0x00, 0x00, 0x3c, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
    0x05, 0x00, 0x00, 0x00, 0x04, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff,
    0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x0d, 0x00, 0x00, 0x00,
    0x69, 0x6d, 0x61, 0x67, 0x65, 0x00, 0x4d, 0x69, 0x63, 0x72, 0x6f, 0x73,
    0x6f, 0x66, 0x74, 0x20, 0x28, 0x52, 0x29, 0x20, 0x48, 0x4c, 0x53, 0x4c,
    0x20, 0x53, 0x68, 0x61, 0x64, 0x65, 0x72, 0x20, 0x43, 0x6f, 0x6d, 0x70,
    0x69, 0x6c, 0x65, 0x72, 0x20, 0x31, 0x30, 0x2e, 0x31, 0x00, 0xab, 0xab,
    0x49, 0x53, 0x47, 0x4e, 0x50, 0x00, 0x00, 0x00, 0x02, 0x00, 0x00, 0x00,
    0x08, 0x00, 0x00, 0x00, 0x38, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x0f, 0x00, 0x00, 0x00, 0x44, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
    0x03, 0x03, 0x00, 0x00, 0x53, 0x56, 0x5f, 0x50, 0x6f, 0x73, 0x69, 0x74,
    0x69, 0x6f, 0x6e, 0x00, 0x54, 0x45, 0x58, 0x43, 0x4f, 0x4f, 0x52, 0x44,
    0x00, 0xab, 0xab, 0xab, 0x4f, 0x53, 0x47, 0x4e, 0x2c, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x20, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x0f, 0x00, 0x00, 0x00, 0x53, 0x56, 0x5f, 0x54,
    0x61, 0x72, 0x67, 0x65, 0x74, 0x00, 0xab, 0xab, 0x53, 0x48, 0x44, 0x52,
    0xd8, 0x00, 0x00, 0x00, 0x40, 0x00, 0x00, 0x00, 0x36, 0x00, 0x00, 0x00,
    0x58, 0x18, 0x00, 0x04, 0x00, 0x70, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x55, 0x55, 0x00, 0x00, 0x62, 0x10, 0x00, 0x03, 0x32, 0x10, 0x10, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x65, 0x00, 0x00, 0x03, 0xf2, 0x20, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x68, 0x00, 0x00, 0x02, 0x01, 0x00, 0x00, 0x00,
    0x3d, 0x10, 0x00, 0x07, 0xf2, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46, 0x7e, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x56, 0x00, 0x00, 0x05, 0x32, 0x00, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x46, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x38, 0x00, 0x00, 0x07, 0x32, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x46, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46, 0x10, 0x10, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x1b, 0x00, 0x00, 0x05, 0x32, 0x00, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x46, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x36, 0x00, 0x00, 0x08, 0xc2, 0x00, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x02, 0x40, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x2d, 0x00, 0x00, 0x07,
    0xf2, 0x20, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46, 0x0e, 0x10, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x46, 0x7e, 0x10, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x3e, 0x00, 0x00, 0x01, 0x53, 0x54, 0x41, 0x54, 0x74, 0x00, 0x00, 0x00,
    0x07, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x02, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x02, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shaders_are_whole_dxbc_containers() {
        for code in [&VS_DXBC[..], &PS_DXBC[..]] {
            assert_eq!(&code[..4], b"DXBC");
            let size = u32::from_le_bytes([code[24], code[25], code[26], code[27]]);
            assert_eq!(size as usize, code.len());
        }
    }

    #[test]
    fn two_movies_of_different_sizes_keep_their_textures() {
        let (hud, compass) = ((3840, 2160), (150, 150));
        let mut o = Objects::default();
        assert_eq!(
            o.pick(hud),
            Pick::New {
                slot: 0,
                evict: false
            }
        );
        o.sizes[0] = hud;
        assert_eq!(
            o.pick(compass),
            Pick::New {
                slot: 1,
                evict: false
            }
        );
        o.sizes[1] = compass;
        // every later frame draws both: no new texture
        for _ in 0..100 {
            assert_eq!(o.pick(hud), Pick::Have(0));
            assert_eq!(o.pick(compass), Pick::Have(1));
        }
    }

    #[test]
    fn a_slot_holds_the_image_it_was_given_until_its_bytes_move_on() {
        let mut o = Objects::default();
        let a: Image = Arc::new((2, 1, vec![1; 8]));
        let b: Image = Arc::new((2, 1, vec![1; 8]));
        assert!(!o.holds(0, &a));
        o.held[0] = Some(Arc::downgrade(&a));
        // the same image handed out again: nothing to upload
        assert!(o.holds(0, &Arc::clone(&a)));
        // another image with the same bytes is another image
        assert!(!o.holds(0, &b));
        // the stage took the bytes for its next draw (`recycled`): the
        // texture no longer matches any live image
        let bytes = Arc::try_unwrap(a).unwrap().2;
        let c: Image = Arc::new((2, 1, bytes));
        assert!(!o.holds(0, &c));
        // a new texture in the slot holds nothing yet
        o.held[1] = Some(Arc::downgrade(&c));
        o.sizes = [(9, 9); SLOTS];
        o.next = 1;
        assert!(matches!(o.pick((3, 3)), Pick::New { slot: 1, .. }));
        assert!(!o.holds(1, &c));
    }

    /// A back end that counts the `Update`s of the composite's textures.
    struct Updates(std::sync::Arc<std::sync::Mutex<Vec<u32>>>);

    impl super::super::Backend for Updates {
        fn name(&self) -> &'static str {
            "updates"
        }
        fn create_device(&mut self, _: &super::super::SwapChainDesc, _: u32) -> u32 {
            0
        }
        fn back_buffer(&mut self, _: u32) -> u32 {
            0
        }
        fn create(&mut self, _: u32, _: &Create<'_>) -> u32 {
            0
        }
        fn release(&mut self, _: u32) {}
        fn op(&mut self, op: &Op<'_>) {
            if let Op::Update(id, ..) = op {
                self.0.lock().unwrap().push(*id);
            }
        }
        fn read(&mut self, _: u32, _: u32, _: u32, _: &mut [u8]) -> bool {
            false
        }
        fn query_data(&mut self, _: u32, _: &mut [u8]) -> u32 {
            0
        }
        fn present(&mut self, _: u32, _: u32) -> u32 {
            0
        }
    }

    /// The decision to skip the upload, through `Gfx::composite` itself:
    /// the same image drawn again updates nothing; the bytes the stage took
    /// back for its next draw (a new `Arc`, the same allocation of bytes)
    /// update the texture; two images of one size drawn in turn update at
    /// every draw. Needs `FFX_GAME_DIR` (`Gfx::new` boots the image).
    #[test]
    fn composite_updates_a_slot_only_for_an_image_it_does_not_hold() {
        use super::super::{Choice, Config, SwapChainDesc};
        let Some(dir) = std::env::var_os("FFX_GAME_DIR") else {
            eprintln!("FFX_GAME_DIR is not set; skipping");
            return;
        };
        let e = crate::boot(&std::path::Path::new(&dir).join("FFX.exe")).unwrap();
        let config = Config {
            backend: Choice::Null,
            no_record: true,
            ..Config::default()
        };
        let desc = SwapChainDesc([1280, 720, 60, 1, 0x1c, 0, 0, 1, 0, 0x20, 1, 0, 1, 0, 0]);
        let mut g = Gfx::new(&e, config, desc, 0).unwrap();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        g.backend = Box::new(Updates(std::sync::Arc::clone(&seen)));
        let updates = || seen.lock().unwrap().len();
        let (w, h) = (4, 2);
        let a: Image = Arc::new((w, h, vec![1; 32]));
        // the first draw makes the texture from the image: no `Update`
        assert!(g.composite(2, (0, 0), &a));
        assert_eq!(updates(), 0);
        // the same image, every frame: nothing to upload
        for _ in 0..5 {
            assert!(g.composite(2, (0, 0), &Arc::clone(&a)));
        }
        assert_eq!(updates(), 0, "the held image is not uploaded again");
        // the stage recycles the bytes into a new image: one update, then
        // that image is the one held
        let bytes = Arc::try_unwrap(a).unwrap().2;
        let c: Image = Arc::new((w, h, bytes));
        assert!(g.composite(2, (0, 0), &c));
        assert_eq!(updates(), 1, "recycled bytes are a new image");
        assert!(g.composite(2, (0, 0), &c));
        assert_eq!(updates(), 1);
        // two players of one size share a slot: drawn in turn, each draw
        // brings the other's image
        let p: Image = Arc::new((w, h, vec![2; 32]));
        let q: Image = Arc::new((w, h, vec![3; 32]));
        for _ in 0..3 {
            assert!(g.composite(2, (0, 0), &p));
            assert!(g.composite(2, (0, 0), &q));
        }
        assert_eq!(updates(), 1 + 6);
        // and the image of another size has its own slot, which keeps its
        let big: Image = Arc::new((8, 4, vec![4; 128]));
        assert!(g.composite(2, (0, 0), &big));
        assert!(g.composite(2, (0, 0), &big));
        assert!(g.composite(2, (0, 0), &q));
        assert_eq!(updates(), 1 + 6, "a slot of another size is not disturbed");
    }

    #[test]
    fn a_new_size_past_the_slots_gives_up_the_oldest_in_turn() {
        let mut o = Objects::default();
        for i in 0..SLOTS {
            let size = (100 + u32::try_from(i).unwrap(), 100);
            let Pick::New { slot, evict } = o.pick(size) else {
                panic!("a new size")
            };
            assert_eq!((slot, evict), (i, false));
            o.sizes[slot] = size;
        }
        for i in 0..SLOTS {
            let size = (200 + u32::try_from(i).unwrap(), 100);
            assert_eq!(
                o.pick(size),
                Pick::New {
                    slot: i,
                    evict: true
                }
            );
            o.sizes[i] = size;
        }
        // the first six sizes are gone, the new ones stay
        assert_eq!(o.pick((200, 100)), Pick::Have(0));
        assert!(matches!(o.pick((100, 100)), Pick::New { .. }));
    }

    #[test]
    fn the_descriptions_have_the_api_sizes() {
        // D3D11_BLEND_DESC, D3D11_RASTERIZER_DESC
        assert_eq!(blend_desc().len(), 264);
        assert_eq!(raster_desc().len(), 40);
    }
}
