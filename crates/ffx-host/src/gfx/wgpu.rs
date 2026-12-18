//! The portable back end of [`crate::gfx`]: the game's Direct3D 11 calls
//! drawn with wgpu (Vulkan, Metal, Direct3D 12), the game's own shaders
//! translated from DXBC to WGSL by `ffx-dxbc` (docs/host.md, "The wgpu
//! back end"; docs/m6.md).
//!
//! Direct3D 11 is an immediate API: every call takes effect in order,
//! resource writes between draws included. wgpu records command buffers
//! and its queue writes land before the next submission's commands. So
//! the back end records what the calls describe (`Cmd`) and turns the
//! list into one command buffer at `Present`, a read-back or `Flush`
//! (`Wgpu::flush`):
//!
//! - constant buffers live on the CPU (`Buf::shadow`); a draw copies the
//!   windows it binds into the frame's uniform arena and binds them at
//!   their offsets (dynamic offsets, so bind groups are cached);
//! - dynamic vertex and index buffers (`D3D11_USAGE_DYNAMIC`) likewise:
//!   a draw copies the bytes it reads into the frame's geometry arena;
//! - writes to other resources go straight to the queue when no recorded
//!   command uses the resource yet, else through the upload arena as a
//!   copy in the command list, in their place;
//! - the state objects become pipeline state; pipelines are cached by the
//!   interned descriptions, the formats and the vertex layout.
//!
//! What wgpu can't state is emulated, as in the proof of concept
//! (docs/m6.md): alpha to coverage on a single-sampled target is a
//! discard below 0.5 in the pixel shader; a depth texture read as a float
//! texture is read from a 32-bit float copy (`DepthToFloat`); a shader
//! resource that is also a target of the draw reads as unbound, as the
//! Direct3D 11 runtime unbinds it.
//!
//! The device draws into an offscreen back buffer of the game's size and
//! format; `Present` copies it onto the window's surface (a handle from
//! the platform: [`crate::platform::GfxWindow`]) when there is one. Without
//! a window it renders offscreen only (headless runs, tests, parity
//! captures on Windows).

// GPU sizes, offsets and coordinates move between u32, i32, u64, f32 and
// usize all the time; the values are small. One arm per call or object
// kind.
#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::too_many_lines,
    clippy::many_single_char_names,
    clippy::struct_excessive_bools
)]

mod formats;
mod pipecache;
mod present;

/// Draws on the API `name` (`dx12`, `vulkan`, `metal`) unless
/// `FFX_HOST_WGPU_BACKEND` names one (`crate::graphics_api`).
pub fn prefer_api(name: &str) {
    present::prefer(name);
}
#[cfg(test)]
mod regress;
mod warm;
#[cfg(feature = "xr")]
mod xr;
/// A build without VR (feature `xr`): what `open` would get from the
/// session's module, never made.
#[cfg(not(feature = "xr"))]
#[allow(dead_code)]
mod xr {
    use ::wgpu as w;

    pub(super) struct Opened {
        pub instance: w::Instance,
        pub adapter: w::Adapter,
        pub device: w::Device,
        pub queue: w::Queue,
        pub xr: Xr,
    }

    /// No session in this build.
    pub(super) enum Xr {}
}

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use ::wgpu as w;
use ffx_dxbc::Container;
use ffx_dxbc::sm4::Dim;
use ffx_dxbc::wgsl::{self, TextureKind};
use ffx_gfx::{DrawKind, Element, StateKind, Subresource};

use crate::com::{E_FAIL, E_INVALIDARG, S_FALSE, S_OK};
use crate::com_methods::class;
use crate::exec::Shared;
use crate::gfx::{Backend, Create, Op, SwapChainDesc};
use crate::platform::GfxWindow;

/// Vertex buffer slots the back end follows (`D3D11_IA_VERTEX_INPUT_RESOURCE_SLOT_COUNT`
/// is 32; the game binds a few).
const VERTEX_SLOTS: usize = 16;
/// Shader resource and sampler slots per stage the back end follows.
const SRV_SLOTS: usize = 32;
const SAMPLER_SLOTS: usize = 16;
/// Constant buffer slots per stage (`D3D11_COMMONSHADER_CONSTANT_BUFFER_API_SLOT_COUNT`).
const CB_SLOTS: usize = 14;
/// The number of submitted frames kept in flight after Present returns.
const FRAMES_AHEAD: usize = 2;
const GPU_WAIT_SLICE: Duration = Duration::from_millis(50);
/// Bind groups kept before the cache starts over.
const BIND_GROUP_CACHE: usize = 8192;

/// VR asked for: the device through the `OpenXR` runtime (`xr::open`);
/// `None` (VR unavailable, with the reason) without a runtime or a headset,
/// or in a build without VR.
#[cfg(feature = "xr")]
fn open_xr(r: crate::xr::Request) -> Option<xr::Opened> {
    xr::open(wanted_features(pipecache::enabled(false)), r.ui_distance)
        .map_err(|e| crate::xr::set_status(crate::xr::Status::Unavailable, &e))
        .ok()
}

#[cfg(not(feature = "xr"))]
#[allow(clippy::needless_pass_by_value)]
fn open_xr(_: crate::xr::Request) -> Option<xr::Opened> {
    crate::xr::set_status(
        crate::xr::Status::Unavailable,
        "this build has no VR (feature xr)",
    );
    None
}

/// The features the back end uses where the GPU has them (the driver's
/// pipeline cache only when the disk caches are on).
fn wanted_features(pipeline_cache: bool) -> w::Features {
    let cache = if pipeline_cache {
        w::Features::PIPELINE_CACHE
    } else {
        w::Features::empty()
    };
    cache
        | w::Features::TEXTURE_COMPRESSION_BC
        | w::Features::DEPTH32FLOAT_STENCIL8
        | w::Features::FLOAT32_FILTERABLE
        | w::Features::FLOAT32_BLENDABLE
        | w::Features::DEPTH_CLIP_CONTROL
        | w::Features::POLYGON_MODE_LINE
        | w::Features::ADDRESS_MODE_CLAMP_TO_BORDER
        | w::Features::ADDRESS_MODE_CLAMP_TO_ZERO
        | w::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES
        | w::Features::RG11B10UFLOAT_RENDERABLE
        | w::Features::TEXTURE_FORMAT_16BIT_NORM
}

/// A window handle for wgpu, from the platform's.
struct Handle(Arc<dyn GfxWindow>);

impl std::fmt::Debug for Handle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("platform window")
    }
}

impl raw_window_handle::HasWindowHandle for Handle {
    fn window_handle(
        &self,
    ) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        self.0.window_handle()
    }
}

impl raw_window_handle::HasDisplayHandle for Handle {
    fn display_handle(
        &self,
    ) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError> {
        self.0.display_handle()
    }
}

/// A texture's description, whatever its dimensions.
#[derive(Debug, Clone, Copy)]
struct TexDesc {
    dims: u8,
    width: u32,
    height: u32,
    /// Array layers (1D, 2D) or depth (3D).
    layers: u32,
    mips: u32,
    format: u32,
    samples: u32,
    bind: u32,
    misc: u32,
}

impl TexDesc {
    fn new(dims: u8, d: &[u32]) -> Option<Self> {
        let g = |i: usize| d.get(i).copied().unwrap_or(0);
        let mut t = match dims {
            1 => Self {
                dims,
                width: g(0),
                height: 1,
                mips: g(1),
                layers: g(2),
                format: g(3),
                samples: 1,
                bind: g(5),
                misc: g(7),
            },
            2 => Self {
                dims,
                width: g(0),
                height: g(1),
                mips: g(2),
                layers: g(3),
                format: g(4),
                samples: g(5),
                bind: g(8),
                misc: g(10),
            },
            3 => Self {
                dims,
                width: g(0),
                height: g(1),
                layers: g(2),
                mips: g(3),
                format: g(4),
                samples: 1,
                bind: g(6),
                misc: g(8),
            },
            _ => return None,
        };
        t.width = t.width.max(1);
        t.height = t.height.max(1);
        t.layers = t.layers.max(1);
        t.samples = t.samples.max(1);
        if t.mips == 0 {
            // a full chain
            let big = t
                .width
                .max(t.height)
                .max(if dims == 3 { t.layers } else { 1 });
            t.mips = 32 - big.leading_zeros();
        }
        Some(t)
    }

    fn cube(&self) -> bool {
        self.misc & 0x4 != 0
    }

    fn mip_size(&self, mip: u32) -> (u32, u32) {
        ((self.width >> mip).max(1), (self.height >> mip).max(1))
    }
}

/// A buffer.
struct Buf {
    /// The GPU's (none for a constant buffer: its windows go into the
    /// uniform arena).
    buffer: Option<w::Buffer>,
    desc: [u32; 6],
    /// The contents as the game wrote them (constant, dynamic, index,
    /// staging and default buffers; immutable vertex data has none).
    shadow: Option<Vec<u8>>,
    /// Bumped by every write (the uniform arena's reuse key).
    version: u64,
    /// The flush that last recorded a command reading or writing it.
    epoch: u64,
}

impl Buf {
    fn dynamic(&self) -> bool {
        self.desc[1] == 2
    }
}

/// A texture.
struct Tex {
    texture: w::Texture,
    desc: TexDesc,
    format: w::TextureFormat,
    serial: u64,
    epoch: u64,
}

/// A view.
#[derive(Clone)]
struct ViewObj {
    class: usize,
    view: Arc<w::TextureView>,
    serial: u64,
    texture: w::Texture,
    tex_serial: u64,
    /// The texture's object (the one the view was made of: it is the
    /// texture viewed while its serial is `tex_serial`).
    tex_id: u32,
    /// The view's format.
    format: w::TextureFormat,
    samples: u32,
    /// The size of the viewed mip.
    size: (u32, u32),
    dimension: w::TextureViewDimension,
    /// A depth-stencil texture's depth aspect.
    depth: bool,
    /// A depth-stencil texture's stencil aspect.
    stencil: bool,
    base_mip: u32,
    /// The mip levels and array layers the view covers (what `GenerateMips` fills).
    mip_count: u32,
    base_layer: u32,
    layers: u32,
}

struct ShaderObj {
    bytecode: Arc<[u8]>,
    hash: u64,
}

enum Obj {
    Buf(Buf),
    Tex(Tex),
    View(ViewObj),
    Shader(ShaderObj),
    Layout(Vec<Element>, u32),
    /// A state: kind, description, interned key.
    State(StateKind, Vec<u8>, u32),
    Query,
    /// An object the back end has no use for (an unordered access view, a
    /// buffer's shader resource view).
    Other,
}

/// What is bound on the immediate context.
#[derive(Clone)]
struct Bound {
    layout: u32,
    topology: u32,
    vertex: [(u32, u32, u32); VERTEX_SLOTS],
    index: (u32, u32, u32),
    vs: u32,
    ps: u32,
    gs: u32,
    /// Per stage (vertex, pixel): buffer, first constant, constants (0:
    /// the whole buffer).
    cb: [[(u32, u32, u32); CB_SLOTS]; 2],
    srv: [[u32; SRV_SLOTS]; 2],
    sampler: [[u32; SAMPLER_SLOTS]; 2],
    rtv: [u32; 8],
    dsv: u32,
    blend: u32,
    blend_factor: [f32; 4],
    sample_mask: u32,
    depth: u32,
    stencil_ref: u32,
    raster: u32,
    viewport: [f32; 6],
    scissor: [i32; 4],
}

impl Default for Bound {
    fn default() -> Self {
        Self {
            layout: 0,
            topology: 0,
            vertex: [(0, 0, 0); VERTEX_SLOTS],
            index: (0, 0, 0),
            vs: 0,
            ps: 0,
            gs: 0,
            cb: [[(0, 0, 0); CB_SLOTS]; 2],
            srv: [[0; SRV_SLOTS]; 2],
            sampler: [[0; SAMPLER_SLOTS]; 2],
            rtv: [0; 8],
            dsv: 0,
            blend: 0,
            blend_factor: [1.0; 4],
            sample_mask: u32::MAX,
            depth: 0,
            stencil_ref: 0,
            raster: 0,
            viewport: [0.0; 6],
            scissor: [0; 4],
        }
    }
}

/// A vertex and pixel shader pair, linked and translated.
struct Linked {
    serial: u64,
    /// The shaders' bytecode (what a recorded pipeline is made again from).
    vs_code: Arc<[u8]>,
    ps_code: Option<Arc<[u8]>>,
    vs: wgsl::Shader,
    ps: Option<wgsl::Shader>,
    vs_module: w::ShaderModule,
    ps_module: Option<w::ShaderModule>,
    /// The pixel shader with alpha to coverage as a test (made on first
    /// use).
    alpha_test: Mutex<Option<w::ShaderModule>>,
    layout: w::PipelineLayout,
    groups: [w::BindGroupLayout; 2],
    /// Whether the constant buffers are bound at dynamic offsets (bind
    /// groups cached) or each draw gets its own groups.
    dynamic: bool,
    /// The vertex shader reads `SV_VertexID` (its vertices can't be
    /// renumbered).
    vertex_id: bool,
    /// The slots whose shader type depends on whether a color or depth SRV is bound.
    multisampled_slots: [u32; 2],
    /// The slots of [`Self::multisampled_slots`] this variant reads as
    /// depth (`Wgpu::linked`'s key; the warm-up makes only `[0; 2]`).
    depth_slots: [u32; 2],
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Hash)]
struct PipelineKey {
    linked: u64,
    layout: u32,
    strides: [u32; VERTEX_SLOTS],
    topology: u32,
    strip_index: Option<u32>,
    blend: u32,
    depth: u32,
    raster: u32,
    sample_mask: u32,
    colors: Vec<Option<w::TextureFormat>>,
    depth_format: Option<w::TextureFormat>,
    samples: u32,
}

/// A vertex and pixel shader pair, translated and made into modules on
/// `device` (on any thread).
fn link_shaders(
    device: &w::Device,
    vb: &Arc<[u8]>,
    p: Option<&Arc<[u8]>>,
    serial: u64,
    depth_slots: [u32; 2],
) -> Result<Linked, String> {
    let limits = device.limits();
    let vc = Container::parse(vb).map_err(|e| e.to_string())?;
    let pc = match p {
        Some(b) => Some(Container::parse(b).map_err(|e| e.to_string())?),
        None => None,
    };
    let varyings = match &pc {
        Some(pc) => wgsl::link(&vc, pc),
        None => wgsl::own_varyings(&vc),
    }
    .map_err(|e| e.to_string())?;
    let vs = wgsl::translate_with_multisampled_depth(&vc, &varyings, 0, depth_slots[0])
        .map_err(|e| e.to_string())?;
    let ps = match &pc {
        Some(pc) => Some(
            wgsl::translate_with_multisampled_depth(pc, &varyings, 1, depth_slots[1])
                .map_err(|e| e.to_string())?,
        ),
        None => None,
    };
    // the slots whose type depends on a color or a depth view being bound
    let multisampled_slots = |shader: &wgsl::Shader| {
        shader
            .textures
            .iter()
            .filter(|t| t.kind.is_multisampled())
            .fold(0, |mask, t| mask | 1u32.checked_shl(t.slot).unwrap_or(0))
    };
    let multisampled_slots = [
        multisampled_slots(&vs),
        ps.as_ref().map_or(0, multisampled_slots),
    ];
    let vertex_id = vc
        .inputs()
        .map_err(|e| e.to_string())?
        .iter()
        .any(|s| s.system == 6);
    let scope = device.push_error_scope(w::ErrorFilter::Validation);
    let vs_module = device.create_shader_module(w::ShaderModuleDescriptor {
        label: Some("vs"),
        source: w::ShaderSource::Wgsl(vs.wgsl.clone().into()),
    });
    let ps_module = ps.as_ref().map(|ps| {
        device.create_shader_module(w::ShaderModuleDescriptor {
            label: Some("ps"),
            source: w::ShaderSource::Wgsl(ps.wgsl.clone().into()),
        })
    });
    let buffers = vs.buffers.len() + ps.as_ref().map_or(0, |p| p.buffers.len());
    let dynamic = buffers as u32 <= limits.max_dynamic_uniform_buffers_per_pipeline_layout;
    let empty = wgsl::Shader {
        wgsl: String::new(),
        vertex: false,
        buffers: Vec::new(),
        textures: Vec::new(),
        samplers: Vec::new(),
        inputs: Vec::new(),
        targets: Vec::new(),
        writes_depth: false,
    };
    let g0 = group_layout(device, &vs, w::ShaderStages::VERTEX, dynamic);
    let g1 = group_layout(
        device,
        ps.as_ref().unwrap_or(&empty),
        w::ShaderStages::FRAGMENT,
        dynamic,
    );
    let layout = device.create_pipeline_layout(&w::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&g0), Some(&g1)],
        immediate_size: 0,
    });
    if let Some(e) = pollster::block_on(scope.pop()) {
        return Err(e.to_string());
    }
    Ok(Linked {
        serial,
        vs_code: vb.clone(),
        ps_code: p.cloned(),
        vs,
        ps,
        vs_module,
        ps_module,
        alpha_test: Mutex::new(None),
        layout,
        groups: [g0, g1],
        dynamic,
        vertex_id,
        multisampled_slots,
        depth_slots,
    })
}

/// What a pipeline is made of besides the shaders and the attachments:
/// the bound state (owned, so a recorded pipeline can be made again).
#[derive(Clone)]
struct Cfg {
    blend: Option<(Vec<u8>, u32)>,
    depth: Option<(Vec<u8>, u32)>,
    raster: Option<(Vec<u8>, u32)>,
    elements: Vec<Element>,
    layout_key: u32,
    topology: u32,
    /// The index buffer's format code (42 is 32-bit).
    index_code: u32,
    sample_mask: u32,
}

/// A pipeline made, and what was wrong but did not stop it.
struct Compiled {
    pipeline: Result<w::RenderPipeline, String>,
    notes: Vec<String>,
}

/// The pipeline for `cfg` over `linked` with these attachments, made on
/// `device` (on any thread).
#[allow(clippy::too_many_arguments)] // the pipeline's inputs
fn compile_pipeline(
    device: &w::Device,
    cache: Option<&w::PipelineCache>,
    linked: &Linked,
    cfg: &Cfg,
    strides: [u32; VERTEX_SLOTS],
    colors: &[Option<w::TextureFormat>],
    depth_format: Option<w::TextureFormat>,
    samples: u32,
    indexed: bool,
) -> Compiled {
    let mut notes = Vec::new();
    let pipeline = (|| -> Result<w::RenderPipeline, String> {
        let Some(topology) = formats::topology(cfg.topology) else {
            return Err(format!("topology {}", cfg.topology));
        };
        let strip = matches!(
            topology,
            w::PrimitiveTopology::TriangleStrip | w::PrimitiveTopology::LineStrip
        ) && indexed;
        let (blend, depth, raster) = (&cfg.blend, &cfg.depth, &cfg.raster);
        let elements = &cfg.elements;
        let limits = device.limits();
        let features = device.features();
        // vertex buffers: the attributes the shader reads, per slot
        let mut offsets = [0u32; VERTEX_SLOTS];
        let mut placed = Vec::new();
        for e in elements {
            let slot = (e.slot as usize).min(VERTEX_SLOTS - 1);
            let offset = if e.offset == u32::MAX {
                offsets[slot]
            } else {
                e.offset
            };
            match formats::vertex_format(e.format) {
                Some(f) => {
                    offsets[slot] = offset + f.size() as u32;
                    placed.push((e, offset, f));
                }
                None => notes.push(format!("vertex format {}", e.format)),
            }
        }
        let mut per_slot: Vec<(u32, bool, Vec<w::VertexAttribute>)> = Vec::new();
        let mut missing = Vec::new();
        for input in &linked.vs.inputs {
            let Some((e, offset, format)) = placed.iter().find(|(e, _, _)| {
                e.semantic.eq_ignore_ascii_case(&input.semantic) && e.index == input.index
            }) else {
                missing.push(format!("{}{}", input.semantic, input.index));
                continue;
            };
            let i = match per_slot.iter().position(|p| p.0 == e.slot) {
                Some(i) => i,
                None => {
                    per_slot.push((e.slot, e.per_instance, Vec::new()));
                    per_slot.len() - 1
                }
            };
            // Direct3D lets an element run past the stride; wgpu doesn't:
            // keep the components that fit
            let stride = strides.get(e.slot as usize).copied().unwrap_or(0);
            let format = shrink_format(*format, stride.saturating_sub(*offset));
            per_slot[i].2.push(w::VertexAttribute {
                format,
                offset: u64::from(*offset),
                shader_location: input.location,
            });
        }
        if !missing.is_empty() {
            return Err(format!(
                "vertex inputs missing from the layout: {}",
                missing.join(",")
            ));
        }
        per_slot.sort_by_key(|p| p.0);
        let slots = per_slot.iter().map(|p| p.0 + 1).max().unwrap_or(0);
        if slots > limits.max_vertex_buffers {
            return Err(format!(
                "vertex slot {slots} past the adapter's {}",
                limits.max_vertex_buffers
            ));
        }
        let buffers: Vec<Option<w::VertexBufferLayout>> = (0..slots)
            .map(|slot| {
                let p = per_slot.iter().find(|p| p.0 == slot);
                Some(w::VertexBufferLayout {
                    array_stride: u64::from(strides.get(slot as usize).copied().unwrap_or(0)),
                    step_mode: if p.is_some_and(|p| p.1) {
                        w::VertexStepMode::Instance
                    } else {
                        w::VertexStepMode::Vertex
                    },
                    attributes: p.map_or(&[][..], |p| &p.2),
                })
            })
            .collect();
        let bdesc = blend.as_ref().map(|b| b.0.as_slice());
        let written: Vec<u32> = linked
            .ps
            .as_ref()
            .map_or(Vec::new(), |p| p.targets.iter().map(|t| t.0).collect());
        let targets: Vec<Option<w::ColorTargetState>> = colors
            .iter()
            .enumerate()
            .map(|(i, f)| {
                f.map(|format| {
                    let (blend, mask) = formats::blend(bdesc, i);
                    let float = matches!(
                        format.sample_type(None, None),
                        Some(w::TextureSampleType::Float { .. })
                    );
                    w::ColorTargetState {
                        format,
                        blend: blend.filter(|_| float),
                        write_mask: if written.contains(&(i as u32)) {
                            mask
                        } else {
                            w::ColorWrites::empty()
                        },
                    }
                })
            })
            .collect();
        let rdesc = raster.as_ref().map(|r| r.0.as_slice());
        let (cull, front, mut bias, _) = formats::raster(rdesc);
        let (wire, depth_clip) = formats::raster_extra(rdesc);
        if !matches!(
            topology,
            w::PrimitiveTopology::TriangleList | w::PrimitiveTopology::TriangleStrip
        ) {
            bias = w::DepthBiasState::default();
        }
        let depth_stencil = depth_format
            .map(|f| formats::depth_stencil(depth.as_ref().map(|d| d.0.as_slice()), f, bias));
        let a2c = formats::alpha_to_coverage(bdesc);
        let fragment_module = match (&linked.ps_module, samples == 1 && a2c) {
            (None, _) => None,
            (Some(m), false) => Some(m.clone()),
            (Some(_), true) => {
                // Alpha to coverage on a single-sampled target: Direct3D 11
                // covers the one sample when the output alpha is at least
                // 0.5 (the backgrounds' cut-outs, kami0100's book;
                // docs/m6.md); wgpu allows it only with multisampling.
                let mut cached = linked
                    .alpha_test
                    .lock()
                    .map_err(|_| "alpha test lock".to_string())?;
                if cached.is_none() {
                    let source = linked
                        .ps
                        .as_ref()
                        .ok_or("no pixel shader")?
                        .wgsl
                        .replacen(
                        "    run();\n    var out: Out;",
                        "    run();\n    if (bitcast<vec4<f32>>(o0).w < 0.5) { discard; }\n    var out: Out;",
                        1,
                    );
                    *cached = Some(device.create_shader_module(w::ShaderModuleDescriptor {
                        label: Some("ps, alpha to coverage as a test"),
                        source: w::ShaderSource::Wgsl(source.into()),
                    }));
                }
                cached.clone()
            }
        };
        let scope = device.push_error_scope(w::ErrorFilter::Validation);
        let pipeline = device.create_render_pipeline(&w::RenderPipelineDescriptor {
            label: None,
            layout: Some(&linked.layout),
            vertex: w::VertexState {
                module: &linked.vs_module,
                entry_point: Some("main"),
                compilation_options: w::PipelineCompilationOptions::default(),
                buffers: &buffers,
            },
            primitive: w::PrimitiveState {
                topology,
                strip_index_format: strip.then_some(if cfg.index_code == 42 {
                    w::IndexFormat::Uint32
                } else {
                    w::IndexFormat::Uint16
                }),
                front_face: front,
                cull_mode: cull,
                unclipped_depth: !depth_clip && features.contains(w::Features::DEPTH_CLIP_CONTROL),
                polygon_mode: if wire && features.contains(w::Features::POLYGON_MODE_LINE) {
                    w::PolygonMode::Line
                } else {
                    w::PolygonMode::Fill
                },
                conservative: false,
            },
            depth_stencil,
            multisample: w::MultisampleState {
                count: samples,
                mask: u64::from(cfg.sample_mask),
                alpha_to_coverage_enabled: samples > 1 && a2c,
            },
            fragment: fragment_module.as_ref().map(|m| w::FragmentState {
                module: m,
                entry_point: Some("main"),
                compilation_options: w::PipelineCompilationOptions::default(),
                targets: &targets,
            }),
            multiview_mask: None,
            cache,
        });
        match pollster::block_on(scope.pop()) {
            Some(e) => Err(format!("pipeline: {e}")),
            None => Ok(pipeline),
        }
    })();
    Compiled { pipeline, notes }
}

/// The key of a pipeline in the back end's table; `None` for a topology
/// there is no pipeline for.
#[allow(clippy::too_many_arguments)] // the pipeline's inputs
fn pipeline_key(
    linked: &Linked,
    cfg: &Cfg,
    strides: [u32; VERTEX_SLOTS],
    colors: &[Option<w::TextureFormat>],
    depth_format: Option<w::TextureFormat>,
    samples: u32,
    indexed: bool,
) -> Option<PipelineKey> {
    let topology = formats::topology(cfg.topology)?;
    let strip = matches!(
        topology,
        w::PrimitiveTopology::TriangleStrip | w::PrimitiveTopology::LineStrip
    ) && indexed;
    Some(PipelineKey {
        linked: linked.serial,
        layout: cfg.layout_key,
        strides,
        topology: cfg.topology,
        strip_index: strip.then_some(cfg.index_code),
        blend: cfg.blend.as_ref().map_or(0, |b| b.1),
        depth: cfg.depth.as_ref().map_or(0, |b| b.1),
        raster: cfg.raster.as_ref().map_or(0, |b| b.1),
        sample_mask: cfg.sample_mask,
        colors: colors.to_vec(),
        depth_format,
        samples,
    })
}

/// Where a draw reads vertices or indices.
#[derive(Clone)]
enum Src {
    /// The frame's geometry arena, at this offset.
    Arena(u64),
    /// A buffer of the game's, at this offset.
    Buffer(w::Buffer, u64),
}

/// The views, samplers and constant windows of one bind group.
struct BindSpec {
    views: Vec<(u32, Arc<w::TextureView>, u64)>,
    samplers: Vec<(u32, Arc<w::Sampler>, u64)>,
    /// (slot, offset into the uniform arena, size).
    uniforms: Vec<(u32, u64, u64)>,
}

/// What is set on the open draw pass. A pass keeps its pipeline, bind
/// groups (with their dynamic offsets), viewport, scissor, blend constant
/// and stencil reference from one draw to the next, whatever the pipeline
/// (WebGPU, "GPURenderPassEncoder": each is the pass's own state, checked
/// at the draw), and a new pass begins with none of them set: so a draw
/// sets only what differs from what its pass has. Vertex and index
/// buffers are set by every draw.
#[derive(Default)]
struct PassState {
    pipeline: Option<Arc<w::RenderPipeline>>,
    /// Each group and the dynamic offsets it was set with.
    groups: [Option<Arc<w::BindGroup>>; 2],
    offsets: [Vec<u32>; 2],
    /// As bits: the same value is the same bits.
    viewport: Option<[u32; 6]>,
    scissor: Option<[u32; 4]>,
    blend_constant: Option<[u32; 4]>,
    stencil_ref: Option<u32>,
}

impl PassState {
    /// A new pass: nothing is set.
    fn begin(&mut self) {
        self.pipeline = None;
        self.groups = [None, None];
        self.viewport = None;
        self.scissor = None;
        self.blend_constant = None;
        self.stencil_ref = None;
    }
}

/// A draw's attachments.
#[derive(Clone)]
struct Targets {
    colors: Vec<Option<(Arc<w::TextureView>, u64)>>,
    /// The colour views' formats, by attachment.
    formats: [Option<w::TextureFormat>; 8],
    depth: Option<(Arc<w::TextureView>, u64, bool)>,
}

impl Targets {
    /// Whether `o` has the attachments of `self` (`key` without its
    /// allocations).
    fn same(&self, o: &Targets) -> bool {
        let serial = |c: &Option<(Arc<w::TextureView>, u64)>| c.as_ref().map_or(0, |c| c.1);
        self.colors.len() == o.colors.len()
            && self
                .colors
                .iter()
                .zip(&o.colors)
                .all(|(a, b)| serial(a) == serial(b))
            && self.depth.as_ref().map_or(0, |d| d.1) == o.depth.as_ref().map_or(0, |d| d.1)
    }

    fn key(&self) -> (Vec<u64>, u64) {
        (
            self.colors
                .iter()
                .map(|c| c.as_ref().map_or(0, |c| c.1))
                .collect(),
            self.depth.as_ref().map_or(0, |d| d.1),
        )
    }
}

/// The resolves that end the pass `first` begins. The draws after it on the
/// same targets come first, then resolves of the pass's colour attachments:
/// each of those is taken off `rest` and returned by attachment, to be the
/// attachment's resolve target, so the multisampled data is resolved as the
/// pass ends and not read back by a pass of the resolve's own. Only a
/// resolve of the whole attachment (one mip, one layer, the same format)
/// that no draw of the pass samples (a pass that samples its own resolve
/// target is invalid) is taken, and only a run of them: the order of
/// resolves is kept. Two resolves into one texture are not both taken. A
/// pass that took a resolve ends with it: the second value is the number of
/// draws in `rest` that still belong to the pass (`None`: no resolve taken,
/// the pass goes on as long as draws share its targets).
fn pass_resolves(
    first: &DrawCmd,
    rest: &mut VecDeque<Cmd>,
) -> (Vec<Option<Arc<w::TextureView>>>, Option<usize>) {
    let mut out = vec![None; first.targets.colors.len()];
    if !fuse_resolves() {
        return (out, None);
    }
    let mut end = 0;
    while let Some(Cmd::Draw(d)) = rest.get(end) {
        if !d.targets.same(&first.targets) {
            break;
        }
        end += 1;
    }
    let mut taken = 0;
    while let Some(Cmd::Resolve {
        src, dst, format, ..
    }) = rest.get(end + taken)
    {
        let samples_dst = |d: &DrawCmd| {
            d.binds
                .iter()
                .flat_map(|b| &b.views)
                .any(|v| v.1.texture() == dst.texture())
        };
        let Some(k) = first.targets.colors.iter().enumerate().position(|(k, c)| {
            out[k].is_none()
                && first.targets.formats[k] == Some(*format)
                && c.as_ref().is_some_and(|(v, _)| {
                    let t = v.texture();
                    t == src.texture() && t.mip_level_count() == 1 && t.depth_or_array_layers() == 1
                })
        }) else {
            break;
        };
        if samples_dst(first)
            || (0..end).any(|i| matches!(rest.get(i), Some(Cmd::Draw(d)) if samples_dst(d)))
        {
            break;
        }
        // one pass cannot resolve two attachments into one texture; the
        // original ran the resolves in order and the last one won
        if out.iter().flatten().any(|o| o.texture() == dst.texture()) {
            break;
        }
        out[k] = Some(dst.clone());
        taken += 1;
    }
    rest.drain(end..end + taken);
    (out, (taken > 0).then_some(end))
}

/// The resolve that follows the clear of `view` (in `format`) with only
/// clears of other textures between them: it comes off `rest` and is the
/// clear pass's resolve target. A clear of the resolve's destination in
/// between would be undone by it, so it stops the search.
fn clear_resolve(
    view: &w::TextureView,
    format: w::TextureFormat,
    rest: &mut VecDeque<Cmd>,
) -> Option<Arc<w::TextureView>> {
    if !fuse_resolves() {
        return None;
    }
    let mut at = 0;
    let found = loop {
        match rest.get(at)? {
            Cmd::ClearDepth { .. } => at += 1,
            Cmd::ClearColor { view: v, .. } if v.texture() != view.texture() => at += 1,
            Cmd::Resolve {
                src,
                dst,
                format: f,
                ..
            } => {
                let t = src.texture();
                let skipped_dst = rest.iter().take(at).any(|c| match c {
                    Cmd::ClearDepth { view: v, .. } | Cmd::ClearColor { view: v, .. } => {
                        v.texture() == dst.texture()
                    }
                    _ => false,
                });
                break (t == view.texture()
                    && t.mip_level_count() == 1
                    && t.depth_or_array_layers() == 1
                    && *f == format
                    && !skipped_dst)
                    .then(|| dst.clone());
            }
            _ => return None,
        }
    };
    if found.is_some() {
        rest.remove(at);
    }
    found
}

/// Whether a pass ends with the resolves that follow it. Off by default:
/// `FFX_HOST_WGPU_FUSE_RESOLVES=1` turns it on (each resolve is a pass of
/// its own otherwise). The unit tests run with it on, since they test the
/// fused passes. Docs: docs/host.md, "Passes and resolves".
fn fuse_resolves() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        cfg!(test) || std::env::var_os("FFX_HOST_WGPU_FUSE_RESOLVES").is_some_and(|v| v == "1")
    })
}

/// The draw call itself.
#[derive(Clone)]
struct Call {
    indexed: Option<(Src, w::IndexFormat)>,
    range: std::ops::Range<u32>,
    base: i32,
    instances: std::ops::Range<u32>,
}

struct DrawCmd {
    pipeline: Arc<w::RenderPipeline>,
    linked: Arc<Linked>,
    targets: Targets,
    binds: [BindSpec; 2],
    vertex: Vec<(u32, Src)>,
    call: Call,
    viewport: [f32; 6],
    scissor: [u32; 4],
    blend_constant: [f32; 4],
    stencil_ref: u32,
}

/// A copy's end: a texture subresource and where in it.
struct TexAt {
    texture: w::Texture,
    mip: u32,
    origin: w::Origin3d,
    aspect: w::TextureAspect,
}

/// What the calls describe, in order.
enum Cmd {
    Draw(Box<DrawCmd>),
    ClearColor {
        view: Arc<w::TextureView>,
        color: w::Color,
        /// The view's format.
        format: w::TextureFormat,
    },
    ClearDepth {
        view: Arc<w::TextureView>,
        depth: Option<f32>,
        stencil: Option<u32>,
        has_depth: bool,
        has_stencil: bool,
    },
    UploadBuffer {
        at: u64,
        dst: w::Buffer,
        offset: u64,
        size: u64,
    },
    UploadTexture {
        at: u64,
        bytes_per_row: u32,
        rows: u32,
        dst: TexAt,
        extent: w::Extent3d,
    },
    CopyBuffer {
        src: w::Buffer,
        src_offset: u64,
        dst: w::Buffer,
        dst_offset: u64,
        size: u64,
    },
    CopyTexture {
        src: TexAt,
        dst: TexAt,
        extent: w::Extent3d,
    },
    Resolve {
        src: Arc<w::TextureView>,
        dst: Arc<w::TextureView>,
        /// The format of the views.
        format: w::TextureFormat,
        /// The game's arguments (destination, subresource, source,
        /// subresource, format).
        args: [u32; 5],
    },
    DepthToFloat {
        src: Arc<w::TextureView>,
        dst: Arc<w::TextureView>,
        multisampled: bool,
    },
    /// `GenerateMips`: levels `base..base + count` of every layer, each
    /// drawn from the one above it (a linear tap on the 2 x 2 box).
    GenMips {
        texture: w::Texture,
        format: w::TextureFormat,
        base: u32,
        count: u32,
        base_layer: u32,
        layers: u32,
    },
}

/// One test at a time may hold a GPU device ([`serial::take`]).
///
/// The Vulkan loader takes a process-wide lock inside `vkCreateInstance`,
/// and the implicit overlay layers some machines load (RTSS, Overwolf, OBS)
/// wait on events with that lock held while another
/// thread inside `vkCreateSwapchainKHR` waits on the lock: tests that make
/// instances and swap chains on separate threads (libtest's default)
/// stopped for good, with `vulkan-1.dll` and `RTSSVkLayer64.dll` on every
/// stack and none of this crate's locks held. The game makes one instance
/// on one thread, so only the tests need the order.
#[cfg(test)]
mod serial {
    use std::sync::{Condvar, Mutex, PoisonError};

    static BUSY: Mutex<bool> = Mutex::new(false);
    static FREE: Condvar = Condvar::new();

    /// The turn: held by a [`Wgpu`](super::Wgpu) until it drops.
    #[derive(Debug)]
    pub(super) struct Turn;

    /// Waits for the turn (a test that panicked gives it back).
    pub(super) fn take() -> Turn {
        let mut busy = BUSY.lock().unwrap_or_else(PoisonError::into_inner);
        while *busy {
            busy = FREE.wait(busy).unwrap_or_else(PoisonError::into_inner);
        }
        *busy = true;
        Turn
    }

    impl Drop for Turn {
        fn drop(&mut self) {
            *BUSY.lock().unwrap_or_else(PoisonError::into_inner) = false;
            FREE.notify_one();
        }
    }
}

/// Where a traced draw reads vertices or indices ([`Ev`]).
#[cfg(test)]
#[derive(Debug, Clone, PartialEq)]
enum At {
    Arena(u64),
    Buffer(w::Buffer, u64),
}

#[cfg(test)]
impl At {
    fn of(src: &Src) -> Self {
        match src {
            Src::Arena(at) => Self::Arena(*at),
            Src::Buffer(b, off) => Self::Buffer(b.clone(), *off),
        }
    }
}

/// What [`Wgpu::flush`] encodes, in order, for the tests ([`Wgpu::trace`]):
/// the passes, the calls made on a draw pass, and before each draw what
/// the draw needs set (`Want`, from the recorded command alone).
#[cfg(test)]
#[derive(Debug, Clone)]
enum Ev {
    /// A draw pass begins: the colour views' serials (0: none) and the
    /// depth view's.
    Begin(Vec<u64>, u64),
    /// The open draw pass ends.
    End,
    /// A command outside the draw passes (a clear, a copy, an upload, a
    /// resolve, a depth copy).
    Other(&'static str),
    Pipeline(Arc<w::RenderPipeline>),
    BindGroup(u32, Arc<w::BindGroup>, Vec<u32>),
    Viewport([f32; 6]),
    Scissor([u32; 4]),
    BlendConstant([f32; 4]),
    StencilReference(u32),
    Vertex(u32, At),
    Index(At, w::IndexFormat),
    /// The state the next draw needs.
    Want(Box<Want>),
    /// `draw` (no base vertex) or `draw_indexed`.
    Draw(std::ops::Range<u32>, Option<i32>, std::ops::Range<u32>),
}

/// The state a draw needs set on its pass.
#[cfg(test)]
#[derive(Debug, Clone)]
struct Want {
    pipeline: Arc<w::RenderPipeline>,
    groups: [(Arc<w::BindGroup>, Vec<u32>); 2],
    viewport: [f32; 6],
    scissor: [u32; 4],
    blend_constant: [f32; 4],
    stencil_ref: u32,
    vertex: Vec<(u32, At)>,
    index: Option<(At, w::IndexFormat)>,
}

/// Notes an [`Ev`] when a test asked for the trace.
macro_rules! ev {
    ($self:ident, $e:expr) => {
        #[cfg(test)]
        if let Some(t) = $self.trace.as_mut() {
            t.push($e);
        }
    };
}

/// The bytes buffer `id` has from `from`, at most `len` of them (fewer
/// past its end, where a reader sees zeros); `None` for no buffer, or one
/// without a copy on the CPU.
fn shadow(objects: &IdMap<u32, Obj>, id: u32, from: usize, len: usize) -> Option<&[u8]> {
    let Some(Obj::Buf(b)) = objects.get(&id) else {
        return None;
    };
    let s = b.shadow.as_ref()?;
    s.get(from.min(s.len())..(from + len).min(s.len()))
}

/// The hasher of the maps keyed by the layer's own numbers (object ids,
/// serials, hashes): a rotate, an exclusive or and a multiply a word,
/// where the standard one's `SipHash` showed in the render thread's
/// profile. The keys are the game's handles and counters, not input to
/// defend against.
#[derive(Default, Clone, Copy)]
struct IdHasher(u64);

impl IdHasher {
    fn word(&mut self, x: u64) {
        self.0 = (self.0.rotate_left(5) ^ x).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

impl std::hash::Hasher for IdHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.word(u64::from(b));
        }
    }

    fn write_u8(&mut self, x: u8) {
        self.word(u64::from(x));
    }

    fn write_u32(&mut self, x: u32) {
        self.word(u64::from(x));
    }

    fn write_u64(&mut self, x: u64) {
        self.word(x);
    }

    fn write_usize(&mut self, x: usize) {
        self.word(x as u64);
    }
}

/// A map keyed by the layer's own numbers ([`IdHasher`]).
type IdMap<K, V> = HashMap<K, V, std::hash::BuildHasherDefault<IdHasher>>;

/// A persistent arena buffer, written in full before each submission.
struct Arena {
    buffer: Option<w::Buffer>,
    serial: u64,
    usage: w::BufferUsages,
    data: Vec<u8>,
}

impl Arena {
    fn new(usage: w::BufferUsages) -> Self {
        Self {
            buffer: None,
            serial: 0,
            usage: usage | w::BufferUsages::COPY_DST,
            data: Vec::new(),
        }
    }

    /// Appends `bytes` at the next multiple of `align` (padded with zeros
    /// to `size`), returning the offset.
    fn put(&mut self, bytes: &[u8], align: usize, size: usize) -> u64 {
        let at = self.data.len().next_multiple_of(align.max(1));
        self.data.resize(at, 0);
        self.data
            .extend_from_slice(&bytes[..bytes.len().min(size.max(bytes.len()))]);
        self.data.resize(at + size.max(bytes.len()), 0);
        at as u64
    }

    /// Makes the buffer big enough and writes the data; `serials` hands
    /// out a new serial when the buffer is replaced.
    fn upload(&mut self, device: &w::Device, queue: &w::Queue, serials: &mut u64) {
        if self.data.is_empty() {
            return;
        }
        self.data.resize(self.data.len().next_multiple_of(4), 0);
        let need = self.data.len() as u64;
        if self.buffer.as_ref().is_none_or(|b| b.size() < need) {
            let size = need.next_power_of_two().max(1 << 16);
            self.buffer = Some(device.create_buffer(&w::BufferDescriptor {
                label: Some("ffx arena"),
                size,
                usage: self.usage,
                mapped_at_creation: false,
            }));
            *serials += 1;
            self.serial = *serials;
        }
        if let Some(b) = &self.buffer {
            queue.write_buffer(b, 0, &self.data);
        }
        self.data.clear();
    }
}

/// The device and what belongs to it.
struct Dev {
    /// The `OpenXR` session (`crate::xr`; dropped before the device).
    #[cfg(feature = "xr")]
    xr: Option<xr::Xr>,
    adapter: w::Adapter,
    device: w::Device,
    queue: w::Queue,
    surface: Option<w::Surface<'static>>,
    config: Option<w::SurfaceConfiguration>,
    /// The surface's state beside it ([`present`]).
    present: present::State,
    blit: Option<(
        w::TextureFormat,
        w::RenderPipeline,
        w::BindGroupLayout,
        w::Sampler,
    )>,
    info: String,
    /// The driver's pipeline cache (Vulkan; [`warm`]).
    pipeline_cache: Option<Arc<w::PipelineCache>>,
}

/// The wgpu back end.
pub struct Wgpu {
    window: Option<Arc<dyn GfxWindow>>,
    run: Weak<Shared>,
    dev: Option<Dev>,
    objects: IdMap<u32, Obj>,
    bound: Bound,
    cmds: Vec<Cmd>,
    uniform: Arena,
    geometry: Arena,
    upload: Arena,
    /// Uniform windows already in this flush's arena: (buffer, version,
    /// first, count, size) → offset.
    uniform_memo: IdMap<(u32, u64, u32, u32, u64), u64>,
    epoch: u64,
    serials: u64,
    /// Interned state and layout descriptions → key (from 1).
    intern: HashMap<(u8, Vec<u8>), u32>,
    linked: IdMap<(u64, u64, [u32; 2]), Option<Arc<Linked>>>,
    pipelines: HashMap<PipelineKey, Option<Arc<w::RenderPipeline>>>,
    /// First uses counted, the disk caches and the warm-up worker.
    stats: warm::PipeStats,
    warm: Option<warm::Warm>,
    /// The folder of the disk caches, when not the user's cache folder
    /// (the tests').
    cache_dir: Option<std::path::PathBuf>,
    /// Whether the warm-up worker runs, when not as `FFX_HOST_WARMUP` says
    /// (the tests').
    warmup: Option<bool>,
    samplers: IdMap<(u32, bool), (Arc<w::Sampler>, u64)>,
    dummies: HashMap<(u8, u8), (Arc<w::TextureView>, u64)>,
    bind_groups: HashMap<BindKey, Arc<w::BindGroup>>,
    /// View serial -> the keys of `bind_groups` that name it (some may be
    /// gone already), so a release drops its groups.
    bind_index: HashMap<u64, Vec<BindKey>>,
    /// Keys in `bind_index`.
    bind_index_len: usize,
    /// The key of the pipeline being looked up ([`Wgpu::pipeline`]).
    pipeline_key: PipelineKey,
    /// The key of the group being looked up ([`Wgpu::bind_group`]).
    bind_key: BindKey,
    /// Float copies of depth textures read as float textures: texture
    /// serial → (copy, view, serial, stale).
    depth_copies: IdMap<u64, (w::Texture, Arc<w::TextureView>, u64, bool)>,
    depth_to_float: HashMap<bool, (w::RenderPipeline, w::BindGroupLayout)>,
    /// The `GenerateMips` pass per target format.
    mips_pipes: HashMap<w::TextureFormat, (w::RenderPipeline, w::BindGroupLayout, w::Sampler)>,
    back_buffer: u32,
    back: Option<w::Texture>,
    /// The game's swap chain description.
    swap_desc: [u32; 15],
    sync: u32,
    queries: HashMap<u32, u32>,
    clock: u64,
    in_flight: VecDeque<w::SubmissionIndex>,
    /// Problems, counted (for the report: [`Wgpu::problems`]).
    failures: BTreeMap<String, usize>,
    errors: Arc<Mutex<Vec<String>>>,
    /// What the flushes encode, when a test asks ([`Ev`]).
    #[cfg(test)]
    trace: Option<Vec<Ev>>,
    /// The test's turn at the GPU; last, so the device goes first.
    #[cfg(test)]
    _turn: serial::Turn,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Hash)]
struct BindKey {
    linked: u64,
    group: u8,
    views: Vec<u64>,
    samplers: Vec<u64>,
    arena: u64,
}

impl Wgpu {
    /// A back end that draws onto `window` (a platform's), or offscreen
    /// with none. The device is made at the game's
    /// `D3D11CreateDevice(AndSwapChain)`.
    #[must_use]
    pub fn new(window: Option<Arc<dyn GfxWindow>>) -> Self {
        Self {
            window,
            run: Weak::new(),
            dev: None,
            objects: IdMap::default(),
            bound: Bound::default(),
            cmds: Vec::new(),
            uniform: Arena::new(w::BufferUsages::UNIFORM),
            geometry: Arena::new(w::BufferUsages::VERTEX | w::BufferUsages::INDEX),
            upload: Arena::new(w::BufferUsages::COPY_SRC),
            uniform_memo: IdMap::default(),
            epoch: 1,
            serials: 0,
            intern: HashMap::new(),
            linked: IdMap::default(),
            pipelines: HashMap::new(),
            stats: warm::PipeStats::default(),
            warm: None,
            cache_dir: None,
            warmup: None,
            samplers: IdMap::default(),
            dummies: HashMap::new(),
            bind_groups: HashMap::new(),
            bind_index: HashMap::new(),
            bind_index_len: 0,
            pipeline_key: PipelineKey::default(),
            bind_key: BindKey::default(),
            depth_copies: IdMap::default(),
            depth_to_float: HashMap::new(),
            mips_pipes: HashMap::new(),
            back_buffer: 0,
            back: None,
            swap_desc: [0; 15],
            sync: 1,
            queries: HashMap::new(),
            clock: 0,
            in_flight: VecDeque::new(),
            failures: BTreeMap::new(),
            errors: Arc::new(Mutex::new(Vec::new())),
            #[cfg(test)]
            trace: None,
            #[cfg(test)]
            _turn: serial::take(),
        }
    }

    /// The adapter and API in use (empty before the device).
    #[must_use]
    pub fn adapter(&self) -> &str {
        self.dev.as_ref().map_or("", |d| d.info.as_str())
    }

    /// What didn't draw as Direct3D 11 would, with counts: failed
    /// translations and pipelines, unsupported calls, GPU errors.
    #[must_use]
    pub fn problems(&self) -> Vec<(String, usize)> {
        let mut v: Vec<_> = self.failures.iter().map(|(k, n)| (k.clone(), *n)).collect();
        if let Ok(e) = self.errors.lock() {
            v.extend(e.iter().map(|e| (format!("GPU: {e}"), 1)));
        }
        v
    }

    fn fail(&mut self, what: impl Into<String>) {
        let what = what.into();
        let n = self.failures.entry(what.clone()).or_default();
        if *n == 0 {
            crate::log::note(&format!("gfx wgpu: {what}"));
        }
        *n += 1;
    }

    fn serial(&mut self) -> u64 {
        self.serials += 1;
        self.serials
    }

    fn intern(&mut self, kind: u8, desc: &[u8]) -> u32 {
        let next = self.intern.len() as u32 + 1;
        *self.intern.entry((kind, desc.to_vec())).or_insert(next)
    }

    /// The fixed logical client size, when this back end's surface belongs
    /// to the windowed swap chain that opted in.
    fn fixed_client_size(&self) -> Option<(u32, u32)> {
        self.window.as_ref()?;
        let hwnd = self.swap_desc[11];
        (hwnd != 0)
            .then(|| crate::window::fixed_client_size(hwnd))
            .flatten()
    }

    /// Makes the device (and the surface on the platform's window).
    fn open(&mut self, desc: &SwapChainDesc) -> Result<(), String> {
        let backends = present::backends();
        let mut idesc = w::InstanceDescriptor {
            backends,
            ..w::InstanceDescriptor::new_without_display_handle()
        };
        if let Some(win) = &self.window {
            idesc = idesc.with_display_handle(Box::new(Handle(win.clone())));
        }
        // VR: the OpenXR runtime makes the Vulkan instance and device
        // (`xr::open`); without a runtime or a headset, the desktop
        let opened = crate::xr::requested().and_then(open_xr);
        let instance = match &opened {
            Some(o) => o.instance.clone(),
            None => w::Instance::new(idesc),
        };
        let surface = match &self.window {
            Some(win) => match present::create_surface(&instance, win) {
                Ok(s) => Some(s),
                Err(e) => {
                    self.fail(format!("no surface on the window: {e}; offscreen"));
                    None
                }
            },
            None => None,
        };
        let wanted_name = std::env::var("FFX_HOST_WGPU_ADAPTER").unwrap_or_default();
        let adapter = if let Some(o) = &opened {
            o.adapter.clone()
        } else if wanted_name.is_empty() {
            pollster::block_on(instance.request_adapter(&w::RequestAdapterOptions {
                power_preference: w::PowerPreference::HighPerformance,
                force_fallback_adapter: false,
                compatible_surface: surface.as_ref(),
                apply_limit_buckets: false,
            }))
            .map_err(|e| format!("no GPU adapter: {e}"))?
        } else {
            // by name, and able to show on the window when there is one
            let mut all = pollster::block_on(instance.enumerate_adapters(backends));
            let listed: Vec<(String, bool)> = all
                .iter()
                .map(|a| {
                    let shows = surface.as_ref().is_none_or(|s| a.is_surface_supported(s));
                    (a.get_info().name, shows)
                })
                .collect();
            all.swap_remove(present::pick_adapter(&wanted_name, &listed)?)
        };
        let ai = adapter.get_info();
        let features =
            adapter.features() & wanted_features(pipecache::enabled(self.cache_dir.is_some()));
        for (f, what) in [
            (w::Features::TEXTURE_COMPRESSION_BC, "BC textures"),
            (
                w::Features::FLOAT32_FILTERABLE,
                "filtering 32-bit float textures",
            ),
        ] {
            if !features.contains(f) {
                self.fail(format!("the adapter lacks {what}"));
            }
        }
        let (device, queue, xr) = match opened {
            Some(o) => {
                crate::xr::set_status(crate::xr::Status::Idle, "waiting for the headset");
                (o.device, o.queue, Some(o.xr))
            }
            None => {
                let (device, queue) =
                    pollster::block_on(adapter.request_device(&w::DeviceDescriptor {
                        label: Some("ffx-rust"),
                        required_features: features,
                        required_limits: adapter.limits(),
                        ..Default::default()
                    }))
                    .map_err(|e| format!("no GPU device: {e}"))?;
                (device, queue, None)
            }
        };
        let errors = self.errors.clone();
        device.on_uncaptured_error(Arc::new(move |e: w::Error| {
            if let Ok(mut v) = errors.lock()
                && v.len() < 64
            {
                let line = e.to_string();
                crate::log::note(&format!("gfx wgpu: GPU error: {line}"));
                v.push(line);
            }
        }));
        let info = format!("{} ({:?}, {})", ai.name, ai.backend, ai.driver);
        crate::log::note(&format!(
            "gfx wgpu: {info}; swap chain {}x{} format {}",
            desc.width(),
            desc.height(),
            desc.format()
        ));
        #[cfg(not(feature = "xr"))]
        let _ = xr;
        let mut present = present::State::new(instance, &device);
        present.aspect_fit |= self.window.is_some()
            && desc.window() != 0
            && crate::window::fixed_client_size(desc.window()).is_some();
        self.dev = Some(Dev {
            #[cfg(feature = "xr")]
            xr,
            present,
            adapter,
            device,
            queue,
            surface,
            config: None,
            blit: None,
            info,
            pipeline_cache: None,
        });
        self.open_caches(&ai);
        self.swap_desc = desc.0;
        Ok(())
    }

    fn device(&self) -> Option<&w::Device> {
        self.dev.as_ref().map(|d| &d.device)
    }

    fn format_supports(&self, format: w::TextureFormat, samples: u32) -> (bool, bool) {
        let Some(d) = &self.dev else {
            return (false, false);
        };
        let f = d.adapter.get_texture_format_features(format);
        (
            f.allowed_usages
                .contains(w::TextureUsages::RENDER_ATTACHMENT),
            samples <= 1 || f.flags.sample_count_supported(samples),
        )
    }

    // ---- objects -------------------------------------------------------

    fn make_buffer(&mut self, id: u32, desc: [u32; 6], init: Option<&[u8]>) -> u32 {
        let Some(device) = self.device().cloned() else {
            return E_FAIL;
        };
        let size = u64::from(desc[0].max(4)).next_multiple_of(4);
        let constant = desc[2] & 0x4 != 0;
        let buffer = (!constant).then(|| {
            device.create_buffer(&w::BufferDescriptor {
                label: None,
                size,
                usage: w::BufferUsages::VERTEX
                    | w::BufferUsages::INDEX
                    | w::BufferUsages::COPY_DST
                    | w::BufferUsages::COPY_SRC,
                mapped_at_creation: false,
            })
        });
        // immutable vertex data is the one kind never written or read back
        let keep = !(desc[1] == 1 && desc[2] & 0x2 == 0 && !constant);
        let mut shadow = keep.then(|| vec![0u8; desc[0] as usize]);
        if let Some(data) = init {
            if let Some(s) = shadow.as_mut() {
                let n = data.len().min(s.len());
                s[..n].copy_from_slice(&data[..n]);
            }
            if let (Some(b), Some(q)) = (&buffer, self.dev.as_ref().map(|d| &d.queue)) {
                let mut padded = data[..data.len().min(size as usize)].to_vec();
                padded.resize(padded.len().next_multiple_of(4), 0);
                q.write_buffer(b, 0, &padded);
            }
        }
        self.objects.insert(
            id,
            Obj::Buf(Buf {
                buffer,
                desc,
                shadow,
                version: 0,
                epoch: 0,
            }),
        );
        S_OK
    }

    fn make_texture(
        &mut self,
        id: u32,
        dims: u8,
        words: &[u32],
        init: &[(u32, u32, Vec<u8>)],
    ) -> u32 {
        let Some(device) = self.device().cloned() else {
            return E_FAIL;
        };
        let Some(d) = TexDesc::new(dims, words) else {
            return E_INVALIDARG;
        };
        let depth = d.bind & 0x40 != 0;
        let format = match formats::texture_format(d.format, depth) {
            Some(f) => f,
            None => {
                self.fail(format!("texture format {} (drawn as RGBA8)", d.format));
                w::TextureFormat::Rgba8Unorm
            }
        };
        // FFX_HOST_WGPU_DEPTH32=1: 32-bit float depth for D24S8 (to measure
        // what the depth format changes)
        let format = if format == w::TextureFormat::Depth24PlusStencil8
            && std::env::var("FFX_HOST_WGPU_DEPTH32").is_ok_and(|v| v == "1")
            && device
                .features()
                .contains(w::Features::DEPTH32FLOAT_STENCIL8)
        {
            w::TextureFormat::Depth32FloatStencil8
        } else {
            format
        };
        if format.is_compressed()
            && !device
                .features()
                .contains(w::Features::TEXTURE_COMPRESSION_BC)
        {
            self.fail(format!("BC texture format {} without BC support", d.format));
        }
        let (renderable, mut samples_ok) = self.format_supports(format, d.samples);
        let mut samples = d.samples;
        if !samples_ok {
            self.fail(format!("{samples} samples of {format:?}: 4 instead"));
            samples = 4;
            samples_ok = self.format_supports(format, 4).1;
            if !samples_ok {
                samples = 1;
            }
        }
        let (_, bw) = formats::block(format);
        let size = w::Extent3d {
            width: d.width.next_multiple_of(bw),
            height: d.height.next_multiple_of(bw),
            depth_or_array_layers: if dims == 2 && d.cube() {
                d.layers.max(6)
            } else {
                d.layers
            },
        };
        let mut usage = w::TextureUsages::TEXTURE_BINDING
            | w::TextureUsages::COPY_DST
            | w::TextureUsages::COPY_SRC;
        if (renderable && !format.is_compressed()) || samples > 1 {
            usage |= w::TextureUsages::RENDER_ATTACHMENT;
        }
        let view_formats: Vec<w::TextureFormat> =
            [format.add_srgb_suffix(), format.remove_srgb_suffix()]
                .into_iter()
                .filter(|f| *f != format)
                .collect();
        let mips = if samples > 1 || dims == 1 { 1 } else { d.mips };
        let texture = device.create_texture(&w::TextureDescriptor {
            label: None,
            size,
            mip_level_count: mips,
            sample_count: samples,
            dimension: match dims {
                1 => w::TextureDimension::D1,
                3 => w::TextureDimension::D3,
                _ => w::TextureDimension::D2,
            },
            format,
            usage,
            view_formats: &view_formats,
        });
        let mut d = d;
        d.mips = mips;
        d.samples = samples;
        if samples == 1 && !format.is_depth_stencil_format() {
            for (i, (row, slice, data)) in init.iter().enumerate() {
                let i = i as u32;
                let (mip, layer) = if dims == 3 {
                    (i, 0)
                } else {
                    (i % mips, i / mips)
                };
                if mip >= mips {
                    continue;
                }
                self.write_texture_direct(
                    &texture, format, &d, mip, layer, None, data, *row, *slice,
                );
            }
        }
        let serial = self.serial();
        self.objects.insert(
            id,
            Obj::Tex(Tex {
                texture,
                desc: d,
                format,
                serial,
                epoch: 0,
            }),
        );
        S_OK
    }

    /// The region `bx` (or the whole subresource) of `(mip, layer)`:
    /// origin and extent in texels, the physical extent for compressed
    /// formats, and the rows of blocks.
    fn region(
        format: w::TextureFormat,
        d: &TexDesc,
        mip: u32,
        layer: u32,
        bx: Option<[u32; 6]>,
    ) -> (w::Origin3d, w::Extent3d, u32) {
        let (_, bw) = formats::block(format);
        let (mw, mh) = d.mip_size(mip);
        let md = if d.dims == 3 {
            (d.layers >> mip).max(1)
        } else {
            1
        };
        let (x0, y0, z0, x1, y1, z1) = match bx {
            Some(b) => (b[0], b[1], b[2], b[3].min(mw), b[4].min(mh), b[5].min(md)),
            None => (0, 0, 0, mw, mh, md),
        };
        let pw = mw.next_multiple_of(bw);
        let ph = mh.next_multiple_of(bw);
        let ex = (x1.saturating_sub(x0))
            .next_multiple_of(bw)
            .min(pw.saturating_sub(x0));
        let ey = (y1.saturating_sub(y0))
            .next_multiple_of(bw)
            .min(ph.saturating_sub(y0));
        let origin = w::Origin3d {
            x: x0,
            y: y0,
            z: if d.dims == 3 { z0 } else { layer },
        };
        let extent = w::Extent3d {
            width: ex,
            height: ey,
            depth_or_array_layers: if d.dims == 3 {
                z1.saturating_sub(z0).max(1)
            } else {
                1
            },
        };
        (origin, extent, ey / bw)
    }

    #[allow(clippy::too_many_arguments)] // the write's own
    fn write_texture_direct(
        &mut self,
        texture: &w::Texture,
        format: w::TextureFormat,
        d: &TexDesc,
        mip: u32,
        layer: u32,
        bx: Option<[u32; 6]>,
        data: &[u8],
        row: u32,
        slice: u32,
    ) {
        let (bytes, bw) = formats::block(format);
        let (origin, extent, rows) = Self::region(format, d, mip, layer, bx);
        let need_row = (extent.width / bw) * bytes;
        if extent.width == 0 || rows == 0 {
            return;
        }
        let row = if row == 0 { need_row } else { row };
        let depth = extent.depth_or_array_layers;
        let slice = if slice == 0 { row * rows } else { slice };
        let need = u64::from(slice) * u64::from(depth - 1)
            + u64::from(row) * u64::from(rows - 1)
            + u64::from(need_row);
        if row < need_row || (data.len() as u64) < need {
            self.fail(format!(
                "texture write short: {} of {need} bytes",
                data.len()
            ));
            return;
        }
        let Some(dev) = &self.dev else {
            return;
        };
        dev.queue.write_texture(
            w::TexelCopyTextureInfo {
                texture,
                mip_level: mip,
                origin,
                aspect: w::TextureAspect::All,
            },
            data,
            w::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: Some(slice / row.max(1)),
            },
            extent,
        );
    }

    fn make_view(&mut self, id: u32, class: usize, resource: u32, desc: Option<&[u8]>) -> u32 {
        use w::TextureViewDimension as V;
        let Some(Obj::Tex(t)) = self.objects.get(&resource).map(|o| match o {
            Obj::Tex(t) => Obj::Tex(Tex {
                texture: t.texture.clone(),
                desc: t.desc,
                format: t.format,
                serial: t.serial,
                epoch: t.epoch,
            }),
            _ => Obj::Other,
        }) else {
            // a buffer's view (not used by the game's draws), an unknown
            // resource
            if matches!(self.objects.get(&resource), Some(Obj::Buf(_))) {
                self.objects.insert(id, Obj::Other);
                return S_OK;
            }
            return E_INVALIDARG;
        };
        let words: Vec<u32> = desc
            .unwrap_or(&[])
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect();
        let g = |i: usize| words.get(i).copied().unwrap_or(0);
        let d = t.desc;
        let ds = t.format.is_depth_stencil_format();
        let has_stencil = t.format.has_stencil_aspect();
        let has_depth = t.format.has_depth_aspect();
        let view_format = if desc.is_some() && !ds {
            formats::texture_format(g(0), false)
                .filter(|f| f.remove_srgb_suffix() == t.format.remove_srgb_suffix())
                .unwrap_or(t.format)
        } else {
            t.format
        };
        let all_layers = if d.dims == 3 {
            1
        } else {
            t.texture.depth_or_array_layers()
        };
        let mips = t.texture.mip_level_count();
        let ms = t.texture.sample_count() > 1;
        let (dimension, base_mip, mip_count, base_layer, layers, aspect) = match class {
            class::SRV => {
                let aspect = if ds {
                    // R24_UNORM_X8 / R32_FLOAT_X8X24: depth; X24_G8 /
                    // X32_G8X24: stencil
                    if matches!(g(0), 47 | 22) && desc.is_some() && has_stencil {
                        w::TextureAspect::StencilOnly
                    } else if has_depth && has_stencil {
                        w::TextureAspect::DepthOnly
                    } else {
                        w::TextureAspect::All
                    }
                } else {
                    w::TextureAspect::All
                };
                let mip_range = |most: u32, count: u32| {
                    let base = most.min(mips - 1);
                    let n = if count == u32::MAX || count == 0 {
                        mips - base
                    } else {
                        count.min(mips - base)
                    };
                    (base, n.max(1))
                };
                if desc.is_none() {
                    let dim = match d.dims {
                        1 => V::D1,
                        3 => V::D3,
                        _ if d.cube() => V::Cube,
                        _ if all_layers > 1 => V::D2Array,
                        _ => V::D2,
                    };
                    (
                        dim,
                        0,
                        mips,
                        0,
                        if dim == V::D3 || dim == V::D1 {
                            1
                        } else {
                            all_layers
                        },
                        aspect,
                    )
                } else {
                    match g(1) {
                        2 => {
                            let (b, n) = mip_range(g(2), g(3));
                            (V::D1, b, n, 0, 1, aspect)
                        }
                        4 => {
                            let (b, n) = mip_range(g(2), g(3));
                            (V::D2, b, n, 0, 1, aspect)
                        }
                        3 | 5 => {
                            let (b, n) = mip_range(g(2), g(3));
                            let first = g(4).min(all_layers - 1);
                            (
                                V::D2Array,
                                b,
                                n,
                                first,
                                g(5).clamp(1, all_layers - first),
                                aspect,
                            )
                        }
                        6 => (V::D2, 0, 1, 0, 1, aspect),
                        7 => {
                            let first = g(2).min(all_layers - 1);
                            (
                                V::D2Array,
                                0,
                                1,
                                first,
                                g(3).clamp(1, all_layers - first),
                                aspect,
                            )
                        }
                        8 => {
                            let (b, n) = mip_range(g(2), g(3));
                            (V::D3, b, n, 0, 1, aspect)
                        }
                        9 => {
                            let (b, n) = mip_range(g(2), g(3));
                            (V::Cube, b, n, 0, 6, aspect)
                        }
                        10 => {
                            let (b, n) = mip_range(g(2), g(3));
                            let first = g(4).min(all_layers - 1);
                            (
                                V::CubeArray,
                                b,
                                n,
                                first,
                                (g(5).max(1) * 6).min(all_layers - first),
                                aspect,
                            )
                        }
                        _ => {
                            self.objects.insert(id, Obj::Other);
                            return S_OK;
                        }
                    }
                }
            }
            class::RTV | class::DSV => {
                let rtv = class == class::RTV;
                // (dimension code, mip, first layer)
                let (dim, mip, layer) = match (rtv, g(1)) {
                    (_, _) if desc.is_none() => (2, 0, 0),
                    (true, 4) | (false, 3) => (2, g(2), 0),
                    (true, 5) | (false, 4) => (2, g(2), g(3)),
                    (true, 6) | (false, 5) => (2, 0, 0),
                    (true, 7) | (false, 6) => (2, 0, g(2)),
                    (true, 8) => (3, g(2), g(3)),
                    (true, 2 | 3) | (false, 1 | 2) => (
                        2,
                        g(2),
                        if g(1) == 3 || (!rtv && g(1) == 2) {
                            g(3)
                        } else {
                            0
                        },
                    ),
                    _ => (2, 0, 0),
                };
                let mip = mip.min(mips - 1);
                if dim == 3 {
                    self.fail("render target view of a 3D texture slice");
                }
                (
                    if d.dims == 1 { V::D1 } else { V::D2 },
                    mip,
                    1,
                    layer.min(all_layers - 1),
                    1,
                    w::TextureAspect::All,
                )
            }
            _ => {
                self.objects.insert(id, Obj::Other);
                return S_OK;
            }
        };
        let dimension = if ms { V::D2 } else { dimension };
        let view = t.texture.create_view(&w::TextureViewDescriptor {
            label: None,
            // a depth-stencil view's format follows its aspect
            format: (!ds).then_some(view_format),
            dimension: Some(dimension),
            usage: None,
            aspect,
            base_mip_level: base_mip,
            mip_level_count: Some(mip_count),
            base_array_layer: base_layer,
            array_layer_count: Some(layers),
        });
        let (texture, tex_serial, samples, size) = (
            t.texture.clone(),
            t.serial,
            t.texture.sample_count(),
            d.mip_size(base_mip),
        );
        let serial = self.serial();
        self.objects.insert(
            id,
            Obj::View(ViewObj {
                class,
                view: Arc::new(view),
                serial,
                texture,
                tex_serial,
                tex_id: resource,
                format: view_format,
                samples,
                size,
                dimension,
                depth: ds && aspect != w::TextureAspect::StencilOnly && has_depth,
                stencil: aspect == w::TextureAspect::StencilOnly,
                base_mip,
                mip_count,
                base_layer,
                layers,
            }),
        );
        S_OK
    }

    // ---- resource writes ------------------------------------------------

    /// The game's bytes `data` at `offset` of buffer `id`.
    fn write_buffer(&mut self, id: u32, offset: u32, data: &[u8]) {
        let epoch = self.epoch;
        let Some(Obj::Buf(b)) = self.objects.get_mut(&id) else {
            return;
        };
        b.version += 1;
        let off = offset as usize;
        if let Some(s) = b.shadow.as_mut() {
            let end = (off + data.len()).min(s.len());
            if off < end {
                s[off..end].copy_from_slice(&data[..end - off]);
            }
        }
        // constant and dynamic buffers are read from the shadow
        if b.buffer.is_none() || b.dynamic() {
            return;
        }
        let Some(buffer) = b.buffer.clone() else {
            return;
        };
        // 4-byte aligned, from the shadow when there is one
        let start = off & !3;
        let size = buffer.size() as usize;
        let end = (off + data.len()).next_multiple_of(4).min(size);
        if start >= end {
            return;
        }
        let bytes: Vec<u8> = match &b.shadow {
            Some(s) => {
                let mut v = s[start.min(s.len())..end.min(s.len())].to_vec();
                v.resize(end - start, 0);
                v
            }
            None => {
                let mut v = vec![0u8; off - start];
                v.extend_from_slice(data);
                v.resize(end - start, 0);
                v
            }
        };
        if b.epoch == epoch {
            let at = self.upload.put(&bytes, 4, bytes.len());
            b.epoch = epoch;
            self.cmds.push(Cmd::UploadBuffer {
                at,
                dst: buffer,
                offset: start as u64,
                size: bytes.len() as u64,
            });
        } else if let Some(dev) = &self.dev {
            dev.queue.write_buffer(&buffer, start as u64, &bytes);
        }
    }

    /// The game's bytes for subresource `sub` of texture `id` (`bx`: a
    /// region).
    fn write_texture(
        &mut self,
        id: u32,
        sub: u32,
        bx: Option<[u32; 6]>,
        data: &[u8],
        row: u32,
        slice: u32,
    ) {
        let epoch = self.epoch;
        let Some(Obj::Tex(t)) = self.objects.get_mut(&id) else {
            return;
        };
        let (texture, format, d) = (t.texture.clone(), t.format, t.desc);
        if d.samples > 1 || format.is_depth_stencil_format() {
            self.fail("a write to a multisampled or depth texture");
            return;
        }
        let mips = d.mips;
        let (mip, layer) = if d.dims == 3 {
            (sub, 0)
        } else {
            (sub % mips, sub / mips)
        };
        if mip >= mips {
            return;
        }
        if t.epoch != epoch {
            self.write_texture_direct(&texture, format, &d, mip, layer, bx, data, row, slice);
            return;
        }
        // in the command list: rows restaged at a 256-byte pitch
        let (bytes, bw) = formats::block(format);
        let (origin, extent, rows) = Self::region(format, &d, mip, layer, bx);
        let need_row = (extent.width / bw) * bytes;
        let row = if row == 0 { need_row } else { row };
        let depth = extent.depth_or_array_layers;
        let slice = if slice == 0 { row * rows } else { slice };
        if extent.width == 0 || rows == 0 {
            return;
        }
        let pitch = need_row.next_multiple_of(w::COPY_BYTES_PER_ROW_ALIGNMENT);
        let mut staged = vec![0u8; (pitch * rows * depth) as usize];
        for z in 0..depth {
            for y in 0..rows {
                let from = (z * slice + y * row) as usize;
                let to = ((z * rows + y) * pitch) as usize;
                let Some(src) = data.get(from..from + need_row as usize) else {
                    self.fail("texture write short");
                    return;
                };
                staged[to..to + need_row as usize].copy_from_slice(src);
            }
        }
        let at = self.upload.put(&staged, 256, staged.len());
        self.cmds.push(Cmd::UploadTexture {
            at,
            bytes_per_row: pitch,
            rows,
            dst: TexAt {
                texture,
                mip,
                origin,
                aspect: w::TextureAspect::All,
            },
            extent,
        });
    }

    fn touch_buffer(&mut self, id: u32) {
        let epoch = self.epoch;
        if let Some(Obj::Buf(b)) = self.objects.get_mut(&id) {
            b.epoch = epoch;
        }
    }

    fn touch_texture(&mut self, id: u32) {
        let epoch = self.epoch;
        if let Some(Obj::Tex(t)) = self.objects.get_mut(&id) {
            t.epoch = epoch;
        }
    }

    /// Marks the texture behind a view (its [`ViewObj::tex_id`] and
    /// `tex_serial`) as used by the command list. A texture released
    /// since, or another one made under its handle, is not that texture:
    /// serials are never reused, and a texture stays under the handle it
    /// was made with.
    fn touch_view_texture(&mut self, id: u32, serial: u64) {
        let epoch = self.epoch;
        if let Some(Obj::Tex(t)) = self.objects.get_mut(&id)
            && t.serial == serial
        {
            t.epoch = epoch;
        }
    }

    // ---- GenerateMips ----------------------------------------------------

    /// `GenerateMips(view)`: fills the levels below the view's first from
    /// it, every layer, as the runtime does (a 2 x 2 box; here one linear
    /// tap at the centre of the four texels).
    fn generate_mips(&mut self, view: u32) {
        let Some(Obj::View(v)) = self.objects.get(&view) else {
            return;
        };
        let (texture, format, base, count) = (v.texture.clone(), v.format, v.base_mip, v.mip_count);
        let (base_layer, layers, tex_id, tex_serial) =
            (v.base_layer, v.layers, v.tex_id, v.tex_serial);
        if count < 2 {
            return;
        }
        if !texture
            .usage()
            .contains(w::TextureUsages::RENDER_ATTACHMENT)
            || texture.dimension() != w::TextureDimension::D2
            || texture.sample_count() != 1
            || texture.format().is_compressed()
        {
            self.fail("GenerateMips of a texture that is not a single-sampled 2D render target");
            return;
        }
        self.touch_view_texture(tex_id, tex_serial);
        self.cmds.push(Cmd::GenMips {
            texture,
            format,
            base,
            count,
            base_layer,
            layers,
        });
    }

    fn gen_mips_pipeline(
        &mut self,
        format: w::TextureFormat,
    ) -> Option<(w::RenderPipeline, w::BindGroupLayout, w::Sampler)> {
        if let Some(p) = self.mips_pipes.get(&format) {
            return Some(p.clone());
        }
        let device = self.device()?.clone();
        let (_, pipeline, bgl, sampler) = make_blit_to(&device, format, true);
        self.mips_pipes
            .insert(format, (pipeline.clone(), bgl.clone(), sampler.clone()));
        Some((pipeline, bgl, sampler))
    }

    // ---- copies ----------------------------------------------------------

    fn copy(&mut self, dst: u32, src: u32) {
        match (self.objects.get(&dst), self.objects.get(&src)) {
            (Some(Obj::Buf(d)), Some(Obj::Buf(s))) => {
                if let Some(ss) = s.shadow.clone()
                    && d.shadow.is_some()
                {
                    // the CPU copies follow (constant and dynamic buffers
                    // are read from them)
                    self.write_buffer(dst, 0, &ss);
                    return;
                }
                let (Some(db), Some(sb)) = (d.buffer.clone(), s.buffer.clone()) else {
                    return;
                };
                let size = db.size().min(sb.size());
                self.touch_buffer(dst);
                self.touch_buffer(src);
                self.cmds.push(Cmd::CopyBuffer {
                    src: sb,
                    src_offset: 0,
                    dst: db,
                    dst_offset: 0,
                    size,
                });
            }
            (Some(Obj::Tex(d)), Some(Obj::Tex(s))) => {
                if d.format.remove_srgb_suffix() != s.format.remove_srgb_suffix()
                    || d.desc.samples != s.desc.samples
                {
                    self.fail(format!("copy {:?} to {:?}", s.format, d.format));
                    return;
                }
                if d.format.is_depth_stencil_format() {
                    self.fail("a copy of a depth-stencil texture");
                    return;
                }
                let (dt, st, desc) = (d.texture.clone(), s.texture.clone(), d.desc);
                let mips = dt.mip_level_count().min(st.mip_level_count());
                let layers = dt.depth_or_array_layers().min(st.depth_or_array_layers());
                self.touch_texture(dst);
                self.touch_texture(src);
                for mip in 0..mips {
                    let ext = dt.size().mip_level_size(mip, dt.dimension());
                    let ext = w::Extent3d {
                        depth_or_array_layers: if desc.dims == 3 {
                            ext.depth_or_array_layers
                        } else {
                            layers
                        },
                        ..ext
                    };
                    self.cmds.push(Cmd::CopyTexture {
                        src: TexAt {
                            texture: st.clone(),
                            mip,
                            origin: w::Origin3d::ZERO,
                            aspect: w::TextureAspect::All,
                        },
                        dst: TexAt {
                            texture: dt.clone(),
                            mip,
                            origin: w::Origin3d::ZERO,
                            aspect: w::TextureAspect::All,
                        },
                        extent: ext,
                    });
                }
            }
            _ => {}
        }
    }

    fn copy_region(&mut self, a: [u32; 7], bx: Option<[u32; 6]>) {
        let [dst, dsub, x, y, z, src, ssub] = a;
        match (self.objects.get(&dst), self.objects.get(&src)) {
            (Some(Obj::Buf(d)), Some(Obj::Buf(s))) => {
                let (from, to) = bx.map_or((0, s.desc[0]), |b| (b[0], b[3]));
                let n = to.saturating_sub(from);
                if let Some(ss) = s.shadow.as_ref()
                    && d.shadow.is_some()
                {
                    let bytes =
                        ss[(from as usize).min(ss.len())..(to as usize).min(ss.len())].to_vec();
                    self.write_buffer(dst, x, &bytes);
                    return;
                }
                let (Some(db), Some(sb)) = (d.buffer.clone(), s.buffer.clone()) else {
                    return;
                };
                if from % 4 != 0 || x % 4 != 0 || n % 4 != 0 {
                    self.fail("an unaligned buffer region copy");
                    return;
                }
                self.touch_buffer(dst);
                self.touch_buffer(src);
                self.cmds.push(Cmd::CopyBuffer {
                    src: sb,
                    src_offset: u64::from(from),
                    dst: db,
                    dst_offset: u64::from(x),
                    size: u64::from(n),
                });
            }
            (Some(Obj::Tex(d)), Some(Obj::Tex(s))) => {
                if d.format.remove_srgb_suffix() != s.format.remove_srgb_suffix()
                    || d.format.is_depth_stencil_format()
                    || d.desc.samples > 1
                {
                    self.fail(format!("region copy {:?} to {:?}", s.format, d.format));
                    return;
                }
                let (sm, sl) = if s.desc.dims == 3 {
                    (ssub, 0)
                } else {
                    (ssub % s.desc.mips, ssub / s.desc.mips)
                };
                let (dm, dl) = if d.desc.dims == 3 {
                    (dsub, 0)
                } else {
                    (dsub % d.desc.mips, dsub / d.desc.mips)
                };
                let (sorigin, ext, _) = Self::region(s.format, &s.desc, sm, sl, bx);
                let (st, dt, ddesc, format) =
                    (s.texture.clone(), d.texture.clone(), d.desc, d.format);
                // clipped to the destination
                let (dw, dh) = ddesc.mip_size(dm);
                let (_, bw) = formats::block(format);
                let ext = w::Extent3d {
                    width: ext.width.min(dw.next_multiple_of(bw).saturating_sub(x)),
                    height: ext.height.min(dh.next_multiple_of(bw).saturating_sub(y)),
                    depth_or_array_layers: ext.depth_or_array_layers,
                };
                if ext.width == 0 || ext.height == 0 {
                    return;
                }
                self.touch_texture(dst);
                self.touch_texture(src);
                self.cmds.push(Cmd::CopyTexture {
                    src: TexAt {
                        texture: st,
                        mip: sm,
                        origin: sorigin,
                        aspect: w::TextureAspect::All,
                    },
                    dst: TexAt {
                        texture: dt,
                        mip: dm,
                        origin: w::Origin3d {
                            x,
                            y,
                            z: if ddesc.dims == 3 { z } else { dl },
                        },
                        aspect: w::TextureAspect::All,
                    },
                    extent: ext,
                });
            }
            _ => {}
        }
    }

    fn resolve(&mut self, a: [u32; 5]) {
        let (Some(Obj::Tex(d)), Some(Obj::Tex(s))) =
            (self.objects.get(&a[0]), self.objects.get(&a[2]))
        else {
            return;
        };
        if s.texture.sample_count() <= 1 || d.texture.sample_count() != 1 {
            self.fail("a resolve that isn't multisampled to single-sampled");
            return;
        }
        if d.format.remove_srgb_suffix() != s.format.remove_srgb_suffix()
            || !d
                .texture
                .usage()
                .contains(w::TextureUsages::RENDER_ATTACHMENT)
        {
            self.fail(format!("resolve {:?} to {:?}", s.format, d.format));
            return;
        }
        let dm = a[1] % d.desc.mips;
        let dl = a[1] / d.desc.mips;
        let view_format = formats::texture_format(a[4], false)
            .filter(|f| f.remove_srgb_suffix() == s.format.remove_srgb_suffix())
            .unwrap_or(s.format);
        let src = s.texture.create_view(&w::TextureViewDescriptor {
            format: Some(view_format),
            dimension: Some(w::TextureViewDimension::D2),
            base_array_layer: a[3],
            array_layer_count: Some(1),
            ..Default::default()
        });
        let dst = d.texture.create_view(&w::TextureViewDescriptor {
            format: Some(view_format),
            dimension: Some(w::TextureViewDimension::D2),
            base_mip_level: dm,
            mip_level_count: Some(1),
            base_array_layer: dl,
            array_layer_count: Some(1),
            ..Default::default()
        });
        self.touch_texture(a[0]);
        self.touch_texture(a[2]);
        // the same resolve again with nothing between: the game does that
        // (twice in a row, two or three times a frame), and the second
        // writes what the first did
        if fuse_resolves()
            && let Some(Cmd::Resolve {
                src: ps,
                dst: pd,
                args,
                ..
            }) = self.cmds.last()
            && *args == a
            && ps.texture() == src.texture()
            && pd.texture() == dst.texture()
        {
            return;
        }
        self.cmds.push(Cmd::Resolve {
            src: Arc::new(src),
            dst: Arc::new(dst),
            format: view_format,
            args: a,
        });
    }

    // ---- draws -----------------------------------------------------------

    fn state(&self, id: u32, kind: StateKind) -> Option<(&[u8], u32)> {
        match self.objects.get(&id) {
            Some(Obj::State(k, d, key)) if *k == kind => Some((d.as_slice(), *key)),
            _ => None,
        }
    }

    fn linked(&mut self, vs: u32, ps: u32, depth_slots: [u32; 2]) -> Option<Arc<Linked>> {
        let Some(Obj::Shader(v)) = self.objects.get(&vs) else {
            return None;
        };
        let p = match self.objects.get(&ps) {
            Some(Obj::Shader(p)) => Some((p.hash, p.bytecode.clone())),
            _ => None,
        };
        let key = (v.hash, p.as_ref().map_or(0, |p| p.0), depth_slots);
        if let Some(l) = self.linked.get(&key) {
            return l.clone();
        }
        let vb = v.bytecode.clone();
        let serial = self.serial();
        let device = self.device()?.clone();
        let started = std::time::Instant::now();
        let result = link_shaders(&device, &vb, p.as_ref().map(|p| &p.1), serial, depth_slots);
        self.stats.linked(started.elapsed());
        let linked = match result {
            Ok(l) => Some(Arc::new(l)),
            Err(e) => {
                self.fail(format!("shaders {:016x}/{:016x}: {e}", key.0, key.1));
                None
            }
        };
        self.linked.insert(key, linked.clone());
        linked
    }

    #[allow(clippy::too_many_arguments)] // the pipeline's inputs
    fn pipeline(
        &mut self,
        linked: &Arc<Linked>,
        strides: [u32; VERTEX_SLOTS],
        colors: &[Option<w::TextureFormat>],
        depth_format: Option<w::TextureFormat>,
        samples: u32,
        indexed: bool,
    ) -> Option<Arc<w::RenderPipeline>> {
        // the pipeline made before, by its key: the key is of interned
        // numbers, built in the one kept for it, and the descriptions
        // are read only for a pipeline not made yet (below)
        if let Some(topology) = formats::topology(self.bound.topology) {
            let b = &self.bound;
            let strip = matches!(
                topology,
                w::PrimitiveTopology::TriangleStrip | w::PrimitiveTopology::LineStrip
            ) && indexed;
            let mut key = std::mem::take(&mut self.pipeline_key);
            key.linked = linked.serial;
            key.layout = match self.objects.get(&b.layout) {
                Some(Obj::Layout(_, k)) => *k,
                _ => 0,
            };
            key.strides = strides;
            key.topology = b.topology;
            key.strip_index = strip.then_some(b.index.1);
            key.blend = self.state(b.blend, StateKind::Blend).map_or(0, |s| s.1);
            key.depth = self.state(b.depth, StateKind::Depth).map_or(0, |s| s.1);
            key.raster = self.state(b.raster, StateKind::Raster).map_or(0, |s| s.1);
            key.sample_mask = b.sample_mask;
            key.colors.clear();
            key.colors.extend_from_slice(colors);
            key.depth_format = depth_format;
            key.samples = samples;
            let made = self.pipelines.get(&key).cloned();
            self.pipeline_key = key;
            if let Some(p) = made {
                return p;
            }
        }
        let cfg = self.cfg_from_bound();
        self.build_pipeline(
            linked,
            &cfg,
            strides,
            colors,
            depth_format,
            samples,
            indexed,
        )
    }

    /// What is bound for the next pipeline, owned.
    fn cfg_from_bound(&self) -> Cfg {
        let b = &self.bound;
        let state = |id: u32, kind: StateKind| self.state(id, kind).map(|(d, k)| (d.to_vec(), k));
        let (elements, layout_key) = match self.objects.get(&b.layout) {
            Some(Obj::Layout(e, k)) => (e.clone(), *k),
            _ => (Vec::new(), 0),
        };
        Cfg {
            blend: state(b.blend, StateKind::Blend),
            depth: state(b.depth, StateKind::Depth),
            raster: state(b.raster, StateKind::Raster),
            elements,
            layout_key,
            topology: b.topology,
            index_code: b.index.1,
            sample_mask: b.sample_mask,
        }
    }

    /// Makes (once) the pipeline for `cfg` over `linked`, and notes it for
    /// the warm-up list.
    #[allow(clippy::too_many_arguments)] // the pipeline's inputs
    fn build_pipeline(
        &mut self,
        linked: &Arc<Linked>,
        cfg: &Cfg,
        strides: [u32; VERTEX_SLOTS],
        colors: &[Option<w::TextureFormat>],
        depth_format: Option<w::TextureFormat>,
        samples: u32,
        indexed: bool,
    ) -> Option<Arc<w::RenderPipeline>> {
        if formats::topology(cfg.topology).is_none() {
            self.fail(format!("topology {}", cfg.topology));
            return None;
        }
        let key = pipeline_key(linked, cfg, strides, colors, depth_format, samples, indexed)?;
        if let Some(p) = self.pipelines.get(&key) {
            return p.clone();
        }
        let dev = self.dev.as_ref()?;
        let device = dev.device.clone();
        let cache = dev.pipeline_cache.clone();
        let started = std::time::Instant::now();
        let made = compile_pipeline(
            &device,
            cache.as_deref(),
            linked,
            cfg,
            strides,
            colors,
            depth_format,
            samples,
            indexed,
        );
        self.stats.pipeline(started.elapsed());
        for note in made.notes {
            self.fail(note);
        }
        let result = match made.pipeline {
            Ok(p) => {
                self.record_pipeline(
                    linked,
                    cfg,
                    &strides,
                    colors,
                    depth_format,
                    samples,
                    indexed,
                );
                Some(Arc::new(p))
            }
            Err(e) => {
                self.fail(e);
                None
            }
        };
        self.pipelines.insert(key, result.clone());
        result
    }

    fn sampler(&mut self, id: u32, comparison: bool) -> Option<(Arc<w::Sampler>, u64)> {
        let key = self.state(id, StateKind::Sampler).map_or(0, |s| s.1);
        if let Some(s) = self.samplers.get(&(key, comparison)) {
            return Some(s.clone());
        }
        let desc = self.state(id, StateKind::Sampler).map(|(d, _)| d.to_vec());
        let device = self.device()?.clone();
        let sd = match &desc {
            Some(d) => {
                if formats::sampler_lod_bias(d) != 0.0 {
                    self.fail("a sampler's MipLODBias (wgpu has none)");
                }
                let mut sd = formats::sampler(d, true);
                if sd.border_color == Some(w::SamplerBorderColor::TransparentBlack)
                    && !device
                        .features()
                        .contains(w::Features::ADDRESS_MODE_CLAMP_TO_ZERO)
                {
                    sd.border_color = Some(w::SamplerBorderColor::OpaqueBlack);
                }
                sd
            }
            // the default sampler: linear, clamped
            None => w::SamplerDescriptor {
                mag_filter: w::FilterMode::Linear,
                min_filter: w::FilterMode::Linear,
                mipmap_filter: w::MipmapFilterMode::Linear,
                ..Default::default()
            },
        };
        let mut sd = sd;
        if comparison && sd.compare.is_none() {
            sd.compare = Some(w::CompareFunction::LessEqual);
        }
        if !comparison {
            sd.compare = None;
        }
        let uses_border = [sd.address_mode_u, sd.address_mode_v, sd.address_mode_w]
            .contains(&w::AddressMode::ClampToBorder);
        if uses_border
            && !device
                .features()
                .contains(w::Features::ADDRESS_MODE_CLAMP_TO_BORDER)
        {
            for m in [
                &mut sd.address_mode_u,
                &mut sd.address_mode_v,
                &mut sd.address_mode_w,
            ] {
                if *m == w::AddressMode::ClampToBorder {
                    *m = w::AddressMode::ClampToEdge;
                }
            }
        }
        if !uses_border {
            sd.border_color = None;
        }
        let s = Arc::new(device.create_sampler(&sd));
        let serial = self.serial();
        self.samplers.insert((key, comparison), (s.clone(), serial));
        Some((s, serial))
    }

    fn dummy(&mut self, kind: TextureKind, dim: Dim) -> Option<(Arc<w::TextureView>, u64)> {
        let kc = match kind {
            TextureKind::Float => 0,
            TextureKind::Uint => 1,
            TextureKind::Sint => 2,
            TextureKind::Depth => 3,
            TextureKind::Multisampled => 4,
            TextureKind::MultisampledDepth => 5,
        };
        let dc = match dim {
            Dim::TextureCube => 1,
            Dim::Texture3D => 2,
            Dim::Texture1D => 3,
            _ => 0,
        };
        if let Some(v) = self.dummies.get(&(kc, dc)) {
            return Some(v.clone());
        }
        let device = self.device()?.clone();
        let format = match kind {
            TextureKind::Uint => w::TextureFormat::Rgba8Uint,
            TextureKind::Sint => w::TextureFormat::Rgba8Sint,
            TextureKind::Depth | TextureKind::MultisampledDepth => w::TextureFormat::Depth32Float,
            _ => w::TextureFormat::Rgba8Unorm,
        };
        let layers = if dim == Dim::TextureCube { 6 } else { 1 };
        let samples = if kind.is_multisampled() { 4 } else { 1 };
        let dimension = match dim {
            Dim::Texture3D => w::TextureDimension::D3,
            Dim::Texture1D => w::TextureDimension::D1,
            _ => w::TextureDimension::D2,
        };
        let mut usage = w::TextureUsages::TEXTURE_BINDING;
        if samples > 1 {
            usage |= w::TextureUsages::RENDER_ATTACHMENT;
        }
        let texture = device.create_texture(&w::TextureDescriptor {
            label: Some("unbound"),
            size: w::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: layers,
            },
            mip_level_count: 1,
            sample_count: samples,
            dimension,
            format,
            usage,
            view_formats: &[],
        });
        let view = Arc::new(texture.create_view(&w::TextureViewDescriptor {
            dimension: Some(view_dimension(dim)),
            ..Default::default()
        }));
        let serial = self.serial();
        self.dummies.insert((kc, dc), (view.clone(), serial));
        Some((view, serial))
    }

    /// The float copy of depth texture `v` for reading as a float texture,
    /// refreshed (a command) when the depth changed since.
    fn depth_float(&mut self, v: &ViewObj) -> Option<(Arc<w::TextureView>, u64)> {
        let ms = v.samples > 1;
        if let Some((_, view, serial, stale)) = self.depth_copies.get_mut(&v.tex_serial) {
            let (view, serial) = (view.clone(), *serial);
            if *stale {
                *stale = false;
                self.cmds.push(Cmd::DepthToFloat {
                    src: v.view.clone(),
                    dst: view.clone(),
                    multisampled: ms,
                });
            }
            return Some((view, serial));
        }
        let device = self.device()?.clone();
        let (w0, h0) = (v.texture.width(), v.texture.height());
        let texture = device.create_texture(&w::TextureDescriptor {
            label: Some("depth as float"),
            size: w::Extent3d {
                width: w0,
                height: h0,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: w::TextureDimension::D2,
            format: w::TextureFormat::R32Float,
            usage: w::TextureUsages::TEXTURE_BINDING | w::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let view = Arc::new(texture.create_view(&w::TextureViewDescriptor::default()));
        let serial = self.serial();
        self.depth_copies
            .insert(v.tex_serial, (texture, view.clone(), serial, false));
        self.cmds.push(Cmd::DepthToFloat {
            src: v.view.clone(),
            dst: view.clone(),
            multisampled: ms,
        });
        Some((view, serial))
    }

    /// The view a draw binds for shader resource `v` in slot `t`: `v`'s
    /// own, its depth's float copy, or why it can't be bound (the slot
    /// then reads as unbound).
    fn pick(
        &mut self,
        v: &ViewObj,
        t: &wgsl::TextureBinding,
    ) -> Result<(Arc<w::TextureView>, u64), String> {
        use w::TextureSampleType as S;
        let dim_ok = match t.dim {
            Dim::TextureCube => v.dimension == w::TextureViewDimension::Cube,
            Dim::Texture3D => v.dimension == w::TextureViewDimension::D3,
            Dim::Texture1D => v.dimension == w::TextureViewDimension::D1,
            _ => v.dimension == w::TextureViewDimension::D2,
        };
        let aspect = if v.stencil {
            w::TextureAspect::StencilOnly
        } else if v.depth {
            w::TextureAspect::DepthOnly
        } else {
            w::TextureAspect::All
        };
        let ms = v.samples > 1;
        let why = || {
            format!(
                "texture {:?} {:?} in a {:?} {:?} slot",
                v.format, v.dimension, t.kind, t.dim
            )
        };
        if !dim_ok || ms != t.kind.is_multisampled() {
            return Err(why());
        }
        match (t.kind, v.format.sample_type(Some(aspect), None)) {
            (TextureKind::Depth | TextureKind::MultisampledDepth, Some(S::Depth))
            | (TextureKind::Float | TextureKind::Multisampled, Some(S::Float { .. }))
            | (TextureKind::Uint, Some(S::Uint))
            | (TextureKind::Sint, Some(S::Sint)) => Ok((v.view.clone(), v.serial)),
            (TextureKind::Float, Some(S::Depth))
                if v.dimension == w::TextureViewDimension::D2 && v.base_mip == 0 =>
            {
                self.depth_float(v).ok_or_else(why)
            }
            _ => Err(why()),
        }
    }

    /// Bytes of buffer `id` from `from`, `len` long (zeros past its end).
    /// A copy: [`shadow`] is the bytes in place.
    fn shadow_bytes(&self, id: u32, from: usize, len: usize) -> Option<Vec<u8>> {
        let Some(Obj::Buf(b)) = self.objects.get(&id) else {
            return None;
        };
        let s = b.shadow.as_ref()?;
        let mut v = s
            .get(from.min(s.len())..(from + len).min(s.len()))?
            .to_vec();
        v.resize(len, 0);
        Some(v)
    }

    /// The smallest and largest index a draw reads.
    fn index_bounds(&self, start: u32, count: u32) -> Option<(u32, u32)> {
        let (ib, format, offset) = self.bound.index;
        let size = if format == 42 { 4 } else { 2 };
        let (from, len) = (
            offset as usize + start as usize * size,
            count as usize * size,
        );
        // in place when the buffer has them all; past its end the indices
        // are zeros (the copy has them)
        let copy;
        let bytes = match shadow(&self.objects, ib, from, len)? {
            b if b.len() == len => b,
            _ => {
                copy = self.shadow_bytes(ib, from, len)?;
                &copy[..]
            }
        };
        let restart = if size == 4 { u32::MAX } else { 0xffff };
        let strip = matches!(self.bound.topology, 3 | 5);
        let mut lo = u32::MAX;
        let mut hi = 0;
        for c in bytes.chunks_exact(size) {
            let i = if size == 4 {
                u32::from_le_bytes([c[0], c[1], c[2], c[3]])
            } else {
                u32::from(u16::from_le_bytes([c[0], c[1]]))
            };
            if strip && i == restart {
                continue;
            }
            lo = lo.min(i);
            hi = hi.max(i);
        }
        (lo <= hi).then_some((lo, hi))
    }

    fn view(&self, id: u32) -> Option<&ViewObj> {
        match self.objects.get(&id) {
            Some(Obj::View(v)) => Some(v),
            _ => None,
        }
    }

    fn multisampled_depth_slots(
        &self,
        bound: &Bound,
        slots: [u32; 2],
        attached: &[(u32, u64)],
    ) -> [u32; 2] {
        std::array::from_fn(|stage| {
            let mut candidates = slots[stage];
            let mut depth = 0;
            while candidates != 0 {
                let slot = candidates.trailing_zeros();
                let bit = 1 << slot;
                candidates &= !bit;
                if self
                    .view(bound.srv[stage][slot as usize])
                    .is_some_and(|view| {
                        view.class == class::SRV
                        && view.depth
                        && view.samples > 1
                        // D3D11 unbinds an SRV that is also a render attachment.
                        && !attached.iter().any(|a| a.1 == view.tex_serial)
                    })
                {
                    depth |= bit;
                }
            }
            depth
        })
    }

    /// Records a draw with everything bound now.
    fn draw(&mut self, kind: DrawKind, p: [u32; 5]) {
        if self.dev.is_none() {
            return;
        }
        let b = self.bound.clone();
        if b.gs != 0 {
            self.fail("a geometry shader (not drawn)");
            return;
        }
        // (count, instances, start, base vertex, first instance)
        let (count, instances, start, base, first_instance, indexed) = match kind {
            DrawKind::Plain => (p[0], 1, p[1], 0, 0, false),
            DrawKind::Indexed => (p[0], 1, p[1], p[2] as i32, 0, true),
            DrawKind::Instanced => (p[0], p[1], p[2], 0, p[3], false),
            DrawKind::IndexedInstanced => (p[0], p[1], p[2], p[3] as i32, p[4], true),
        };
        if count == 0 || instances == 0 {
            return;
        }
        // the targets
        let n = b.rtv.iter().rposition(|&v| v != 0).map_or(0, |i| i + 1);
        let mut colors = Vec::with_capacity(n);
        let mut color_formats = [None; 8];
        let mut size = None;
        let mut samples = None;
        // the textures drawn into: the colour targets' and the depth
        // target's (object, serial)
        let mut attached = [(0u32, 0u64); 9];
        let mut attached_n = 0;
        for (i, &id) in b.rtv[..n].iter().enumerate() {
            match self.view(id).filter(|v| v.class == class::RTV) {
                Some(v)
                    if v.texture
                        .usage()
                        .contains(w::TextureUsages::RENDER_ATTACHMENT) =>
                {
                    colors.push(Some((v.view.clone(), v.serial)));
                    color_formats[i] = Some(v.format);
                    size.get_or_insert(v.size);
                    samples.get_or_insert(v.samples);
                    attached[attached_n] = (v.tex_id, v.tex_serial);
                    attached_n += 1;
                }
                _ => colors.push(None),
            }
        }
        let depth = self.view(b.dsv).filter(|v| v.class == class::DSV).map(|v| {
            (
                v.view.clone(),
                v.serial,
                v.format.has_stencil_aspect(),
                v.format,
                v.size,
                v.samples,
                v.tex_serial,
                v.tex_id,
            )
        });
        // a depth target of another size than the colour targets: Direct3D
        // 11 draws nothing then (measured: a headless run's 1280 x 720 depth
        // buffer with its 1920 x 1080 back buffer left D3D11's frames
        // black), and wgpu can't bind them together
        if let (Some(d), Some(s)) = (&depth, size)
            && d.4 != s
        {
            self.fail(format!(
                "a {}x{} depth target with {}x{} colour targets (not drawn, as in D3D11)",
                d.4.0, d.4.1, s.0, s.1
            ));
            return;
        }
        if let Some(d) = &depth {
            size.get_or_insert(d.4);
            samples.get_or_insert(d.5);
            attached[attached_n] = (d.7, d.6);
            attached_n += 1;
        }
        let attached = &attached[..attached_n];
        let (Some(size), Some(samples)) = (size, samples) else {
            // nothing to draw into
            return;
        };
        let Some(mut linked) = self.linked(b.vs, b.ps, [0; 2]) else {
            return;
        };
        if linked.multisampled_slots != [0; 2] {
            let depth_slots =
                self.multisampled_depth_slots(&b, linked.multisampled_slots, attached);
            if depth_slots != [0; 2] {
                let Some(specialized) = self.linked(b.vs, b.ps, depth_slots) else {
                    return;
                };
                linked = specialized;
            }
        }
        let mut strides = [0u32; VERTEX_SLOTS];
        for (s, v) in strides.iter_mut().zip(&b.vertex) {
            *s = v.1;
        }
        // the layout, read once: the slots it uses and the ones it reads
        // per instance (bit n: slot n), and whether a buffer it reads is
        // a dynamic one
        let (mut slot_mask, mut instance_mask, mut any_dynamic_vertex) = (0u32, 0u32, false);
        if let Some(Obj::Layout(elements, _)) = self.objects.get(&b.layout) {
            for e in elements {
                if (e.slot as usize) < VERTEX_SLOTS {
                    slot_mask |= 1 << e.slot;
                    if e.per_instance {
                        instance_mask |= 1 << e.slot;
                    }
                }
                let id = b.vertex.get(e.slot as usize).map_or(0, |v| v.0);
                any_dynamic_vertex |=
                    matches!(self.objects.get(&id), Some(Obj::Buf(buf)) if buf.dynamic());
            }
        }
        // only the slots the layout uses count for the pipeline
        for (i, s) in strides.iter_mut().enumerate() {
            if slot_mask & (1 << i) == 0 {
                *s = 0;
            }
        }
        let Some(pipeline) = self.pipeline(
            &linked,
            strides,
            &color_formats[..n],
            depth.as_ref().map(|d| d.3),
            samples,
            indexed,
        ) else {
            return;
        };
        let align = self
            .device()
            .map_or(256, |d| {
                d.limits().min_uniform_buffer_offset_alignment as usize
            })
            .max(16);
        let mut binds: [Option<BindSpec>; 2] = [None, None];
        for g in 0..2 {
            let shader = if g == 0 {
                Some(&linked.vs)
            } else {
                linked.ps.as_ref()
            };
            let Some(shader) = shader else {
                binds[g] = Some(BindSpec {
                    views: Vec::new(),
                    samplers: Vec::new(),
                    uniforms: Vec::new(),
                });
                continue;
            };
            let mut uniforms = Vec::with_capacity(shader.buffers.len());
            // by slot (as most shaders declare them: no copy then)
            let sorted;
            let buffers = if shader.buffers.is_sorted_by_key(|b| b.0) {
                &shader.buffers
            } else {
                let mut v = shader.buffers.clone();
                v.sort_by_key(|b| b.0);
                sorted = v;
                &sorted
            };
            for &(slot, declared) in buffers {
                let size = u64::from(declared.max(16)).next_multiple_of(16);
                let (id, first, count) = b.cb[g].get(slot as usize).copied().unwrap_or((0, 0, 0));
                let version = match self.objects.get(&id) {
                    Some(Obj::Buf(buf)) => buf.version,
                    _ => 0,
                };
                let memo = (id, version, first, count, size);
                let at = if let Some(&at) = self.uniform_memo.get(&memo) {
                    at
                } else {
                    let from = first as usize * 16;
                    let bytes = shadow(&self.objects, id, from, size as usize).unwrap_or(&[]);
                    let at = self.uniform.put(bytes, align, size as usize);
                    self.uniform_memo.insert(memo, at);
                    at
                };
                uniforms.push((slot, at, size));
            }
            let mut views = Vec::with_capacity(shader.textures.len());
            for t in &shader.textures {
                let id = b.srv[g].get(t.slot as usize).copied().unwrap_or(0);
                let chosen = match self.view(id).filter(|v| v.class == class::SRV).cloned() {
                    // read and written by the same draw: Direct3D 11 unbinds it
                    Some(v) if attached.iter().any(|a| a.1 == v.tex_serial) => None,
                    Some(v) => {
                        self.touch_view_texture(v.tex_id, v.tex_serial);
                        match self.pick(&v, t) {
                            Ok(x) => Some(x),
                            Err(why) => {
                                self.fail(why);
                                None
                            }
                        }
                    }
                    None => None,
                };
                let Some((view, serial)) = chosen.or_else(|| self.dummy(t.kind, t.dim)) else {
                    return;
                };
                views.push((t.slot, view, serial));
            }
            let mut sampler_list = Vec::with_capacity(shader.samplers.len());
            for &(slot, cmp) in &shader.samplers {
                let id = b.sampler[g].get(slot as usize).copied().unwrap_or(0);
                let Some((s, serial)) = self.sampler(id, cmp) else {
                    return;
                };
                sampler_list.push((slot, s, serial));
            }
            binds[g] = Some(BindSpec {
                views,
                samplers: sampler_list,
                uniforms,
            });
        }
        // vertices and indices
        let index_format = if b.index.1 == 42 {
            w::IndexFormat::Uint32
        } else {
            w::IndexFormat::Uint16
        };
        let index_size: u32 = if b.index.1 == 42 { 4 } else { 2 };
        let per_instance = |slot: u32| instance_mask & (1 << slot) != 0;
        // a buffer is copied when it is dynamic or bound at an offset
        // that is no multiple of 4 (below): only then does the range of
        // vertices matter, and only then are the indices read for it
        let copies = any_dynamic_vertex
            || b.vertex
                .iter()
                .enumerate()
                .any(|(i, v)| slot_mask & (1 << i) != 0 && v.2 % 4 != 0);
        // the vertices the draw reads (lo..=hi), when a buffer is copied
        let (lo, hi) = if indexed && !copies {
            (0, 0)
        } else if indexed {
            match self.index_bounds(start, count) {
                Some((l, h)) => (
                    (i64::from(l) + i64::from(base)).max(0) as u32,
                    (i64::from(h) + i64::from(base)).max(0) as u32,
                ),
                None => (0, 0),
            }
        } else {
            (start, start + count - 1)
        };
        let lo = if linked.vertex_id || !any_dynamic_vertex {
            0
        } else {
            lo
        };
        let mut vertex = Vec::with_capacity(slot_mask.count_ones() as usize);
        // the layout's slots, each once, in order
        for slot in (0..VERTEX_SLOTS as u32).filter(|s| slot_mask & (1 << s) != 0) {
            let (id, stride, offset) = b.vertex[slot as usize];
            let Some(Obj::Buf(buf)) = self.objects.get(&id) else {
                // nothing bound: Direct3D 11 reads zeros
                let at = self.geometry.put(&[], 4, 256);
                vertex.push((slot, Src::Arena(at)));
                continue;
            };
            if buf.dynamic() || offset % 4 != 0 {
                let (from, len) = if per_instance(slot) {
                    (
                        offset as usize,
                        ((first_instance + instances) * stride.max(4)) as usize,
                    )
                } else if stride == 0 {
                    (offset as usize, 64)
                } else {
                    (
                        offset as usize + (lo * stride) as usize,
                        ((hi.saturating_sub(lo) + 1) * stride) as usize,
                    )
                };
                let bytes = shadow(&self.objects, id, from, len).unwrap_or(&[]);
                let at = self.geometry.put(bytes, 4, len.max(4));
                vertex.push((slot, Src::Arena(at)));
            } else if let Some(buffer) = buf.buffer.clone() {
                if u64::from(offset) >= buffer.size() {
                    let at = self.geometry.put(&[], 4, 256);
                    vertex.push((slot, Src::Arena(at)));
                } else {
                    vertex.push((slot, Src::Buffer(buffer, u64::from(offset))));
                    self.touch_buffer(id);
                }
            }
        }
        // a copied vertex range starts at `lo`
        let (range, base) = if indexed {
            (start..start + count, base - lo as i32)
        } else {
            (start - lo..start - lo + count, 0)
        };
        let index = if indexed {
            let (ib, _, ioff) = b.index;
            match self.objects.get(&ib) {
                Some(Obj::Buf(Buf {
                    buffer: Some(buffer),
                    desc,
                    ..
                })) if desc[1] != 2 && ioff % index_size == 0 => {
                    let buffer = buffer.clone();
                    self.touch_buffer(ib);
                    Some((Src::Buffer(buffer, u64::from(ioff)), index_format))
                }
                Some(Obj::Buf(_)) => {
                    let len = ((start + count) * index_size) as usize;
                    let bytes = shadow(&self.objects, ib, ioff as usize, len).unwrap_or(&[]);
                    let at = self.geometry.put(bytes, 4, len);
                    Some((Src::Arena(at), index_format))
                }
                _ => {
                    self.fail("an indexed draw without an index buffer");
                    return;
                }
            }
        } else {
            None
        };
        // the depth target changes: its float copy is stale
        if let Some(d) = &depth
            && let Some(c) = self.depth_copies.get_mut(&d.6)
        {
            c.3 = true;
        }
        for &(id, serial) in attached {
            self.touch_view_texture(id, serial);
        }
        let (_, _, _, scissor_on) =
            formats::raster(self.state(b.raster, StateKind::Raster).map(|s| s.0));
        let (tw, th) = size;
        let scissor = if scissor_on {
            let c = |v: i32, m: u32| v.clamp(0, m as i32) as u32;
            let (x0, y0) = (c(b.scissor[0], tw), c(b.scissor[1], th));
            let (x1, y1) = (c(b.scissor[2], tw), c(b.scissor[3], th));
            [x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0)]
        } else {
            [0, 0, tw, th]
        };
        let [Some(b0), Some(b1)] = binds else {
            return;
        };
        let binds = [b0, b1];
        self.cmds.push(Cmd::Draw(Box::new(DrawCmd {
            pipeline,
            linked,
            targets: Targets {
                colors,
                formats: color_formats,
                depth: depth.map(|d| (d.0, d.1, d.2)),
            },
            binds,
            vertex,
            call: Call {
                indexed: index,
                range,
                base,
                instances: first_instance..first_instance + instances,
            },
            viewport: b.viewport,
            scissor,
            blend_constant: b.blend_factor,
            stencil_ref: b.stencil_ref,
        })));
    }

    fn clear_target(&mut self, id: u32, color: [f32; 4]) {
        let Some(v) = self.view(id).filter(|v| v.class == class::RTV) else {
            return;
        };
        if !v
            .texture
            .usage()
            .contains(w::TextureUsages::RENDER_ATTACHMENT)
        {
            return;
        }
        let (view, id, s, format) = (v.view.clone(), v.tex_id, v.tex_serial, v.format);
        self.touch_view_texture(id, s);
        let [r, g, b, a] = color.map(f64::from);
        let color = w::Color { r, g, b, a };
        self.cmds.push(Cmd::ClearColor {
            view,
            color,
            format,
        });
    }

    fn clear_depth(&mut self, id: u32, flags: u32, depth: f32, stencil: u8) {
        let Some(v) = self.view(id).filter(|v| v.class == class::DSV) else {
            return;
        };
        let (view, id, s, f) = (v.view.clone(), v.tex_id, v.tex_serial, v.format);
        self.touch_view_texture(id, s);
        if let Some(c) = self.depth_copies.get_mut(&s) {
            c.3 = true;
        }
        self.cmds.push(Cmd::ClearDepth {
            view,
            depth: (flags & 1 != 0).then_some(depth.clamp(0.0, 1.0)),
            stencil: (flags & 2 != 0).then_some(u32::from(stencil)),
            has_depth: f.has_depth_aspect(),
            has_stencil: f.has_stencil_aspect(),
        });
    }

    // ---- submission ------------------------------------------------------

    /// Drops the bind groups that name view `serial`.
    fn purge_bind_groups(&mut self, serial: u64) {
        if let Some(keys) = self.bind_index.remove(&serial) {
            self.bind_index_len -= keys.len().min(self.bind_index_len);
            for k in keys {
                self.bind_groups.remove(&k);
            }
        }
    }

    fn bind_group(
        &mut self,
        linked: &Linked,
        g: usize,
        spec: &BindSpec,
    ) -> Option<Arc<w::BindGroup>> {
        // the key is built in the one kept for it: no lists per draw
        if linked.dynamic {
            let k = &mut self.bind_key;
            k.linked = linked.serial;
            k.group = g as u8;
            k.views.clear();
            k.views.extend(spec.views.iter().map(|v| v.2));
            k.samplers.clear();
            k.samplers.extend(spec.samplers.iter().map(|s| s.2));
            k.arena = self.uniform.serial;
            if let Some(bg) = self.bind_groups.get(&self.bind_key) {
                return Some(bg.clone());
            }
        }
        let key = linked.dynamic.then(|| self.bind_key.clone());
        let uniform = self.uniform.buffer.clone();
        let device = self.device()?.clone();
        let mut entries = Vec::new();
        for &(slot, at, size) in &spec.uniforms {
            entries.push(w::BindGroupEntry {
                binding: slot,
                resource: w::BindingResource::Buffer(w::BufferBinding {
                    buffer: uniform.as_ref()?,
                    offset: if linked.dynamic { 0 } else { at },
                    size: w::BufferSize::new(size),
                }),
            });
        }
        for (slot, v, _) in &spec.views {
            entries.push(w::BindGroupEntry {
                binding: wgsl::TEXTURE_BINDING + slot,
                resource: w::BindingResource::TextureView(v),
            });
        }
        for (slot, s, _) in &spec.samplers {
            entries.push(w::BindGroupEntry {
                binding: wgsl::SAMPLER_BINDING + slot,
                resource: w::BindingResource::Sampler(s),
            });
        }
        let bg = Arc::new(device.create_bind_group(&w::BindGroupDescriptor {
            label: None,
            layout: &linked.groups[g],
            entries: &entries,
        }));
        if let Some(k) = key {
            if self.bind_groups.len() >= BIND_GROUP_CACHE {
                self.bind_groups.clear();
                self.bind_index.clear();
                self.bind_index_len = 0;
            }
            // purges leave stale keys in the other views' lists: rebuilt
            // when they outnumber the groups
            if self.bind_index_len >= 4 * BIND_GROUP_CACHE {
                self.bind_index.clear();
                self.bind_index_len = 0;
                for key in self.bind_groups.keys() {
                    for &v in &key.views {
                        self.bind_index.entry(v).or_default().push(key.clone());
                        self.bind_index_len += 1;
                    }
                }
            }
            for &v in &k.views {
                self.bind_index.entry(v).or_default().push(k.clone());
                self.bind_index_len += 1;
            }
            self.bind_groups.insert(k, bg.clone());
        }
        Some(bg)
    }

    fn depth_to_float_pipeline(
        &mut self,
        multisampled: bool,
    ) -> Option<(w::RenderPipeline, w::BindGroupLayout)> {
        if let Some(p) = self.depth_to_float.get(&multisampled) {
            return Some(p.clone());
        }
        let device = self.device()?.clone();
        let (ty, load) = if multisampled {
            (
                "texture_depth_multisampled_2d",
                "textureLoad(t, vec2<i32>(p.xy), 0)",
            )
        } else {
            ("texture_depth_2d", "textureLoad(t, vec2<i32>(p.xy), 0)")
        };
        let source = format!(
            "@group(0) @binding(0) var t: {ty};\n\
             @vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {{\n\
             let x = f32((i << 1u) & 2u); let y = f32(i & 2u);\n\
             return vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0); }}\n\
             @fragment fn fs(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {{\n\
             return vec4<f32>({load}, 0.0, 0.0, 1.0); }}\n"
        );
        let module = device.create_shader_module(w::ShaderModuleDescriptor {
            label: Some("depth to float"),
            source: w::ShaderSource::Wgsl(source.into()),
        });
        let bgl = device.create_bind_group_layout(&w::BindGroupLayoutDescriptor {
            label: None,
            entries: &[w::BindGroupLayoutEntry {
                binding: 0,
                visibility: w::ShaderStages::FRAGMENT,
                ty: w::BindingType::Texture {
                    sample_type: w::TextureSampleType::Depth,
                    view_dimension: w::TextureViewDimension::D2,
                    multisampled,
                },
                count: None,
            }],
        });
        let layout = device.create_pipeline_layout(&w::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let pipeline = device.create_render_pipeline(&w::RenderPipelineDescriptor {
            label: Some("depth to float"),
            layout: Some(&layout),
            vertex: w::VertexState {
                module: &module,
                entry_point: Some("vs"),
                compilation_options: w::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            primitive: w::PrimitiveState::default(),
            depth_stencil: None,
            multisample: w::MultisampleState::default(),
            fragment: Some(w::FragmentState {
                module: &module,
                entry_point: Some("fs"),
                compilation_options: w::PipelineCompilationOptions::default(),
                targets: &[Some(w::ColorTargetState {
                    format: w::TextureFormat::R32Float,
                    blend: None,
                    write_mask: w::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: None,
        });
        self.depth_to_float
            .insert(multisampled, (pipeline.clone(), bgl.clone()));
        Some((pipeline, bgl))
    }

    /// Turns the recorded commands into one command buffer and submits it.
    fn flush(&mut self) -> Option<w::SubmissionIndex> {
        let dev = self.dev.as_ref()?;
        let (device, queue) = (dev.device.clone(), dev.queue.clone());
        let encode = crate::perf::span(crate::perf::Kind::GfxEncode);
        if crate::perf::on() {
            let bytes = self.uniform.data.len() + self.geometry.data.len() + self.upload.data.len();
            crate::perf::count(crate::perf::Count::ArenaBytes, bytes as u64);
            crate::perf::count(crate::perf::Count::Commands, self.cmds.len() as u64);
            crate::perf::count(crate::perf::Count::Submits, 1);
        }
        let arena = self.uniform.serial;
        self.uniform.upload(&device, &queue, &mut self.serials);
        if self.uniform.serial != arena {
            // every key names the old arena
            self.bind_groups.clear();
            self.bind_index.clear();
            self.bind_index_len = 0;
        }
        self.geometry.upload(&device, &queue, &mut self.serials);
        self.upload.upload(&device, &queue, &mut self.serials);
        self.uniform_memo.clear();
        let cmds = std::mem::take(&mut self.cmds);
        // the next list is about as long: one allocation, not a growth
        self.cmds.reserve(cmds.len());
        self.epoch += 1;
        if cmds.is_empty() {
            drop(encode);
            let _span = crate::perf::span(crate::perf::Kind::GfxSubmit);
            return Some(queue.submit([]));
        }
        let (mut draws, mut passes, mut fused_clears) = (0u64, 0u64, 0u64);
        let geometry = self.geometry.buffer.clone();
        let upload = self.upload.buffer.clone();
        #[allow(clippy::cast_precision_loss)]
        let max = device.limits().max_texture_dimension_2d as f32;
        let mut set = PassState::default();
        let mut offsets: Vec<u32> = Vec::new();
        let mut enc = device.create_command_encoder(&w::CommandEncoderDescriptor {
            label: Some("ffx frame"),
        });
        let mut pass: Option<(w::RenderPass<'static>, (Vec<u64>, u64))> = None;
        let mut cmds = VecDeque::from(cmds);
        let mut color_clear = None;
        // the open pass took resolves, so it ends with them: a draw after
        // the resolve begins a pass of its own
        let mut left: Option<usize> = None;
        while let Some(cmd) = cmds.pop_front() {
            if let Cmd::Draw(d) = &cmd {
                draws += 1;
                let key = d.targets.key();
                if left == Some(0) || pass.as_ref().is_none_or(|p| p.1 != key) {
                    passes += 1;
                    // the previous pass ends before the next begins
                    #[cfg(test)]
                    if pass.is_some() {
                        ev!(self, Ev::End);
                    }
                    drop(pass.take());
                    let color_load = color_clear.take().map_or(w::LoadOp::Load, w::LoadOp::Clear);
                    // the resolves right after the pass's draws end the
                    // pass itself
                    let (resolves, in_pass) = pass_resolves(d, &mut cmds);
                    left = in_pass;
                    let colors: Vec<Option<w::RenderPassColorAttachment>> = d
                        .targets
                        .colors
                        .iter()
                        .enumerate()
                        .map(|(k, c)| {
                            c.as_ref().map(|(v, _)| w::RenderPassColorAttachment {
                                view: v,
                                depth_slice: None,
                                resolve_target: resolves.get(k).and_then(|r| r.as_deref()),
                                ops: w::Operations {
                                    load: color_load,
                                    store: w::StoreOp::Store,
                                },
                            })
                        })
                        .collect();
                    ev!(
                        self,
                        Ev::Begin(
                            d.targets
                                .colors
                                .iter()
                                .map(|c| c.as_ref().map_or(0, |c| c.1))
                                .collect(),
                            d.targets.depth.as_ref().map_or(0, |d| d.1),
                        )
                    );
                    let rp = enc.begin_render_pass(&w::RenderPassDescriptor {
                        label: None,
                        color_attachments: &colors,
                        depth_stencil_attachment: d.targets.depth.as_ref().map(
                            |(v, _, stencil)| w::RenderPassDepthStencilAttachment {
                                view: v,
                                depth_ops: Some(w::Operations {
                                    load: w::LoadOp::Load,
                                    store: w::StoreOp::Store,
                                }),
                                stencil_ops: stencil.then_some(w::Operations {
                                    load: w::LoadOp::Load,
                                    store: w::StoreOp::Store,
                                }),
                            },
                        ),
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    pass = Some((rp.forget_lifetime(), key));
                    set.begin();
                } else if let Some(n) = left.as_mut() {
                    *n -= 1;
                }
                let groups = [
                    self.bind_group(&d.linked, 0, &d.binds[0]),
                    self.bind_group(&d.linked, 1, &d.binds[1]),
                ];
                let (Some((rp, _)), [Some(g0), Some(g1)]) = (pass.as_mut(), groups) else {
                    continue;
                };
                let vp = d.viewport;
                let vp = [
                    vp[0],
                    vp[1],
                    vp[2].clamp(0.0, max),
                    vp[3].clamp(0.0, max),
                    vp[4].clamp(0.0, 1.0),
                    vp[5].clamp(0.0, 1.0),
                ];
                ev!(self, {
                    let offsets = |s: &BindSpec| -> Vec<u32> {
                        if d.linked.dynamic {
                            s.uniforms.iter().map(|u| u.1 as u32).collect()
                        } else {
                            Vec::new()
                        }
                    };
                    Ev::Want(Box::new(Want {
                        pipeline: d.pipeline.clone(),
                        groups: [
                            (g0.clone(), offsets(&d.binds[0])),
                            (g1.clone(), offsets(&d.binds[1])),
                        ],
                        viewport: vp,
                        scissor: d.scissor,
                        blend_constant: d.blend_constant,
                        stencil_ref: d.stencil_ref,
                        vertex: d.vertex.iter().map(|(s, v)| (*s, At::of(v))).collect(),
                        index: d.call.indexed.as_ref().map(|(v, f)| (At::of(v), *f)),
                    }))
                });
                if !set
                    .pipeline
                    .as_ref()
                    .is_some_and(|p| Arc::ptr_eq(p, &d.pipeline))
                {
                    rp.set_pipeline(&d.pipeline);
                    ev!(self, Ev::Pipeline(d.pipeline.clone()));
                    set.pipeline = Some(d.pipeline.clone());
                }
                for (g, group) in [&g0, &g1].into_iter().enumerate() {
                    offsets.clear();
                    if d.linked.dynamic {
                        offsets.extend(d.binds[g].uniforms.iter().map(|u| u.1 as u32));
                    }
                    if set.groups[g]
                        .as_ref()
                        .is_some_and(|b| Arc::ptr_eq(b, group))
                        && set.offsets[g] == offsets
                    {
                        continue;
                    }
                    rp.set_bind_group(g as u32, &**group, &offsets);
                    ev!(
                        self,
                        Ev::BindGroup(g as u32, group.clone(), offsets.clone())
                    );
                    set.groups[g] = Some(group.clone());
                    set.offsets[g].clear();
                    set.offsets[g].extend_from_slice(&offsets);
                }
                let bits = vp.map(f32::to_bits);
                if set.viewport != Some(bits) {
                    rp.set_viewport(vp[0], vp[1], vp[2], vp[3], vp[4], vp[5]);
                    ev!(self, Ev::Viewport(vp));
                    set.viewport = Some(bits);
                }
                if set.scissor != Some(d.scissor) {
                    rp.set_scissor_rect(d.scissor[0], d.scissor[1], d.scissor[2], d.scissor[3]);
                    ev!(self, Ev::Scissor(d.scissor));
                    set.scissor = Some(d.scissor);
                }
                let bits = d.blend_constant.map(f32::to_bits);
                if set.blend_constant != Some(bits) {
                    rp.set_blend_constant(w::Color {
                        r: f64::from(d.blend_constant[0]),
                        g: f64::from(d.blend_constant[1]),
                        b: f64::from(d.blend_constant[2]),
                        a: f64::from(d.blend_constant[3]),
                    });
                    ev!(self, Ev::BlendConstant(d.blend_constant));
                    set.blend_constant = Some(bits);
                }
                if set.stencil_ref != Some(d.stencil_ref) {
                    rp.set_stencil_reference(d.stencil_ref);
                    ev!(self, Ev::StencilReference(d.stencil_ref));
                    set.stencil_ref = Some(d.stencil_ref);
                }
                let mut ok = true;
                for (slot, src) in &d.vertex {
                    match src {
                        Src::Arena(at) => match &geometry {
                            Some(g) => {
                                rp.set_vertex_buffer(*slot, g.slice(*at..));
                                ev!(self, Ev::Vertex(*slot, At::of(src)));
                            }
                            None => ok = false,
                        },
                        Src::Buffer(b, off) => {
                            rp.set_vertex_buffer(*slot, b.slice(*off..));
                            ev!(self, Ev::Vertex(*slot, At::of(src)));
                        }
                    }
                }
                if !ok {
                    continue;
                }
                match &d.call.indexed {
                    Some((src, format)) => {
                        match src {
                            Src::Arena(at) => match &geometry {
                                Some(g) => rp.set_index_buffer(g.slice(*at..), *format),
                                None => continue,
                            },
                            Src::Buffer(b, off) => rp.set_index_buffer(b.slice(*off..), *format),
                        }
                        ev!(self, Ev::Index(At::of(src), *format));
                        rp.draw_indexed(
                            d.call.range.clone(),
                            d.call.base,
                            d.call.instances.clone(),
                        );
                        ev!(
                            self,
                            Ev::Draw(
                                d.call.range.clone(),
                                Some(d.call.base),
                                d.call.instances.clone()
                            )
                        );
                    }
                    None => {
                        rp.draw(d.call.range.clone(), d.call.instances.clone());
                        ev!(
                            self,
                            Ev::Draw(d.call.range.clone(), None, d.call.instances.clone())
                        );
                    }
                }
                continue;
            }
            #[cfg(test)]
            if pass.is_some() {
                ev!(self, Ev::End);
            }
            pass = None;
            // A clear ends the old pass even if the next draw has the same
            // targets. Fold it only into a draw on this exact, sole view.
            // The new pass clears before any draw can fail to bind resources.
            if let Cmd::ClearColor { view, color, .. } = &cmd
                && let Some(Cmd::Draw(draw)) = cmds.front()
                && let [Some((target, _))] = draw.targets.colors.as_slice()
                && Arc::ptr_eq(view, target)
            {
                color_clear = Some(*color);
                fused_clears += 1;
                continue;
            }
            ev!(
                self,
                Ev::Other(match &cmd {
                    Cmd::Draw(_) => "draw",
                    Cmd::ClearColor { .. } => "clear color",
                    Cmd::ClearDepth { .. } => "clear depth",
                    Cmd::UploadBuffer { .. } => "upload buffer",
                    Cmd::UploadTexture { .. } => "upload texture",
                    Cmd::CopyBuffer { .. } => "copy buffer",
                    Cmd::CopyTexture { .. } => "copy texture",
                    Cmd::Resolve { .. } => "resolve",
                    Cmd::DepthToFloat { .. } => "depth to float",
                    Cmd::GenMips { .. } => "generate mips",
                })
            );
            match cmd {
                Cmd::Draw(_) => {}
                Cmd::ClearColor {
                    view,
                    color,
                    format,
                } => {
                    // a clear of a multisampled target the game resolves
                    // right after (to clear what it resolves to)
                    let resolve = clear_resolve(&view, format, &mut cmds);
                    let _ = enc.begin_render_pass(&w::RenderPassDescriptor {
                        label: None,
                        color_attachments: &[Some(w::RenderPassColorAttachment {
                            view: &view,
                            depth_slice: None,
                            resolve_target: resolve.as_deref(),
                            ops: w::Operations {
                                load: w::LoadOp::Clear(color),
                                store: w::StoreOp::Store,
                            },
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                }
                Cmd::ClearDepth {
                    view,
                    depth,
                    stencil,
                    has_depth,
                    has_stencil,
                } => {
                    let _ = enc.begin_render_pass(&w::RenderPassDescriptor {
                        label: None,
                        color_attachments: &[],
                        depth_stencil_attachment: Some(w::RenderPassDepthStencilAttachment {
                            view: &view,
                            depth_ops: has_depth.then_some(w::Operations {
                                load: depth.map_or(w::LoadOp::Load, w::LoadOp::Clear),
                                store: w::StoreOp::Store,
                            }),
                            stencil_ops: has_stencil.then_some(w::Operations {
                                load: stencil.map_or(w::LoadOp::Load, w::LoadOp::Clear),
                                store: w::StoreOp::Store,
                            }),
                        }),
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                }
                Cmd::UploadBuffer {
                    at,
                    dst,
                    offset,
                    size,
                } => {
                    if let Some(u) = &upload {
                        enc.copy_buffer_to_buffer(u, at, &dst, offset, size);
                    }
                }
                Cmd::UploadTexture {
                    at,
                    bytes_per_row,
                    rows,
                    dst,
                    extent,
                } => {
                    if let Some(u) = &upload {
                        enc.copy_buffer_to_texture(
                            w::TexelCopyBufferInfo {
                                buffer: u,
                                layout: w::TexelCopyBufferLayout {
                                    offset: at,
                                    bytes_per_row: Some(bytes_per_row),
                                    rows_per_image: Some(rows),
                                },
                            },
                            w::TexelCopyTextureInfo {
                                texture: &dst.texture,
                                mip_level: dst.mip,
                                origin: dst.origin,
                                aspect: dst.aspect,
                            },
                            extent,
                        );
                    }
                }
                Cmd::CopyBuffer {
                    src,
                    src_offset,
                    dst,
                    dst_offset,
                    size,
                } => enc.copy_buffer_to_buffer(&src, src_offset, &dst, dst_offset, size),
                Cmd::CopyTexture { src, dst, extent } => enc.copy_texture_to_texture(
                    w::TexelCopyTextureInfo {
                        texture: &src.texture,
                        mip_level: src.mip,
                        origin: src.origin,
                        aspect: src.aspect,
                    },
                    w::TexelCopyTextureInfo {
                        texture: &dst.texture,
                        mip_level: dst.mip,
                        origin: dst.origin,
                        aspect: dst.aspect,
                    },
                    extent,
                ),
                Cmd::Resolve { src, dst, .. } => {
                    let _ = enc.begin_render_pass(&w::RenderPassDescriptor {
                        label: Some("resolve"),
                        color_attachments: &[Some(w::RenderPassColorAttachment {
                            view: &src,
                            depth_slice: None,
                            resolve_target: Some(&dst),
                            ops: w::Operations {
                                load: w::LoadOp::Load,
                                store: w::StoreOp::Store,
                            },
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                }
                Cmd::DepthToFloat {
                    src,
                    dst,
                    multisampled,
                } => {
                    let Some((pipeline, bgl)) = self.depth_to_float_pipeline(multisampled) else {
                        continue;
                    };
                    let bg = device.create_bind_group(&w::BindGroupDescriptor {
                        label: None,
                        layout: &bgl,
                        entries: &[w::BindGroupEntry {
                            binding: 0,
                            resource: w::BindingResource::TextureView(&src),
                        }],
                    });
                    let mut rp = enc.begin_render_pass(&w::RenderPassDescriptor {
                        label: Some("depth to float"),
                        color_attachments: &[Some(w::RenderPassColorAttachment {
                            view: &dst,
                            depth_slice: None,
                            resolve_target: None,
                            ops: w::Operations {
                                load: w::LoadOp::Load,
                                store: w::StoreOp::Store,
                            },
                        })],
                        depth_stencil_attachment: None,
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    rp.set_pipeline(&pipeline);
                    rp.set_bind_group(0, &bg, &[]);
                    rp.draw(0..3, 0..1);
                }
                Cmd::GenMips {
                    texture,
                    format,
                    base,
                    count,
                    base_layer,
                    layers,
                } => {
                    let Some((pipeline, bgl, sampler)) = self.gen_mips_pipeline(format) else {
                        continue;
                    };
                    for layer in base_layer..base_layer + layers {
                        for level in base..base + count - 1 {
                            let one = |mip| {
                                texture.create_view(&w::TextureViewDescriptor {
                                    label: None,
                                    format: Some(format),
                                    dimension: Some(w::TextureViewDimension::D2),
                                    usage: None,
                                    aspect: w::TextureAspect::All,
                                    base_mip_level: mip,
                                    mip_level_count: Some(1),
                                    base_array_layer: layer,
                                    array_layer_count: Some(1),
                                })
                            };
                            let (src, dst) = (one(level), one(level + 1));
                            let bg = device.create_bind_group(&w::BindGroupDescriptor {
                                label: None,
                                layout: &bgl,
                                entries: &[
                                    w::BindGroupEntry {
                                        binding: 0,
                                        resource: w::BindingResource::TextureView(&src),
                                    },
                                    w::BindGroupEntry {
                                        binding: 1,
                                        resource: w::BindingResource::Sampler(&sampler),
                                    },
                                ],
                            });
                            let mut rp = enc.begin_render_pass(&w::RenderPassDescriptor {
                                label: Some("generate mips"),
                                color_attachments: &[Some(w::RenderPassColorAttachment {
                                    view: &dst,
                                    depth_slice: None,
                                    resolve_target: None,
                                    ops: w::Operations {
                                        load: w::LoadOp::Clear(w::Color::TRANSPARENT),
                                        store: w::StoreOp::Store,
                                    },
                                })],
                                depth_stencil_attachment: None,
                                timestamp_writes: None,
                                occlusion_query_set: None,
                                multiview_mask: None,
                            });
                            rp.set_pipeline(&pipeline);
                            rp.set_bind_group(0, &bg, &[]);
                            rp.draw(0..3, 0..1);
                        }
                    }
                }
            }
        }
        #[cfg(test)]
        if pass.is_some() {
            ev!(self, Ev::End);
        }
        drop(pass);
        let buffer = enc.finish();
        crate::perf::count(crate::perf::Count::Draws, draws);
        crate::perf::count(crate::perf::Count::Passes, passes);
        crate::perf::count(crate::perf::Count::FusedColorClears, fused_clears);
        drop(encode);
        let _submit = crate::perf::span(crate::perf::Kind::GfxSubmit);
        let index = queue.submit([buffer]);
        Some(index)
    }

    /// Waits for the GPU and reads `extent` of `(mip, layer)` of `texture`
    /// back, rows packed (`row` bytes each, block rows for compressed
    /// formats).
    fn read_back(
        &mut self,
        texture: &w::Texture,
        format: w::TextureFormat,
        mip: u32,
        layer: u32,
    ) -> Option<(u32, u32, Vec<u8>)> {
        if run_overdue(&self.run) {
            return None;
        }
        self.flush();
        if run_overdue(&self.run) {
            return None;
        }
        let dev = self.dev.as_ref()?;
        let (bytes, bw) = formats::block(format);
        let ext = texture.size().mip_level_size(mip, texture.dimension());
        let (wd, ht) = (
            ext.width.next_multiple_of(bw),
            ext.height.next_multiple_of(bw),
        );
        let row = (wd / bw) * bytes;
        let rows = ht / bw;
        let depth = if texture.dimension() == w::TextureDimension::D3 {
            ext.depth_or_array_layers
        } else {
            1
        };
        let pitch = row.next_multiple_of(w::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = dev.device.create_buffer(&w::BufferDescriptor {
            label: Some("read-back"),
            size: u64::from(pitch * rows * depth).max(4),
            usage: w::BufferUsages::COPY_DST | w::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = dev
            .device
            .create_command_encoder(&w::CommandEncoderDescriptor::default());
        enc.copy_texture_to_buffer(
            w::TexelCopyTextureInfo {
                texture,
                mip_level: mip,
                origin: w::Origin3d {
                    x: 0,
                    y: 0,
                    z: if depth > 1 { 0 } else { layer },
                },
                aspect: w::TextureAspect::All,
            },
            w::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: w::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(pitch),
                    rows_per_image: Some(rows),
                },
            },
            w::Extent3d {
                width: wd,
                height: ht,
                depth_or_array_layers: depth,
            },
        );
        if run_overdue(&self.run) {
            return None;
        }
        let index = dev.queue.submit([enc.finish()]);
        let data = map_read(&dev.device, &buffer, index, &self.run)?;
        let mut out = Vec::with_capacity((row * rows * depth) as usize);
        for y in 0..(rows * depth) as usize {
            let at = y * pitch as usize;
            out.extend_from_slice(data.get(at..at + row as usize)?);
        }
        Some((row, rows * depth, out))
    }

    fn read_buffer(&mut self, buffer: &w::Buffer) -> Option<Vec<u8>> {
        if run_overdue(&self.run) {
            return None;
        }
        self.flush();
        if run_overdue(&self.run) {
            return None;
        }
        let dev = self.dev.as_ref()?;
        let rb = dev.device.create_buffer(&w::BufferDescriptor {
            label: Some("read-back"),
            size: buffer.size(),
            usage: w::BufferUsages::COPY_DST | w::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = dev
            .device
            .create_command_encoder(&w::CommandEncoderDescriptor::default());
        enc.copy_buffer_to_buffer(buffer, 0, &rb, 0, buffer.size());
        if run_overdue(&self.run) {
            return None;
        }
        let index = dev.queue.submit([enc.finish()]);
        map_read(&dev.device, &rb, index, &self.run)
    }

    /// Keeps the oldest render submission tracked until the GPU confirms completion.
    fn limit_in_flight(&mut self) -> bool {
        if self.in_flight.len() <= FRAMES_AHEAD {
            return true;
        }
        let (Some(dev), Some(oldest)) = (&self.dev, self.in_flight.front()) else {
            return false;
        };
        let completed = {
            let _span = crate::perf::span(crate::perf::Kind::GfxPollWait);
            wait_for_submission(&dev.device, oldest, &self.run)
        };
        if !completed {
            return false;
        }
        self.in_flight.pop_front();
        true
    }

    /// The window's surface, configured for the window's size and the
    /// game's sync interval.
    fn configure(&mut self) -> bool {
        let Some(win) = self.window.clone() else {
            return false;
        };
        let sync = self.sync;
        // in VR the headset paces the frames: no FFX_HOST_WGPU_PRESENT mode
        // (fifo would tie them to the monitor) for the desktop mirror
        let vr = self.xr_running();
        let Some(dev) = self.dev.as_mut() else {
            return false;
        };
        let Some(surface) = &dev.surface else {
            return false;
        };
        let (ww, wh) = win.size();
        if ww == 0 || wh == 0 || dev.present.device_lost() {
            return false;
        }
        // asked once per configuration, not per frame
        if dev.config.is_none() || dev.present.caps.is_none() {
            dev.present.caps = Some(surface.get_capabilities(&dev.adapter));
        }
        let Some(caps) = dev.present.caps.as_ref() else {
            return false;
        };
        let asked = if vr { None } else { dev.present.asked };
        let mode = present::mode(sync, asked, &caps.present_modes);
        let want = dev
            .config
            .as_ref()
            .is_none_or(|c| c.width != ww || c.height != wh || c.present_mode != mode);
        if !want {
            return true;
        }
        let Some(&format) = caps
            .formats
            .iter()
            .find(|f| {
                matches!(
                    f,
                    w::TextureFormat::Bgra8Unorm | w::TextureFormat::Rgba8Unorm
                )
            })
            .or_else(|| caps.formats.first())
        else {
            return false;
        };
        let config = w::SurfaceConfiguration {
            usage: dev.present.usage(),
            format,
            color_space: w::SurfaceColorSpace::Auto,
            width: ww,
            height: wh,
            present_mode: mode,
            desired_maximum_frame_latency: present::latency(mode),
            alpha_mode: present::alpha_mode(&caps.alpha_modes),
            view_formats: vec![],
        };
        surface.configure(&dev.device, &config);
        dev.present.note(&config, sync, &dev.info);
        crate::hardstop::set_gfx(&dev.info, ww, wh);
        dev.config = Some(config);
        if dev.blit.as_ref().is_none_or(|b| b.0 != format) {
            dev.blit = Some(make_blit(&dev.device, format));
        }
        true
    }

    /// Whether an `OpenXR` session shows the frames.
    #[cfg_attr(not(feature = "xr"), allow(clippy::unused_self))]
    fn xr_running(&self) -> bool {
        #[cfg(feature = "xr")]
        {
            self.dev
                .as_ref()
                .and_then(|d| d.xr.as_ref())
                .is_some_and(xr::Xr::running)
        }
        #[cfg(not(feature = "xr"))]
        false
    }

    /// With `FFX_HOST_SWF_TRACE`, a line of the process's private bytes and
    /// this device's memory every 5 seconds (the map-change soak's
    /// diagnostic, beside the stage's own lines).
    fn trace_memory(&mut self) {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
        if !*ON.get_or_init(|| std::env::var_os("FFX_HOST_SWF_TRACE").is_some()) {
            return;
        }
        let now = std::time::Instant::now();
        let Ok(mut last) = LAST.lock() else { return };
        if last.is_some_and(|t| now.duration_since(t).as_secs() < 5) {
            return;
        }
        *last = Some(now);
        let Some(dev) = self.dev.as_ref() else { return };
        let a = dev.device.generate_allocator_report();
        crate::log::note(&format!(
            "gfx-trace: private {} MB, wgpu used {} MB reserved {} MB, {} objects, presents {}",
            crate::perf::private_mb(),
            a.as_ref().map_or(0, |a| a.total_allocated_bytes >> 20),
            a.as_ref().map_or(0, |a| a.total_reserved_bytes >> 20),
            self.objects.len(),
            self.epoch,
        ));
    }

    /// Shows the back buffer on the window and returns the blit submission.
    fn show(&mut self) -> Option<w::SubmissionIndex> {
        if run_overdue(&self.run) {
            return None;
        }
        if !self.configure() {
            if !run_overdue(&self.run) {
                self.surface_idle();
            }
            return None;
        }
        if run_overdue(&self.run) {
            return None;
        }
        let back = self.back.clone()?;
        let dev = self.dev.as_ref()?;
        let surface = dev.surface.as_ref()?;
        let (_, pipeline, bgl, sampler) = dev.blit.as_ref()?;
        let fit = if dev.present.aspect_fit {
            dev.config.as_ref().and_then(|config| {
                super::present_viewport::Viewport::fit(
                    (back.width(), back.height()),
                    (config.width, config.height),
                )
            })
        } else {
            None
        };
        let acquired = surface.get_current_texture();
        if run_overdue(&self.run) {
            return None;
        }
        let frame = match acquired {
            w::CurrentSurfaceTexture::Success(t) | w::CurrentSurfaceTexture::Suboptimal(t) => t,
            w::CurrentSurfaceTexture::Outdated => {
                self.surface_stale(false);
                return None;
            }
            w::CurrentSurfaceTexture::Lost => {
                self.surface_stale(true);
                return None;
            }
            // a timeout, an occluded surface, a validation error (noted)
            _ => {
                self.surface_idle();
                return None;
            }
        };
        let src = back.create_view(&w::TextureViewDescriptor {
            format: Some(back.format().remove_srgb_suffix()),
            ..Default::default()
        });
        let dst = frame
            .texture
            .create_view(&w::TextureViewDescriptor::default());
        let bg = dev.device.create_bind_group(&w::BindGroupDescriptor {
            label: None,
            layout: bgl,
            entries: &[
                w::BindGroupEntry {
                    binding: 0,
                    resource: w::BindingResource::TextureView(&src),
                },
                w::BindGroupEntry {
                    binding: 1,
                    resource: w::BindingResource::Sampler(sampler),
                },
            ],
        });
        let mut enc = dev
            .device
            .create_command_encoder(&w::CommandEncoderDescriptor {
                label: Some("present"),
            });
        {
            let mut rp = enc.begin_render_pass(&w::RenderPassDescriptor {
                label: Some("present"),
                color_attachments: &[Some(w::RenderPassColorAttachment {
                    view: &dst,
                    depth_slice: None,
                    resolve_target: None,
                    ops: w::Operations {
                        load: w::LoadOp::Clear(w::Color::BLACK),
                        store: w::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            rp.set_pipeline(pipeline);
            rp.set_bind_group(0, &bg, &[]);
            if let Some(fit) = fit {
                rp.set_viewport(fit.x, fit.y, fit.width, fit.height, 0.0, 1.0);
            }
            rp.draw(0..3, 0..1);
        }
        if run_overdue(&self.run) {
            return None;
        }
        let index = dev.queue.submit([enc.finish()]);
        dev.present
            .shown(&dev.device, &dev.queue, &frame.texture, &self.run);
        if !run_overdue(&self.run) {
            dev.queue.present(frame);
        }
        Some(index)
    }
}

fn run_overdue(run: &Weak<Shared>) -> bool {
    run.upgrade().is_some_and(|shared| shared.overdue())
}

fn wait_for_submission(device: &w::Device, index: &w::SubmissionIndex, run: &Weak<Shared>) -> bool {
    retry_gpu_wait(
        || run_overdue(run),
        || {
            device.poll(w::PollType::Wait {
                submission_index: Some(index.clone()),
                timeout: Some(GPU_WAIT_SLICE),
            })
        },
    )
}

fn retry_gpu_wait(
    mut overdue: impl FnMut() -> bool,
    mut poll: impl FnMut() -> Result<w::PollStatus, w::PollError>,
) -> bool {
    while !overdue() {
        match poll() {
            Ok(w::PollStatus::QueueEmpty | w::PollStatus::WaitSucceeded) => return true,
            Err(w::PollError::Timeout) => continue,
            result => {
                crate::log::note(&format!("wgpu: unexpected GPU wait result: {result:?}"));
                return false;
            }
        }
    }
    false
}

/// Maps `buffer` for reading and copies it out.
fn map_read(
    device: &w::Device,
    buffer: &w::Buffer,
    index: w::SubmissionIndex,
    run: &Weak<Shared>,
) -> Option<Vec<u8>> {
    let slice = buffer.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(w::MapMode::Read, move |r| {
        let _ = tx.send(r.is_ok());
    });
    // A completed native wait also runs the mapping callback.
    let data = if wait_for_submission(device, &index, run)
        && !run_overdue(run)
        && rx.try_recv() == Ok(true)
    {
        slice.get_mapped_range().ok().map(|mapped| mapped.to_vec())
    } else {
        None
    };
    buffer.unmap();
    data
}

fn view_dimension(d: Dim) -> w::TextureViewDimension {
    match d {
        Dim::TextureCube => w::TextureViewDimension::Cube,
        Dim::Texture3D => w::TextureViewDimension::D3,
        Dim::Texture1D => w::TextureViewDimension::D1,
        _ => w::TextureViewDimension::D2,
    }
}

fn group_layout(
    device: &w::Device,
    shader: &wgsl::Shader,
    visibility: w::ShaderStages,
    dynamic: bool,
) -> w::BindGroupLayout {
    let mut entries = Vec::new();
    for &(slot, size) in &shader.buffers {
        entries.push(w::BindGroupLayoutEntry {
            binding: slot,
            visibility,
            ty: w::BindingType::Buffer {
                ty: w::BufferBindingType::Uniform,
                has_dynamic_offset: dynamic,
                min_binding_size: w::BufferSize::new(u64::from(size.max(16)).next_multiple_of(16)),
            },
            count: None,
        });
    }
    for t in &shader.textures {
        let sample_type = match t.kind {
            TextureKind::Float => w::TextureSampleType::Float { filterable: true },
            TextureKind::Multisampled => w::TextureSampleType::Float { filterable: false },
            TextureKind::Uint => w::TextureSampleType::Uint,
            TextureKind::Sint => w::TextureSampleType::Sint,
            TextureKind::Depth | TextureKind::MultisampledDepth => w::TextureSampleType::Depth,
        };
        entries.push(w::BindGroupLayoutEntry {
            binding: wgsl::TEXTURE_BINDING + t.slot,
            visibility,
            ty: w::BindingType::Texture {
                sample_type,
                view_dimension: view_dimension(t.dim),
                multisampled: t.kind.is_multisampled(),
            },
            count: None,
        });
    }
    for &(slot, comparison) in &shader.samplers {
        entries.push(w::BindGroupLayoutEntry {
            binding: wgsl::SAMPLER_BINDING + slot,
            visibility,
            ty: w::BindingType::Sampler(if comparison {
                w::SamplerBindingType::Comparison
            } else {
                w::SamplerBindingType::Filtering
            }),
            count: None,
        });
    }
    device.create_bind_group_layout(&w::BindGroupLayoutDescriptor {
        label: None,
        entries: &entries,
    })
}

/// `format` cut down to `room` bytes (0: no limit), keeping its type.
fn shrink_format(format: w::VertexFormat, room: u32) -> w::VertexFormat {
    use w::VertexFormat as V;
    if room == 0 || format.size() <= u64::from(room) {
        return format;
    }
    match (format, room) {
        (V::Float32x4 | V::Float32x3, 8..) => V::Float32x2,
        (V::Float32x4 | V::Float32x3 | V::Float32x2, 4..) => V::Float32,
        (V::Uint32x4 | V::Uint32x3, 8..) => V::Uint32x2,
        (V::Uint32x4 | V::Uint32x3 | V::Uint32x2, 4..) => V::Uint32,
        (V::Float16x4, 4..) => V::Float16x2,
        (V::Unorm16x4, 4..) => V::Unorm16x2,
        _ => format,
    }
}

/// The present pass: the back buffer stretched over the surface, linear.
fn make_blit(
    device: &w::Device,
    format: w::TextureFormat,
) -> (
    w::TextureFormat,
    w::RenderPipeline,
    w::BindGroupLayout,
    w::Sampler,
) {
    make_blit_to(device, format, false)
}

/// The same with the alpha kept (`GenerateMips`).
fn make_blit_to(
    device: &w::Device,
    format: w::TextureFormat,
    alpha: bool,
) -> (
    w::TextureFormat,
    w::RenderPipeline,
    w::BindGroupLayout,
    w::Sampler,
) {
    let module = device.create_shader_module(w::ShaderModuleDescriptor {
        label: Some("present"),
        source: w::ShaderSource::Wgsl(
            "@group(0) @binding(0) var t: texture_2d<f32>;\n\
             @group(0) @binding(1) var s: sampler;\n\
             struct V { @builtin(position) p: vec4<f32>, @location(0) uv: vec2<f32> }\n\
             @vertex fn vs(@builtin(vertex_index) i: u32) -> V {\n\
             let x = f32((i << 1u) & 2u); let y = f32(i & 2u);\n\
             var o: V; o.p = vec4<f32>(x * 2.0 - 1.0, 1.0 - y * 2.0, 0.0, 1.0); o.uv = vec2<f32>(x, y); return o; }\n\
             @fragment fn fs(v: V) -> @location(0) vec4<f32> {\n\
             return textureSampleLevel(t, s, v.uv, 0.0); }\n"
                .replace("return textureSampleLevel(t, s, v.uv, 0.0);", if alpha { "return textureSampleLevel(t, s, v.uv, 0.0);" } else { "return vec4<f32>(textureSampleLevel(t, s, v.uv, 0.0).rgb, 1.0);" })
                .into(),
        ),
    });
    let bgl = device.create_bind_group_layout(&w::BindGroupLayoutDescriptor {
        label: None,
        entries: &[
            w::BindGroupLayoutEntry {
                binding: 0,
                visibility: w::ShaderStages::FRAGMENT,
                ty: w::BindingType::Texture {
                    sample_type: w::TextureSampleType::Float { filterable: true },
                    view_dimension: w::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            w::BindGroupLayoutEntry {
                binding: 1,
                visibility: w::ShaderStages::FRAGMENT,
                ty: w::BindingType::Sampler(w::SamplerBindingType::Filtering),
                count: None,
            },
        ],
    });
    let layout = device.create_pipeline_layout(&w::PipelineLayoutDescriptor {
        label: None,
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: 0,
    });
    let pipeline = device.create_render_pipeline(&w::RenderPipelineDescriptor {
        label: Some("present"),
        layout: Some(&layout),
        vertex: w::VertexState {
            module: &module,
            entry_point: Some("vs"),
            compilation_options: w::PipelineCompilationOptions::default(),
            buffers: &[],
        },
        primitive: w::PrimitiveState::default(),
        depth_stencil: None,
        multisample: w::MultisampleState::default(),
        fragment: Some(w::FragmentState {
            module: &module,
            entry_point: Some("fs"),
            compilation_options: w::PipelineCompilationOptions::default(),
            targets: &[Some(w::ColorTargetState {
                format,
                blend: None,
                write_mask: w::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    });
    let sampler = device.create_sampler(&w::SamplerDescriptor {
        mag_filter: w::FilterMode::Linear,
        min_filter: w::FilterMode::Linear,
        ..Default::default()
    });
    (format, pipeline, bgl, sampler)
}

fn put(out: &mut [u8], at: usize, b: &[u8]) {
    let n = b.len().min(out.len().saturating_sub(at));
    out[at..at + n].copy_from_slice(&b[..n]);
}

/// Resolves a windowed resize. `None` keeps the current buffer, including
/// when a minimized surface has a zero physical extent.
fn windowed_resize_extent(
    requested: (u32, u32),
    surface: (u32, u32),
    fixed: Option<(u32, u32)>,
) -> Option<(u32, u32)> {
    if fixed.is_some()
        && (surface.0 == 0 || surface.1 == 0)
        && (requested.0 == 0 || requested.1 == 0)
    {
        return None;
    }
    let (fallback_w, fallback_h) = fixed.unwrap_or(surface);
    let size = (
        if requested.0 == 0 {
            fallback_w
        } else {
            requested.0
        },
        if requested.1 == 0 {
            fallback_h
        } else {
            requested.1
        },
    );
    (size.0 != 0 && size.1 != 0).then_some(size)
}

impl Backend for Wgpu {
    fn attach_run(&mut self, shared: &Arc<Shared>) {
        self.run = Arc::downgrade(shared);
    }

    fn name(&self) -> &'static str {
        "wgpu"
    }

    fn create_device(&mut self, desc: &SwapChainDesc, _flags: u32) -> u32 {
        match self.open(desc) {
            Ok(()) => S_OK,
            Err(e) => {
                self.fail(e);
                // DXGI_ERROR_UNSUPPORTED
                0x887a_0004
            }
        }
    }

    fn back_buffer(&mut self, id: u32) -> u32 {
        if self.objects.contains_key(&id) {
            return S_OK;
        }
        self.back_buffer = id;
        // the swap chain's description as a texture: render target and
        // shader resource, the game's size (1920 x 1080 when it gives
        // none, as the D3D11 back end's offscreen buffer)
        let sc = SwapChainDesc(self.swap_desc);
        let mut d = sc.back_buffer();
        if d[0] == 0 || d[1] == 0 {
            let (ww, wh) = self
                .fixed_client_size()
                .unwrap_or_else(|| self.window.as_ref().map_or((1920, 1080), |w| w.size()));
            if d[0] == 0 {
                d[0] = if ww == 0 { 1920 } else { ww };
            }
            if d[1] == 0 {
                d[1] = if wh == 0 { 1080 } else { wh };
            }
        }
        if d[4] == 0 {
            d[4] = 28;
        }
        d[8] |= 0x28;
        let r = self.make_texture(id, 2, &d, &[]);
        if let Some(Obj::Tex(t)) = self.objects.get(&id) {
            self.back = Some(t.texture.clone());
        }
        r
    }

    fn resize_buffers(
        &mut self,
        id: u32,
        width: u32,
        height: u32,
        format: u32,
    ) -> Option<(u32, u32)> {
        // With no window, a zero dimension retains the current back buffer's
        // size. Before the first GetBuffer, use the swap-chain description or
        // the same defaults GetBuffer uses for missing dimensions.
        let (w, h) = if let Some(window) = &self.window {
            let Some(size) =
                windowed_resize_extent((width, height), window.size(), self.fixed_client_size())
            else {
                // A minimized surface stays absent. Keep the logical buffer
                // for a later restore rather than recreating it at this size.
                return Some((self.swap_desc[0], self.swap_desc[1]));
            };
            size
        } else {
            let (ww, wh) = self.back_buffer_size().unwrap_or_else(|| {
                let [w, h, ..] = self.swap_desc;
                (if w == 0 { 1920 } else { w }, if h == 0 { 1080 } else { h })
            });
            let w = if width == 0 { ww } else { width };
            let h = if height == 0 { wh } else { height };
            if w == 0 || h == 0 {
                // minimised: keep the buffer (DXGI keeps a size of at least 1)
                return Some((self.swap_desc[0], self.swap_desc[1]));
            }
            (w, h)
        };
        self.swap_desc[0] = w;
        self.swap_desc[1] = h;
        if format != 0 {
            self.swap_desc[4] = format;
        }
        // the old buffer goes; the game's next GetBuffer makes the new one
        // (DXGI requires every reference to it released before the call)
        if id == self.back_buffer {
            self.release(id);
            self.back = None;
        }
        if self.fixed_client_size().is_some() {
            crate::window::update_fixed_client_size(self.swap_desc[11], (w, h));
        }
        Some((w, h))
    }

    fn create(&mut self, id: u32, what: &Create<'_>) -> u32 {
        if self.dev.is_none() {
            return E_FAIL;
        }
        match what {
            Create::Buffer { desc, init } => self.make_buffer(id, *desc, *init),
            Create::Texture { dims, desc, init } => self.make_texture(id, *dims, desc, init),
            Create::View {
                class,
                resource,
                desc,
            } => self.make_view(id, *class, *resource, *desc),
            Create::Shader { stage, bytecode } => {
                if !matches!(stage, b'v' | b'p') {
                    self.fail(format!("a {} shader", *stage as char));
                }
                self.objects.insert(
                    id,
                    Obj::Shader(ShaderObj {
                        bytecode: Arc::from(*bytecode),
                        hash: ffx_dxbc::hash(bytecode),
                    }),
                );
                S_OK
            }
            Create::Layout { elements, .. } => {
                let key = self.intern(4, format!("{elements:?}").as_bytes());
                self.objects.insert(id, Obj::Layout(elements.to_vec(), key));
                S_OK
            }
            Create::State { kind, desc } => {
                let k = match kind {
                    StateKind::Blend => 0,
                    StateKind::Depth => 1,
                    StateKind::Raster => 2,
                    StateKind::Sampler => 3,
                };
                let key = self.intern(k, desc);
                self.objects
                    .insert(id, Obj::State(*kind, desc.to_vec(), key));
                S_OK
            }
            Create::Query(q) => {
                self.queries.insert(id, q[0]);
                self.objects.insert(id, Obj::Query);
                S_OK
            }
        }
    }

    fn release(&mut self, id: u32) {
        match self.objects.remove(&id) {
            Some(Obj::Tex(t)) => {
                if let Some(c) = self.depth_copies.remove(&t.serial) {
                    self.purge_bind_groups(c.2);
                }
                // views the game still holds keep the texture alive: their
                // groups go with it
                if !self.bind_index.is_empty() {
                    let views: Vec<u64> = self
                        .objects
                        .values()
                        .filter_map(|o| match o {
                            Obj::View(v) if v.tex_serial == t.serial => Some(v.serial),
                            _ => None,
                        })
                        .collect();
                    for v in views {
                        self.purge_bind_groups(v);
                    }
                }
            }
            Some(Obj::View(v)) => self.purge_bind_groups(v.serial),
            _ => {}
        }
        self.queries.remove(&id);
    }

    fn op(&mut self, op: &Op<'_>) {
        // the state setters only store a word or two: no span of their own
        let _perf = match op {
            Op::Draw(..) => Some(crate::perf::span(crate::perf::Kind::GfxDraw)),
            Op::ClearTarget(..)
            | Op::ClearDepth(..)
            | Op::Copy(..)
            | Op::Resolve(..)
            | Op::CopyRegion(..)
            | Op::Update(..)
            | Op::Unmapped(..)
            | Op::Flush => Some(crate::perf::span(crate::perf::Kind::GfxOp)),
            _ => None,
        };
        let b = &mut self.bound;
        let stage = |s: u8| match s {
            b'v' => Some(0usize),
            b'p' => Some(1),
            _ => None,
        };
        match op {
            Op::InputLayout(l) => b.layout = *l,
            Op::VertexBuffers(start, bufs, strides, offsets) => {
                for (i, &id) in bufs.iter().enumerate() {
                    if let Some(slot) = b.vertex.get_mut(*start as usize + i) {
                        *slot = (
                            id,
                            strides.get(i).copied().unwrap_or(0),
                            offsets.get(i).copied().unwrap_or(0),
                        );
                    }
                }
            }
            Op::IndexBuffer(id, f, o) => b.index = (*id, *f, *o),
            Op::Topology(t) => b.topology = *t,
            Op::Shader(s, id) => match s {
                b'v' => b.vs = *id,
                b'p' => b.ps = *id,
                b'g' => b.gs = *id,
                _ => {}
            },
            Op::ConstantBuffers(s, start, bufs, ranges) => {
                if let Some(g) = stage(*s) {
                    for (i, &id) in bufs.iter().enumerate() {
                        let range = ranges.map_or((0, 0), |(f, n)| {
                            (
                                f.get(i).copied().unwrap_or(0),
                                n.get(i).copied().unwrap_or(0),
                            )
                        });
                        if let Some(slot) = b.cb[g].get_mut(*start as usize + i) {
                            *slot = (id, range.0, range.1);
                        }
                    }
                }
            }
            Op::Resources(s, start, views) => {
                if let Some(g) = stage(*s) {
                    for (i, &id) in views.iter().enumerate() {
                        if let Some(slot) = b.srv[g].get_mut(*start as usize + i) {
                            *slot = id;
                        }
                    }
                }
            }
            Op::Samplers(s, start, samplers) => {
                if let Some(g) = stage(*s) {
                    for (i, &id) in samplers.iter().enumerate() {
                        if let Some(slot) = b.sampler[g].get_mut(*start as usize + i) {
                            *slot = id;
                        }
                    }
                }
            }
            Op::Targets(views, dsv) => {
                b.rtv = [0; 8];
                for (slot, &v) in b.rtv.iter_mut().zip(views.iter()) {
                    *slot = v;
                }
                b.dsv = *dsv;
            }
            Op::Blend(s, f, m) => {
                b.blend = *s;
                b.blend_factor = *f;
                b.sample_mask = *m;
            }
            Op::Depth(s, r) => {
                b.depth = *s;
                b.stencil_ref = *r;
            }
            Op::Raster(s) => b.raster = *s,
            Op::Viewports(v) => {
                if let Some(v) = v.first() {
                    b.viewport = *v;
                }
            }
            Op::Scissors(v) => {
                if let Some(v) = v.first() {
                    b.scissor = *v;
                }
            }
            Op::Draw(kind, p) => self.draw(*kind, *p),
            Op::ClearTarget(v, c) => self.clear_target(*v, *c),
            Op::ClearDepth(v, f, d, s) => self.clear_depth(*v, *f, *d, *s),
            Op::Copy(d, s) => self.copy(*d, *s),
            Op::Resolve(a) => self.resolve(*a),
            Op::CopyRegion(a, bx) => self.copy_region(*a, *bx),
            Op::Update(id, sub, bx, data, row, depth) => match self.objects.get(id) {
                Some(Obj::Buf(_)) => {
                    let off = bx.map_or(0, |b| b[0]);
                    self.write_buffer(*id, off, data);
                }
                Some(Obj::Tex(_)) => self.write_texture(*id, *sub, *bx, data, *row, *depth),
                _ => {}
            },
            Op::Unmapped(id, sub, row, depth, data, spans) => match self.objects.get(id) {
                Some(Obj::Buf(_)) => match spans {
                    Some(spans) => {
                        for &(off, n) in *spans {
                            let (o, n) = (off as usize, n as usize);
                            if let Some(bytes) = data.get(o..o + n) {
                                let bytes = bytes.to_vec();
                                self.write_buffer(*id, off, &bytes);
                            }
                        }
                    }
                    None => self.write_buffer(*id, 0, data),
                },
                Some(Obj::Tex(_)) => self.write_texture(*id, *sub, None, data, *row, *depth),
                _ => {}
            },
            Op::Begin(_) | Op::End(_) => {}
            Op::GenerateMips(v) => self.generate_mips(*v),
            Op::ClearState => self.bound = Bound::default(),
            Op::Flush => {
                self.flush();
            }
        }
    }

    fn read(&mut self, id: u32, sub: u32, row: u32, out: &mut [u8]) -> bool {
        let _span = crate::perf::span(crate::perf::Kind::GfxRead);
        match self.objects.get(&id) {
            Some(Obj::Buf(b)) => {
                if let Some(s) = &b.shadow
                    && b.buffer.is_none()
                {
                    put(out, 0, s);
                    return true;
                }
                let Some(buffer) = b.buffer.clone() else {
                    return false;
                };
                match self.read_buffer(&buffer) {
                    Some(data) => {
                        put(out, 0, &data);
                        true
                    }
                    None => false,
                }
            }
            Some(Obj::Tex(t)) => {
                if t.desc.samples > 1 || t.format.is_depth_stencil_format() {
                    return false;
                }
                let (texture, format, d) = (t.texture.clone(), t.format, t.desc);
                let (mip, layer) = if d.dims == 3 {
                    (sub, 0)
                } else {
                    (sub % d.mips, sub / d.mips)
                };
                let Some((tight, rows, data)) = self.read_back(&texture, format, mip, layer) else {
                    return false;
                };
                let row = if row == 0 { tight } else { row } as usize;
                for y in 0..rows as usize {
                    let src = &data[y * tight as usize..(y + 1) * tight as usize];
                    put(out, y * row, &src[..src.len().min(row)]);
                }
                true
            }
            _ => false,
        }
    }

    fn query_data(&mut self, id: u32, out: &mut [u8]) -> u32 {
        out.fill(0);
        match self.queries.get(&id) {
            // EVENT: done (the commands before it are submitted)
            Some(0) => {
                self.flush();
                put(out, 0, &1u32.to_le_bytes());
            }
            // TIMESTAMP: a 1 GHz clock, a millisecond a query
            Some(2) => {
                self.clock += 1_000_000;
                put(out, 0, &self.clock.to_le_bytes());
            }
            // TIMESTAMP_DISJOINT: 1 GHz, not disjoint
            Some(3) => put(out, 0, &1_000_000_000u64.to_le_bytes()),
            Some(_) => {}
            None => return E_FAIL,
        }
        let _ = S_FALSE;
        S_OK
    }

    fn xr_present(&mut self, frame: &crate::xr::Frame) {
        #[cfg(feature = "xr")]
        {
            if self.dev.as_ref().is_none_or(|d| d.xr.is_none()) {
                return;
            }
            // the frame's commands go first: the swapchains copy its results
            self.flush();
            let tex = |id: u32| match self.objects.get(&id) {
                Some(Obj::Tex(t)) => Some(t.texture.clone()),
                _ => None,
            };
            let world = frame.world.and_then(tex);
            let Some(ui) = tex(frame.ui) else {
                return;
            };
            let Some(dev) = self.dev.as_mut() else {
                return;
            };
            let (device, queue) = (dev.device.clone(), dev.queue.clone());
            let ended = dev.xr.as_mut().is_some_and(|x| {
                x.present(&device, &queue, world.as_ref(), &ui, frame.view);
                x.ended()
            });
            if ended {
                // the runtime ended VR: the session goes, the game stays
                let _ = device.poll(w::PollType::Wait {
                    submission_index: None,
                    timeout: None,
                });
                dev.xr = None;
            }
        }
        #[cfg(not(feature = "xr"))]
        let _ = frame;
    }

    fn present(&mut self, sync: u32, _flags: u32) -> u32 {
        self.frame_end();
        // in VR the headset paces the frames (xrWaitFrame), not the window
        self.sync = if self.xr_running() { 0 } else { sync };
        if !self.limit_in_flight() || run_overdue(&self.run) {
            return E_FAIL;
        }
        let Some(index) = self.flush() else {
            return S_OK;
        };
        let last = {
            let _span = crate::perf::span(crate::perf::Kind::GfxShow);
            self.show().unwrap_or(index)
        };
        self.in_flight.push_back(last);
        if !self.limit_in_flight() || run_overdue(&self.run) {
            return E_FAIL;
        }
        if let Some(dev) = self.dev.as_ref() {
            let _span = crate::perf::span(crate::perf::Kind::GfxPoll);
            let _ = dev.device.poll(w::PollType::Poll);
        }
        self.trace_memory();
        S_OK
    }

    fn back_buffer_size(&self) -> Option<(u32, u32)> {
        self.back.as_ref().map(|t| (t.width(), t.height()))
    }

    fn preserves_present_aspect(&self) -> bool {
        self.dev.as_ref().is_some_and(|dev| dev.present.aspect_fit)
    }

    fn back_buffer_image(&mut self) -> Option<(u32, u32, Vec<u8>)> {
        let back = self.back.clone()?;
        let format = back.format();
        let (row, rows, mut data) = self.read_back(&back, format, 0, 0)?;
        let wd = back.width();
        let mut out = Vec::with_capacity((wd * 4 * rows) as usize);
        for y in 0..rows as usize {
            out.extend_from_slice(&data[y * row as usize..y * row as usize + (wd * 4) as usize]);
        }
        data = out;
        if matches!(
            format,
            w::TextureFormat::Rgba8Unorm | w::TextureFormat::Rgba8UnormSrgb
        ) {
            for px in data.as_chunks_mut::<4>().0 {
                px.swap(0, 2);
            }
        }
        Some((wd, back.height(), data))
    }

    fn read_texture(&mut self, id: u32, desc: &[u32; 11]) -> Option<Vec<Subresource>> {
        let Some(Obj::Tex(t)) = self.objects.get(&id) else {
            return None;
        };
        if desc[5] > 1 || t.desc.samples > 1 || t.format.is_depth_stencil_format() {
            return Some(Vec::new());
        }
        let (texture, format) = (t.texture.clone(), t.format);
        let (mips, slices) = (
            desc[2].max(1).min(texture.mip_level_count()),
            desc[3].max(1),
        );
        let mut out = Vec::new();
        for slice in 0..slices {
            for mip in 0..mips {
                let Some((row, _, data)) = self.read_back(&texture, format, mip, slice) else {
                    return Some(out);
                };
                out.push(Subresource {
                    row_pitch: row,
                    data,
                });
            }
        }
        Some(out)
    }

    fn object(&self, id: u32) -> Option<usize> {
        // Direct3D 11 hands out one state object for the descriptions it
        // counts as the same; the interned key does the same here
        match self.objects.get(&id) {
            Some(Obj::State(_, _, key)) => Some(*key as usize),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_wait_checks_the_watchdog_before_retrying_a_timeout() {
        let mut deadlines = [false, true].into_iter();
        let mut results = [Err(w::PollError::Timeout)].into_iter();
        assert!(!retry_gpu_wait(
            || deadlines.next().expect("two deadline checks"),
            || results.next().expect("one GPU poll"),
        ));
        assert_eq!(deadlines.len(), 0);
        assert_eq!(results.len(), 0);
    }

    #[test]
    fn gpu_wait_retries_until_the_submission_has_completed() {
        for complete in [w::PollStatus::WaitSucceeded, w::PollStatus::QueueEmpty] {
            let mut deadlines = [false, false].into_iter();
            let mut results = [Err(w::PollError::Timeout), Ok(complete)].into_iter();
            assert!(retry_gpu_wait(
                || deadlines.next().expect("two deadline checks"),
                || results.next().expect("two GPU polls"),
            ));
            assert_eq!(deadlines.len(), 0);
            assert_eq!(results.len(), 0);
        }
    }

    #[test]
    fn an_overdue_gpu_wait_never_polls_the_device() {
        assert!(!retry_gpu_wait(
            || true,
            || panic!("overdue before polling")
        ));
    }

    #[test]
    fn windowed_resize_policy_keeps_fixed_extent_and_minimized_buffer() {
        let fixed = Some((3840, 2160));
        assert_eq!(
            windowed_resize_extent((0, 0), (1280, 720), fixed),
            Some((3840, 2160))
        );
        assert_eq!(
            windowed_resize_extent((800, 0), (1280, 720), fixed),
            Some((800, 2160))
        );
        assert_eq!(
            windowed_resize_extent((0, 900), (1280, 720), fixed),
            Some((3840, 900))
        );
        assert_eq!(
            windowed_resize_extent((800, 600), (0, 0), fixed),
            Some((800, 600))
        );
        assert_eq!(windowed_resize_extent((800, 0), (0, 0), fixed), None);
        assert_eq!(windowed_resize_extent((0, 0), (0, 0), fixed), None);
        assert_eq!(
            windowed_resize_extent((0, 0), (1280, 720), None),
            Some((1280, 720))
        );
        assert_eq!(windowed_resize_extent((0, 0), (0, 0), None), None);
    }

    /// A device on any adapter (lavapipe on a machine without a GPU);
    /// `None` skips the test where there is none.
    fn device() -> Option<Wgpu> {
        device_in(None)
    }

    /// The same, with the disk caches in `dir` (none: not used).
    fn device_in(dir: Option<std::path::PathBuf>) -> Option<Wgpu> {
        device_with(dir, None)
    }

    /// The same, with the warm-up worker on or off (none: as the
    /// environment says).
    fn device_with(dir: Option<std::path::PathBuf>, warmup: Option<bool>) -> Option<Wgpu> {
        let mut g = Wgpu::new(None);
        g.cache_dir = dir;
        g.warmup = warmup;
        let mut desc = [0u32; 15];
        desc[0] = 16;
        desc[1] = 8;
        desc[4] = 28;
        desc[7] = 1;
        desc[9] = 0x20;
        (g.create_device(&SwapChainDesc(desc), 0) == S_OK).then_some(g)
    }

    #[test]
    fn a_cleared_back_buffer_reads_back_as_bgra() {
        let Some(mut g) = device() else {
            eprintln!("no wgpu adapter: skipped");
            return;
        };
        assert_eq!(g.back_buffer(1), S_OK);
        let rtv = Create::View {
            class: class::RTV,
            resource: 1,
            desc: None,
        };
        assert_eq!(g.create(2, &rtv), S_OK);
        g.op(&Op::ClearTarget(2, [1.0, 0.0, 0.0, 1.0]));
        let (w, h, px) = g.back_buffer_image().expect("an image");
        assert_eq!((w, h), (16, 8));
        assert_eq!(&px[..4], &[0, 0, 255, 255]);
        assert!(g.problems().is_empty(), "{:?}", g.problems());
    }

    #[test]
    fn offscreen_resize_updates_the_texture_and_its_readback() {
        let Some(mut g) = device() else {
            eprintln!("no wgpu adapter: skipped");
            return;
        };
        assert_eq!(g.back_buffer(1), S_OK);
        assert_eq!(g.back_buffer_size(), Some((16, 8)));

        assert_eq!(g.resize_buffers(1, 3840, 2160, 0), Some((3840, 2160)));
        assert_eq!(g.back_buffer_size(), None);
        assert_eq!(g.back_buffer(1), S_OK);
        assert_eq!(g.back_buffer_size(), Some((3840, 2160)));
        assert_eq!(
            g.create(
                2,
                &Create::View {
                    class: class::RTV,
                    resource: 1,
                    desc: None,
                },
            ),
            S_OK
        );
        g.op(&Op::ClearTarget(2, [1.0, 0.0, 0.0, 1.0]));
        let (w, h, pixels) = g.back_buffer_image().expect("a resized image");
        assert_eq!((w, h, pixels.len()), (3840, 2160, 3840 * 2160 * 4));
        assert_eq!(&pixels[..4], &[0, 0, 255, 255]);
        g.release(2);

        assert_eq!(g.resize_buffers(1, 32, 0, 87), Some((32, 2160)));
        assert_eq!(g.resize_buffers(1, 0, 18, 0), Some((32, 18)));
        assert_eq!(g.back_buffer(1), S_OK);
        assert_eq!(g.back_buffer_size(), Some((32, 18)));
        assert_eq!(
            g.back.as_ref().unwrap().format(),
            w::TextureFormat::Bgra8Unorm
        );
        assert!(g.problems().is_empty(), "{:?}", g.problems());
    }

    #[test]
    fn stale_back_buffer_view_does_not_touch_replacement() {
        let Some(mut g) = device() else {
            eprintln!("no wgpu adapter: skipped");
            return;
        };
        g.swap_desc[0] = 4;
        g.swap_desc[1] = 2;
        assert_eq!(g.back_buffer(1), S_OK);
        assert_eq!(
            g.create(
                2,
                &Create::View {
                    class: class::RTV,
                    resource: 1,
                    desc: None,
                },
            ),
            S_OK
        );
        let old_serial = g.view(2).expect("the old back-buffer view").tex_serial;

        assert_eq!(g.resize_buffers(1, 2, 1, 0), Some((2, 1)));
        assert_eq!(g.back_buffer(1), S_OK);
        assert_eq!(g.back_buffer_size(), Some((2, 1)));
        assert_eq!(
            g.create(
                3,
                &Create::View {
                    class: class::RTV,
                    resource: 1,
                    desc: None,
                },
            ),
            S_OK
        );
        let new_serial = g
            .view(3)
            .expect("the replacement back-buffer view")
            .tex_serial;
        assert_eq!(
            g.view(2).expect("the retained old view").tex_serial,
            old_serial
        );
        assert_ne!(old_serial, new_serial);
        assert_eq!(texture_epoch(&g, 1), 0);

        g.op(&Op::ClearTarget(2, [0.0; 4]));
        assert_eq!(
            texture_epoch(&g, 1),
            0,
            "the stale view must not touch the replacement texture"
        );
        g.op(&Op::ClearTarget(3, [0.0; 4]));
        assert_eq!(
            texture_epoch(&g, 1),
            g.epoch,
            "the replacement view must touch the replacement texture"
        );
        assert!(g.problems().is_empty(), "{:?}", g.problems());
    }

    #[test]
    fn offscreen_back_buffer_keeps_a_supplied_dimension() {
        let Some(mut g) = device() else {
            eprintln!("no wgpu adapter: skipped");
            return;
        };
        g.swap_desc[1] = 0;
        assert_eq!(g.back_buffer(1), S_OK);
        assert_eq!(g.back_buffer_size(), Some((16, 1080)));
        assert_eq!(g.resize_buffers(1, 0, 0, 0), Some((16, 1080)));
        assert_eq!(g.back_buffer(1), S_OK);
        assert_eq!(g.back_buffer_size(), Some((16, 1080)));
        assert!(g.problems().is_empty(), "{:?}", g.problems());
    }

    #[test]
    fn writes_between_copies_keep_their_order() {
        let Some(mut g) = device() else {
            eprintln!("no wgpu adapter: skipped");
            return;
        };
        // two 4 x 4 RGBA8 textures; a copy of the first, then a write to
        // it: the copy must see the bytes from before the write
        let desc = [4, 4, 1, 1, 28, 1, 0, 0, 0x8, 0, 0];
        let init = [(16, 0, vec![7u8; 64])];
        assert_eq!(
            g.create(
                10,
                &Create::Texture {
                    dims: 2,
                    desc: &desc,
                    init: &init
                }
            ),
            S_OK
        );
        assert_eq!(
            g.create(
                11,
                &Create::Texture {
                    dims: 2,
                    desc: &desc,
                    init: &[]
                }
            ),
            S_OK
        );
        g.op(&Op::Copy(11, 10));
        g.op(&Op::Update(10, 0, None, &[9u8; 64], 16, 0));
        let mut out = vec![0u8; 64];
        assert!(g.read(11, 0, 16, &mut out));
        assert!(out.iter().all(|&b| b == 7), "{out:?}");
        assert!(g.read(10, 0, 16, &mut out));
        assert!(out.iter().all(|&b| b == 9), "{out:?}");
    }

    /// `GenerateMips` (docs/host.md, "Not done" before): an 8 x 8 RGBA8
    /// target with four levels and the GENERATE_MIPS flag; the levels below
    /// the first are the 2 x 2 box of the one above (rounding within 2).
    #[test]
    fn generate_mips_fills_the_levels_below_the_first() {
        let Some(mut g) = device() else {
            eprintln!("no wgpu adapter: skipped");
            return;
        };
        let desc = [8, 8, 4, 1, 28, 1, 0, 0, 0x28, 0, 0x800];
        let px: Vec<u8> = (0..64u32)
            .flat_map(|i| {
                let (x, y) = (i % 8, i / 8);
                [
                    (x * 30) as u8,
                    (y * 30) as u8,
                    ((x + y) * 15) as u8,
                    (255 - x * 8) as u8,
                ]
            })
            .collect();
        let init = [(32, 0, px.clone())];
        assert_eq!(
            g.create(
                10,
                &Create::Texture {
                    dims: 2,
                    desc: &desc,
                    init: &init
                }
            ),
            S_OK
        );
        let srv = Create::View {
            class: class::SRV,
            resource: 10,
            desc: None,
        };
        assert_eq!(g.create(11, &srv), S_OK);
        g.op(&Op::GenerateMips(11));
        // the box of the level above, from the bytes read back
        let mut above = px;
        let mut side = 8usize;
        for sub in 1..4u32 {
            let half = side / 2;
            let mut want = vec![0u8; half * half * 4];
            for y in 0..half {
                for x in 0..half {
                    for c in 0..4 {
                        let at = |dx: usize, dy: usize| {
                            above[((2 * y + dy) * side + 2 * x + dx) * 4 + c] as u32
                        };
                        want[(y * half + x) * 4 + c] =
                            ((at(0, 0) + at(1, 0) + at(0, 1) + at(1, 1) + 2) / 4) as u8;
                    }
                }
            }
            let mut got = vec![0u8; want.len()];
            assert!(g.read(10, sub, (half * 4) as u32, &mut got));
            for (i, (a, b)) in got.iter().zip(&want).enumerate() {
                assert!(
                    a.abs_diff(*b) <= 2,
                    "level {sub} byte {i}: {a} against {b}\n{got:?}\n{want:?}"
                );
            }
            above = got;
            side = half;
        }
        assert!(g.problems().is_empty(), "{:?}", g.problems());
    }

    /// The flush that last used texture `id` (0: none yet).
    fn texture_epoch(g: &Wgpu, id: u32) -> u64 {
        match g.objects.get(&id) {
            Some(Obj::Tex(t)) => t.epoch,
            _ => panic!("no texture {id}"),
        }
    }

    #[test]
    fn a_views_use_marks_its_texture_and_no_other() {
        let Some(mut g) = device() else {
            eprintln!("no wgpu adapter: skipped");
            return;
        };
        // two 4 x 4 RGBA8 render targets, a view of the first
        let desc = [4, 4, 1, 1, 28, 1, 0, 0, 0x28, 0, 0];
        let texture = Create::Texture {
            dims: 2,
            desc: &desc,
            init: &[],
        };
        let view = Create::View {
            class: class::RTV,
            resource: 10,
            desc: None,
        };
        assert_eq!(g.create(10, &texture), S_OK);
        assert_eq!(g.create(20, &texture), S_OK);
        assert_eq!(g.create(11, &view), S_OK);
        assert_eq!((texture_epoch(&g, 10), texture_epoch(&g, 20)), (0, 0));
        g.op(&Op::ClearTarget(11, [0.0; 4]));
        assert_eq!(texture_epoch(&g, 10), g.epoch);
        assert_eq!(texture_epoch(&g, 20), 0);
        // so a write to it now is staged behind the clear, and a write to
        // the other one goes straight to the queue
        let before = g.cmds.len();
        g.op(&Op::Update(10, 0, None, &[9u8; 64], 16, 0));
        assert_eq!(g.cmds.len(), before + 1);
        g.op(&Op::Update(20, 0, None, &[9u8; 64], 16, 0));
        assert_eq!(g.cmds.len(), before + 1);
        let mut out = vec![0u8; 64];
        assert!(g.read(10, 0, 16, &mut out));
        assert!(out.iter().all(|&b| b == 9), "{out:?}");
        // the texture released and another made under its handle: the old
        // view's texture is not that one (the view keeps its own alive)
        g.release(10);
        assert_eq!(g.create(10, &texture), S_OK);
        g.op(&Op::ClearTarget(11, [0.0; 4]));
        assert_eq!(texture_epoch(&g, 10), 0);
        // and with the handle gone the use marks nothing
        g.release(10);
        g.op(&Op::ClearTarget(11, [0.0; 4]));
        assert_eq!(texture_epoch(&g, 20), 0);
        assert!(g.problems().is_empty(), "{:?}", g.problems());
    }

    /// What a traced flush did, checked against a model of a render pass:
    /// state is unset when a pass begins and stays as last set until the
    /// pass ends; no draw pass is open across another command. At every
    /// draw the state set on its pass must be the state the draw wants.
    #[derive(Debug, Default, PartialEq)]
    struct Encoded {
        /// Each draw pass: the colour views' serials, the depth view's,
        /// the draws in it.
        passes: Vec<(Vec<u64>, u64, usize)>,
        /// The commands between draw passes.
        others: Vec<&'static str>,
        draws: usize,
        /// `set_*` calls made, by kind: pipeline, bind group, viewport,
        /// scissor, blend constant, stencil reference.
        sets: [usize; 6],
    }

    fn encoded(trace: &[Ev]) -> Encoded {
        #[derive(Default)]
        struct Set {
            pipeline: Option<Arc<w::RenderPipeline>>,
            groups: [Option<(Arc<w::BindGroup>, Vec<u32>)>; 2],
            viewport: Option<[u32; 6]>,
            scissor: Option<[u32; 4]>,
            blend_constant: Option<[u32; 4]>,
            stencil_ref: Option<u32>,
            vertex: HashMap<u32, At>,
            index: Option<(At, w::IndexFormat)>,
        }
        let bits = |v: &[f32]| -> Vec<u32> { v.iter().map(|x| x.to_bits()).collect() };
        let mut out = Encoded::default();
        let mut open = false;
        let mut set = Set::default();
        let mut want: Option<Box<Want>> = None;
        for (i, e) in trace.iter().enumerate() {
            match e {
                Ev::Begin(colors, depth) => {
                    assert!(!open, "event {i}: a pass begins inside a pass");
                    open = true;
                    set = Set::default();
                    out.passes.push((colors.clone(), *depth, 0));
                }
                Ev::End => {
                    assert!(open, "event {i}: no pass to end");
                    open = false;
                }
                Ev::Other(what) => {
                    assert!(!open, "event {i}: {what} inside a draw pass");
                    out.others.push(what);
                }
                Ev::Want(w) => want = Some(w.clone()),
                Ev::Draw(..) => {
                    assert!(open, "event {i}: a draw outside a pass");
                    let w = want.take().expect("a draw's wanted state");
                    assert!(
                        set.pipeline
                            .as_ref()
                            .is_some_and(|p| Arc::ptr_eq(p, &w.pipeline)),
                        "event {i}: pipeline"
                    );
                    for g in 0..2 {
                        assert!(
                            set.groups[g].as_ref().is_some_and(|(b, o)| {
                                Arc::ptr_eq(b, &w.groups[g].0) && *o == w.groups[g].1
                            }),
                            "event {i}: bind group {g}"
                        );
                    }
                    assert_eq!(
                        set.viewport.map(|v| v.to_vec()),
                        Some(bits(&w.viewport)),
                        "event {i}"
                    );
                    assert_eq!(set.scissor, Some(w.scissor), "event {i}");
                    assert_eq!(
                        set.blend_constant.map(|v| v.to_vec()),
                        Some(bits(&w.blend_constant)),
                        "event {i}"
                    );
                    assert_eq!(set.stencil_ref, Some(w.stencil_ref), "event {i}");
                    for (slot, at) in &w.vertex {
                        assert_eq!(set.vertex.get(slot), Some(at), "event {i}: slot {slot}");
                    }
                    if let Ev::Draw(_, Some(_), _) = e {
                        assert_eq!(set.index, w.index, "event {i}");
                    }
                    out.draws += 1;
                    out.passes.last_mut().expect("a pass").2 += 1;
                }
                set_call => {
                    assert!(open, "event {i}: {set_call:?} outside a pass");
                    match set_call {
                        Ev::Pipeline(p) => {
                            set.pipeline = Some(p.clone());
                            out.sets[0] += 1;
                        }
                        Ev::BindGroup(g, b, o) => {
                            set.groups[*g as usize] = Some((b.clone(), o.clone()));
                            out.sets[1] += 1;
                        }
                        Ev::Viewport(v) => {
                            set.viewport = Some(v.map(f32::to_bits));
                            out.sets[2] += 1;
                        }
                        Ev::Scissor(v) => {
                            set.scissor = Some(*v);
                            out.sets[3] += 1;
                        }
                        Ev::BlendConstant(v) => {
                            set.blend_constant = Some(v.map(f32::to_bits));
                            out.sets[4] += 1;
                        }
                        Ev::StencilReference(v) => {
                            set.stencil_ref = Some(*v);
                            out.sets[5] += 1;
                        }
                        Ev::Vertex(slot, at) => {
                            set.vertex.insert(*slot, at.clone());
                        }
                        Ev::Index(at, f) => set.index = Some((at.clone(), *f)),
                        _ => unreachable!(),
                    }
                }
            }
        }
        assert!(!open, "the last pass is left open");
        assert!(want.is_none(), "a wanted state without its draw");
        out
    }

    #[test]
    fn a_release_drops_the_bind_groups_that_name_it() {
        let Some(mut g) = scene() else {
            eprintln!("no wgpu adapter: skipped");
            return;
        };
        let strip = |g: &mut Wgpu| g.op(&Op::Draw(DrawKind::Plain, [4, 0, 0, 0, 0]));
        strip(&mut g);
        g.op(&Op::Resources(b'p', 0, &[51]));
        strip(&mut g);
        g.flush();
        let (v41, v51) = (view_serial(&g, 41), view_serial(&g, 51));
        let names = |g: &Wgpu, s: u64| {
            g.bind_groups
                .keys()
                .filter(|k| k.views.contains(&s))
                .count()
        };
        assert!(names(&g, v41) > 0 && names(&g, v51) > 0, "groups were made");
        let before = g.bind_groups.len();
        // the view first, then the texture it viewed
        g.release(41);
        assert_eq!(names(&g, v41), 0);
        // a texture released with its view still alive takes its groups
        g.release(50);
        assert_eq!(names(&g, v51), 0, "a released texture's groups are gone");
        assert!(g.bind_groups.len() < before);
        g.release(40);
    }

    fn view_serial(g: &Wgpu, id: u32) -> u64 {
        g.view(id).expect("a view").serial
    }

    /// A device with the composite's shaders and states bound (they need
    /// no vertex buffer), three 16 x 8 targets (the back buffer's view 2,
    /// a texture's view 11, a depth view 21) and two textures of that size
    /// to sample (views 41 and 51); `None` without an adapter.
    fn scene() -> Option<Wgpu> {
        scene_in(None)
    }

    /// [`scene`] with the disk caches in `dir`.
    fn scene_in(dir: Option<std::path::PathBuf>) -> Option<Wgpu> {
        scene_with(dir, Some(false))
    }

    /// The same, with the warm-up worker on or off (none: as the
    /// environment says).
    fn scene_with(dir: Option<std::path::PathBuf>, warmup: Option<bool>) -> Option<Wgpu> {
        use super::super::composite::{PS_DXBC, VS_DXBC, blend_desc, raster_desc};
        fn view(class: usize, resource: u32) -> Create<'static> {
            Create::View {
                class,
                resource,
                desc: None,
            }
        }
        fn texture(g: &mut Wgpu, id: u32, desc: [u32; 11], init: &[(u32, u32, Vec<u8>)]) {
            let t = Create::Texture {
                dims: 2,
                desc: &desc,
                init,
            };
            assert_eq!(g.create(id, &t), S_OK);
        }
        let mut g = device_with(dir, warmup)?;
        assert_eq!(g.back_buffer(1), S_OK);
        assert_eq!(g.create(2, &view(class::RTV, 1)), S_OK);
        texture(&mut g, 10, [16, 8, 1, 1, 28, 1, 0, 0, 0x28, 0, 0], &[]);
        assert_eq!(g.create(11, &view(class::RTV, 10)), S_OK);
        texture(&mut g, 20, [16, 8, 1, 1, 45, 1, 0, 0, 0x40, 0, 0], &[]);
        assert_eq!(g.create(21, &view(class::DSV, 20)), S_OK);
        let texel = |c: [u8; 4]| [(64, 0, c.repeat(128))];
        texture(
            &mut g,
            40,
            [16, 8, 1, 1, 28, 1, 0, 0, 0x8, 0, 0],
            &texel([10, 20, 30, 255]),
        );
        assert_eq!(g.create(41, &view(class::SRV, 40)), S_OK);
        texture(
            &mut g,
            50,
            [16, 8, 1, 1, 28, 1, 0, 0, 0x8, 0, 0],
            &texel([50, 60, 70, 255]),
        );
        assert_eq!(g.create(51, &view(class::SRV, 50)), S_OK);
        for (id, stage, bytecode) in [(30, b'v', &VS_DXBC[..]), (31, b'p', &PS_DXBC[..])] {
            assert_eq!(g.create(id, &Create::Shader { stage, bytecode }), S_OK);
        }
        for (id, kind, desc) in [
            (32, StateKind::Blend, blend_desc()),
            (33, StateKind::Raster, raster_desc()),
        ] {
            let desc = &desc[..];
            assert_eq!(g.create(id, &Create::State { kind, desc }), S_OK);
        }
        // static and dynamic 16-bit indices 0..4
        let indices: Vec<u8> = (0u16..4).flat_map(u16::to_le_bytes).collect();
        for (id, usage, cpu) in [(60, 0, 0), (61, 2, 0x10000)] {
            let b = Create::Buffer {
                desc: [8, usage, 0x2, cpu, 0, 0],
                init: Some(&indices),
            };
            assert_eq!(g.create(id, &b), S_OK);
        }
        g.op(&Op::Targets(&[2], 0));
        g.op(&Op::Viewports(&[[0.0, 0.0, 16.0, 8.0, 0.0, 1.0]]));
        g.op(&Op::Raster(33));
        g.op(&Op::Blend(32, [1.0; 4], u32::MAX));
        g.op(&Op::InputLayout(0));
        g.op(&Op::Topology(5));
        g.op(&Op::Shader(b'v', 30));
        g.op(&Op::Shader(b'g', 0));
        g.op(&Op::Shader(b'p', 31));
        g.op(&Op::Resources(b'p', 0, &[41]));
        Some(g)
    }

    /// A folder of its own for a test's disk caches.
    fn cache_folder(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("ffx-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn files(dir: &std::path::Path, prefix: &str) -> Vec<std::path::PathBuf> {
        std::fs::read_dir(dir)
            .map(|d| {
                d.filter_map(|e| e.ok().map(|e| e.path()))
                    .filter(|p| {
                        p.file_name()
                            .is_some_and(|n| n.to_string_lossy().starts_with(prefix))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn a_second_run_has_the_first_runs_pipelines_made_before_its_first_draw() {
        let dir = cache_folder("warm-test");
        let draw = |g: &mut Wgpu| {
            g.op(&Op::Draw(DrawKind::Plain, [4, 0, 0, 0, 0]));
            g.flush();
        };
        let Some(mut g) = scene_in(Some(dir.clone())) else {
            eprintln!("no wgpu adapter: skipped");
            return;
        };
        draw(&mut g);
        assert_eq!(
            g.stats.first_uses(),
            1,
            "the first run makes it in the frame"
        );
        drop(g);
        assert_eq!(files(&dir, "warmup-").len(), 1, "the list is written");

        let mut g = scene_with(Some(dir.clone()), Some(true)).expect("the adapter is still there");
        for _ in 0..600 {
            g.frame_end();
            if g.stats.adopted() > 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(g.stats.adopted(), 1, "the worker's pipeline is taken in");
        let before = g.stats.first_uses();
        draw(&mut g);
        assert_eq!(g.stats.first_uses(), before, "the draw finds it made");
        drop(g);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Draws once in a fresh folder and lets the back end go, so the folder
    /// holds a warm-up list of one pipeline.
    fn folder_with_a_list(name: &str) -> Option<std::path::PathBuf> {
        let dir = cache_folder(name);
        let mut g = scene_in(Some(dir.clone()))?;
        g.op(&Op::Draw(DrawKind::Plain, [4, 0, 0, 0, 0]));
        g.flush();
        drop(g);
        assert_eq!(files(&dir, "warmup-").len(), 1, "the list is written");
        Some(dir)
    }

    #[test]
    fn a_pipeline_the_game_made_first_is_not_replaced_by_the_workers() {
        let Some(dir) = folder_with_a_list("warm-late-test") else {
            eprintln!("SKIPPED (no wgpu adapter): the late-adoption path is not checked here");
            return;
        };
        let mut g = scene_with(Some(dir.clone()), Some(true)).unwrap();
        // the game draws before the render thread takes anything in
        g.op(&Op::Draw(DrawKind::Plain, [4, 0, 0, 0, 0]));
        g.flush();
        assert_eq!(g.stats.first_uses(), 1, "made in the frame");
        for _ in 0..600 {
            g.frame_end();
            if g.stats.late() + g.stats.adopted() > 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert_eq!(g.stats.made(), 1, "the worker made it too");
        assert_eq!(g.stats.late(), 1, "and its copy was dropped");
        assert_eq!(g.stats.adopted(), 0);
        drop(g);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn with_the_worker_off_nothing_is_made_ahead() {
        let Some(dir) = folder_with_a_list("warm-off-test") else {
            eprintln!("SKIPPED (no wgpu adapter): the worker switch is not checked here");
            return;
        };
        let mut g = scene_with(Some(dir.clone()), Some(false)).unwrap();
        for _ in 0..10 {
            g.frame_end();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(g.stats.made(), 0);
        g.op(&Op::Draw(DrawKind::Plain, [4, 0, 0, 0, 0]));
        g.flush();
        assert_eq!(g.stats.first_uses(), 1, "made in the frame");
        drop(g);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_list_of_another_key_is_not_used() {
        let Some(dir) = folder_with_a_list("warm-key-test") else {
            eprintln!("SKIPPED (no wgpu adapter): the stale-list case is not checked here");
            return;
        };
        let path = files(&dir, "warmup-").remove(0);
        let bytes = std::fs::read(&path).unwrap();
        // the same payload, under the key of another GPU
        let payload = bytes[pipecache::header_len()..].to_vec();
        std::fs::write(
            &path,
            pipecache::wrap(pipecache::KIND_WARMUP, 0x1234, &payload),
        )
        .unwrap();
        let mut g = scene_with(Some(dir.clone()), Some(true)).unwrap();
        for _ in 0..10 {
            g.frame_end();
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(g.stats.made(), 0, "no worker for a list that is not ours");
        drop(g);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_driver_cache_is_written_and_read_back_where_the_device_has_one() {
        let dir = cache_folder("driver-cache-test");
        let Some(mut g) = scene_in(Some(dir.clone())) else {
            eprintln!("SKIPPED (no wgpu adapter): the driver cache is not checked here");
            return;
        };
        let has = g
            .dev
            .as_ref()
            .is_some_and(|d| d.device.features().contains(w::Features::PIPELINE_CACHE));
        g.op(&Op::Draw(DrawKind::Plain, [4, 0, 0, 0, 0]));
        g.flush();
        drop(g);
        if !has {
            eprintln!("SKIPPED (the adapter has no pipeline cache): no driver file expected");
            assert_eq!(files(&dir, "driver-").len(), 0);
            let _ = std::fs::remove_dir_all(&dir);
            return;
        }
        let written = files(&dir, "driver-");
        assert_eq!(written.len(), 1, "the driver's data is written");
        let mut g = scene_in(Some(dir.clone())).unwrap();
        g.op(&Op::Draw(DrawKind::Plain, [4, 0, 0, 0, 0]));
        g.flush();
        assert!(g.problems().is_empty(), "{:?}", g.problems());
        drop(g);
        assert_eq!(
            files(&dir, "driver-"),
            written,
            "the same key, the same one file"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_device_opened_again_keeps_what_the_last_one_recorded() {
        let dir = cache_folder("warm-reopen-test");
        let Some(mut g) = scene_in(Some(dir.clone())) else {
            eprintln!("SKIPPED (no wgpu adapter): the re-open case is not checked here");
            return;
        };
        g.op(&Op::Draw(DrawKind::Plain, [4, 0, 0, 0, 0]));
        g.flush();
        // no 3 s have passed: nothing is on disk until the device goes
        assert_eq!(files(&dir, "warmup-").len(), 0);
        let info = g.dev.as_ref().unwrap().adapter.get_info();
        g.open_caches(&info);
        assert_eq!(files(&dir, "warmup-").len(), 1, "saved before replacing");
        drop(g);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_damaged_cache_file_is_ignored_and_the_draw_still_works() {
        let dir = cache_folder("warm-bad-test");
        let Some(g) = scene_in(Some(dir.clone())) else {
            eprintln!("no wgpu adapter: skipped");
            return;
        };
        drop(g);
        // the list from a run that drew, then every cache file flipped
        let mut g = scene_in(Some(dir.clone())).unwrap();
        g.op(&Op::Draw(DrawKind::Plain, [4, 0, 0, 0, 0]));
        g.flush();
        drop(g);
        let all = files(&dir, "");
        assert!(!all.is_empty(), "cache files written");
        for path in &all {
            let mut bytes = std::fs::read(path).unwrap();
            let n = bytes.len();
            for i in (0..n).step_by(7) {
                bytes[i] ^= 0x5a;
            }
            std::fs::write(path, &bytes).unwrap();
        }
        // and one cut short, one empty
        if let Some(first) = all.first() {
            std::fs::write(first, b"FFX").unwrap();
        }
        if let Some(last) = all.last() {
            std::fs::write(last, b"").unwrap();
        }
        let mut g = scene_in(Some(dir.clone())).unwrap();
        g.frame_end();
        g.op(&Op::Draw(DrawKind::Plain, [4, 0, 0, 0, 0]));
        g.flush();
        assert_eq!(
            g.stats.first_uses(),
            1,
            "made in the frame, as with no cache"
        );
        assert!(g.problems().is_empty(), "{:?}", g.problems());
        drop(g);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_flush_sets_what_every_draw_needs_on_its_pass() {
        let Some(mut g) = scene() else {
            eprintln!("no wgpu adapter: skipped");
            return;
        };
        let strip = |g: &mut Wgpu| g.op(&Op::Draw(DrawKind::Plain, [4, 0, 0, 0, 0]));
        // pass 1 (the back buffer): the same state twice, then one thing
        // changed at a time, and changed back
        strip(&mut g);
        strip(&mut g);
        g.op(&Op::Viewports(&[[0.0, 0.0, 8.0, 8.0, 0.0, 1.0]]));
        strip(&mut g);
        g.op(&Op::Blend(32, [0.5; 4], u32::MAX));
        strip(&mut g);
        g.op(&Op::Resources(b'p', 0, &[51]));
        strip(&mut g);
        g.op(&Op::Resources(b'p', 0, &[41]));
        strip(&mut g);
        g.op(&Op::IndexBuffer(60, 57, 0));
        g.op(&Op::Draw(DrawKind::Indexed, [4, 0, 0, 0, 0]));
        g.op(&Op::IndexBuffer(61, 57, 0));
        g.op(&Op::Draw(DrawKind::Indexed, [4, 0, 0, 0, 0]));
        g.op(&Op::Draw(DrawKind::Instanced, [4, 2, 0, 0, 0]));
        // pass 2 (the texture), pass 3 (the back buffer again: a new pass
        // has nothing set, whatever the pass before it had)
        g.op(&Op::Targets(&[11], 0));
        strip(&mut g);
        g.op(&Op::Targets(&[2], 0));
        strip(&mut g);
        // a clear ends the pass; pass 4 has the same targets and state
        g.op(&Op::ClearTarget(2, [0.0; 4]));
        g.op(&Op::Viewports(&[[0.0, 0.0, 16.0, 8.0, 0.0, 1.0]]));
        g.op(&Op::Blend(32, [1.0; 4], u32::MAX));
        strip(&mut g);
        // pass 5 (with depth): the stencil reference changes
        g.op(&Op::Targets(&[2], 21));
        g.op(&Op::ClearDepth(21, 1, 1.0, 0));
        strip(&mut g);
        g.op(&Op::Depth(0, 7));
        strip(&mut g);
        // a write to a texture the list already reads is staged: pass 6
        g.op(&Op::Update(
            40,
            0,
            None,
            &[10, 20, 30, 255].repeat(128),
            64,
            0,
        ));
        strip(&mut g);
        strip(&mut g);
        assert!(g.problems().is_empty(), "{:?}", g.problems());
        let recorded = g.cmds.iter().filter(|c| matches!(c, Cmd::Draw(_))).count();
        assert_eq!(recorded, 16);
        let (back, texture, depth) = (view_serial(&g, 2), view_serial(&g, 11), view_serial(&g, 21));
        g.trace = Some(Vec::new());
        let (w, h, px) = g.back_buffer_image().expect("an image");
        let trace = g.trace.take().expect("the trace");
        let e = encoded(&trace);
        assert_eq!(
            e.passes,
            [
                (vec![back], 0, 9),
                (vec![texture], 0, 1),
                (vec![back], 0, 1),
                (vec![back], 0, 1),
                (vec![back], depth, 2),
                (vec![back], depth, 2),
            ]
        );
        assert_eq!(e.others, ["clear depth", "upload texture"]);
        assert_eq!(e.draws, recorded);
        // set once per pass and at every change, all in pass 1 but the
        // last: the pipeline twice (an indexed strip has its own, with
        // the strip's restart index: to it and back), the pixel shader's
        // group twice (the vertex shader's never), the viewport and the
        // blend constant once each, and the stencil reference once in
        // pass 5
        assert_eq!(e.sets, [6 + 2, 2 * 6 + 2, 6 + 1, 6, 6 + 1, 6 + 1]);
        // the picture: the last draws cover the back buffer with the
        // first texture (opaque, premultiplied), as BGRA
        assert_eq!((w, h), (16, 8));
        assert!(
            px.chunks_exact(4).all(|p| p == [30, 20, 10, 255]),
            "{:?}",
            &px[..16]
        );
        assert!(g.problems().is_empty(), "{:?}", g.problems());
    }

    /// A 4x multisampled 16 x 8 target (view 71, texture 70) and the
    /// single-sampled texture it resolves into (72, with an SRV 73).
    fn resolving(g: &mut Wgpu) {
        let view = |class, resource| Create::View {
            class,
            resource,
            desc: None,
        };
        for (id, samples, bind) in [(70, 4, 0x20), (72, 1, 0x28)] {
            let t = Create::Texture {
                dims: 2,
                desc: &[16, 8, 1, 1, 28, samples, 0, 0, bind, 0, 0],
                init: &[],
            };
            assert_eq!(g.create(id, &t), S_OK);
        }
        assert_eq!(g.create(71, &view(class::RTV, 70)), S_OK);
        assert_eq!(g.create(73, &view(class::SRV, 72)), S_OK);
    }

    fn texels(g: &mut Wgpu, id: u32) -> Vec<u8> {
        let Some(Obj::Tex(t)) = g.objects.get(&id) else {
            panic!("no texture {id}");
        };
        let (texture, format) = (t.texture.clone(), t.format);
        g.read_back(&texture, format, 0, 0).expect("texels").2
    }

    #[test]
    fn a_resolve_after_the_draws_ends_their_pass() {
        let Some(mut g) = scene() else {
            eprintln!("no wgpu adapter: skipped");
            return;
        };
        resolving(&mut g);
        g.op(&Op::Targets(&[71], 0));
        g.op(&Op::Draw(DrawKind::Plain, [4, 0, 0, 0, 0]));
        g.op(&Op::Draw(DrawKind::Plain, [4, 0, 0, 0, 0]));
        g.op(&Op::Resolve([72, 0, 70, 0, 28]));
        let msaa = view_serial(&g, 71);
        g.trace = Some(Vec::new());
        g.flush();
        let e = encoded(&g.trace.take().expect("the trace"));
        // one pass, no pass of the resolve's own
        assert_eq!(e.passes, [(vec![msaa], 0, 2)]);
        assert!(e.others.is_empty(), "{:?}", e.others);
        assert!(
            texels(&mut g, 72)
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == [10, 20, 30, 255])
        );
        assert!(g.problems().is_empty(), "{:?}", g.problems());
    }

    #[test]
    fn a_draw_after_a_resolve_is_a_pass_of_its_own() {
        let Some(mut g) = scene() else {
            eprintln!("no wgpu adapter: skipped");
            return;
        };
        resolving(&mut g);
        g.op(&Op::Targets(&[71], 0));
        g.op(&Op::Draw(DrawKind::Plain, [4, 0, 0, 0, 0]));
        g.op(&Op::Resolve([72, 0, 70, 0, 28]));
        // the second draw (another texture) comes after the resolve in the
        // game's order, so the resolved texture must not hold it
        g.op(&Op::Resources(b'p', 0, &[51]));
        g.op(&Op::Draw(DrawKind::Plain, [4, 0, 0, 0, 0]));
        let msaa = view_serial(&g, 71);
        g.trace = Some(Vec::new());
        g.flush();
        let e = encoded(&g.trace.take().expect("the trace"));
        assert_eq!(e.passes, [(vec![msaa], 0, 1), (vec![msaa], 0, 1)]);
        assert!(e.others.is_empty(), "{:?}", e.others);
        assert!(
            texels(&mut g, 72)
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == [10, 20, 30, 255])
        );
        assert!(g.problems().is_empty(), "{:?}", g.problems());
    }

    #[test]
    fn draws_before_a_resolve_stay_one_pass_with_a_draw_after_it() {
        let Some(mut g) = scene() else {
            eprintln!("no wgpu adapter: skipped");
            return;
        };
        resolving(&mut g);
        g.op(&Op::Targets(&[71], 0));
        g.op(&Op::Draw(DrawKind::Plain, [4, 0, 0, 0, 0]));
        g.op(&Op::Draw(DrawKind::Plain, [4, 0, 0, 0, 0]));
        g.op(&Op::Resolve([72, 0, 70, 0, 28]));
        g.op(&Op::Draw(DrawKind::Plain, [4, 0, 0, 0, 0]));
        g.op(&Op::Draw(DrawKind::Plain, [4, 0, 0, 0, 0]));
        let msaa = view_serial(&g, 71);
        g.trace = Some(Vec::new());
        g.flush();
        let e = encoded(&g.trace.take().expect("the trace"));
        assert_eq!(e.passes, [(vec![msaa], 0, 2), (vec![msaa], 0, 2)]);
        assert!(g.problems().is_empty(), "{:?}", g.problems());
    }

    #[test]
    fn two_resolves_into_one_texture_are_not_one_pass() {
        let Some(mut g) = scene() else {
            eprintln!("no wgpu adapter: skipped");
            return;
        };
        resolving(&mut g);
        // a second multisampled target (view 75, texture 74)
        let t = Create::Texture {
            dims: 2,
            desc: &[16, 8, 1, 1, 28, 4, 0, 0, 0x20, 0, 0],
            init: &[],
        };
        assert_eq!(g.create(74, &t), S_OK);
        let v = Create::View {
            class: class::RTV,
            resource: 74,
            desc: None,
        };
        assert_eq!(g.create(75, &v), S_OK);
        g.op(&Op::Targets(&[71, 75], 0));
        g.op(&Op::Draw(DrawKind::Plain, [4, 0, 0, 0, 0]));
        // both attachments resolve into texture 72, one after the other
        g.op(&Op::Resolve([72, 0, 70, 0, 28]));
        g.op(&Op::Resolve([72, 0, 74, 0, 28]));
        g.trace = Some(Vec::new());
        g.flush();
        let e = encoded(&g.trace.take().expect("the trace"));
        assert_eq!(e.passes.len(), 1);
        // the first resolve is the pass's, the second a pass of its own
        assert_eq!(e.others, ["resolve"]);
        assert!(g.problems().is_empty(), "{:?}", g.problems());
    }

    #[test]
    fn a_resolve_stays_a_pass_when_its_pass_samples_the_target() {
        let Some(mut g) = scene() else {
            eprintln!("no wgpu adapter: skipped");
            return;
        };
        resolving(&mut g);
        // the draw reads the texture the resolve writes: as one pass
        // that is a usage conflict
        g.op(&Op::Resources(b'p', 0, &[73]));
        g.op(&Op::Targets(&[71], 0));
        g.op(&Op::Draw(DrawKind::Plain, [4, 0, 0, 0, 0]));
        g.op(&Op::Resolve([72, 0, 70, 0, 28]));
        g.trace = Some(Vec::new());
        g.flush();
        let e = encoded(&g.trace.take().expect("the trace"));
        assert_eq!(e.passes.len(), 1);
        assert_eq!(e.others, ["resolve"]);
        assert!(g.problems().is_empty(), "{:?}", g.problems());
    }

    #[test]
    fn a_clear_and_the_resolve_after_it_are_one_pass() {
        let Some(mut g) = scene() else {
            eprintln!("no wgpu adapter: skipped");
            return;
        };
        resolving(&mut g);
        // the game clears a multisampled target, then what it resolves to
        g.op(&Op::ClearTarget(71, [0.0, 1.0, 0.0, 1.0]));
        g.op(&Op::ClearDepth(21, 1, 1.0, 0));
        g.op(&Op::Resolve([72, 0, 70, 0, 28]));
        g.trace = Some(Vec::new());
        g.flush();
        let e = encoded(&g.trace.take().expect("the trace"));
        assert_eq!(e.others, ["clear color", "clear depth"]);
        assert_eq!(e.passes.len(), 0);
        assert!(
            texels(&mut g, 72)
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == [0, 255, 0, 255])
        );
        assert!(g.problems().is_empty(), "{:?}", g.problems());
    }

    #[test]
    fn a_fused_clear_executes_even_if_the_draw_cannot_bind_resources() {
        let Some(mut g) = scene() else {
            eprintln!("no wgpu adapter: skipped");
            return;
        };
        // The clear of view 11 remains standalone, since the next command
        // clears view 2. The draw on view 2 cannot bind its missing arena.
        g.op(&Op::ClearTarget(11, [0.0, 1.0, 0.0, 1.0]));
        g.op(&Op::ClearTarget(2, [1.0, 0.0, 1.0, 1.0]));
        g.op(&Op::Draw(DrawKind::Plain, [4, 0, 0, 0, 0]));
        let Some(Cmd::Draw(draw)) = g.cmds.last_mut() else {
            panic!("expected a draw");
        };
        draw.binds[0].uniforms.push((0, 0, 16));
        assert!(g.uniform.data.is_empty() && g.uniform.buffer.is_none());

        g.trace = Some(Vec::new());
        let (w, h, pixels) = g.back_buffer_image().expect("an image");
        let result = encoded(&g.trace.take().expect("the trace"));
        assert_eq!(result.passes, [(vec![view_serial(&g, 2)], 0, 0)]);
        assert_eq!(result.others, ["clear color"]);
        assert_eq!(result.draws, 0);
        assert!(g.cmds.is_empty());
        assert_eq!((w, h), (16, 8));
        assert!(
            pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|p| *p == [255, 0, 255, 255])
        );
        assert!(g.problems().is_empty(), "{:?}", g.problems());
    }
}
