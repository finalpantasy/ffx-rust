//! The `OpenXR` session of the wgpu back end (`crate::xr`, docs/spira-vr.md,
//! "The host's part").
//!
//! **The device.** `OpenXR` decides the GPU and how the Vulkan instance and
//! device are made (`XR_KHR_vulkan_enable2`): the runtime creates both with
//! the extensions wgpu-hal asks for, and wgpu takes them over
//! ([`open`]). Everything else in the back end is as without VR.
//!
//! **The frame.** At the game's `Present` ([`Xr::present`]) the world and
//! the UI go into two swapchains, each through a small pass that turns the
//! game's sRGB-encoded colours into the runtime's linear ones (the
//! swapchains are sRGB when the runtime offers it). Then the frame ends
//! with two quad layers:
//!
//! - the **world** far away ([`WORLD_DISTANCE`]) in the direction the mod
//!   turned the game's camera ([`FrameView::head`]), as big as the extent
//!   it was drawn with ([`FrameView::render`]): the runtime keeps it in
//!   place at the headset's rate, so the head moves smoothly however slowly
//!   the game draws;
//! - the **UI** in front of the player's forward at the mod's distance, as
//!   big as the game's own extent ([`FrameView::game`]): the UI's markers
//!   then sit on what they mark in the world.
//!
//! A frame without a world (title, movies, loading) shows the whole frame
//! on the UI quad, opaque.
//!
//! **The pace.** After ending a frame the game thread waits for the next
//! (`xrWaitFrame`) and locates the head at its predicted display time
//! ([`crate::xr::set_head`]), the pose the mod turns the next frame's
//! camera by.
//!
//! **The controllers** (docs/spira-vr.md, "The controllers"). The action
//! set "gameplay" ([`Actions`]) is attached with the session; before each
//! `xrWaitFrame`, while the session has the focus, `xrSyncActions` and the
//! states become the game's pad ([`crate::xr::set_pad`]), and the game's
//! rumble on it goes to the hands' haptics.

use ::wgpu as w;
use ash::vk::{self, Handle as _};
use openxr as xr;

use crate::xr::{Controllers, FrameView, Pad, Quat, Status, Tangents};

/// How far the world quad is (metres): far enough that both eyes see it
/// alike (the world is one picture, not a stereo pair).
const WORLD_DISTANCE: f32 = 50.0;
/// The view configuration: a headset's two eyes.
const VIEW_TYPE: xr::ViewConfigurationType = xr::ViewConfigurationType::PRIMARY_STEREO;

/// What [`open`] makes: the wgpu objects and the session.
pub(super) struct Opened {
    pub instance: w::Instance,
    pub adapter: w::Adapter,
    pub device: w::Device,
    pub queue: w::Queue,
    pub xr: Xr,
}

/// A swapchain and its images as wgpu textures.
struct Chain {
    // the views go before the swapchain that owns their images
    views: Vec<w::TextureView>,
    swapchain: xr::Swapchain<xr::Vulkan>,
    size: (u32, u32),
}

impl Chain {
    /// The whole image, for a layer.
    fn sub_image(&self) -> xr::SwapchainSubImage<'_, xr::Vulkan> {
        xr::SwapchainSubImage::new()
            .swapchain(&self.swapchain)
            .image_rect(xr::Rect2Di {
                offset: xr::Offset2Di { x: 0, y: 0 },
                extent: xr::Extent2Di {
                    width: self.size.0 as i32,
                    height: self.size.1 as i32,
                },
            })
    }
}

/// How a blit draw takes its source's alpha.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Alpha {
    /// Opaque: alpha 1 (the world, a whole frame).
    Opaque,
    /// Premultiplied alpha kept (the UI over transparency).
    Premultiplied,
}

/// One draw of a blit: `src` within `crop` (offset and size in texture
/// coordinates), its alpha taken as `alpha`.
#[derive(Clone, Copy)]
struct Draw<'a> {
    src: &'a w::Texture,
    crop: [f32; 4],
    alpha: Alpha,
}

/// Bytes per draw's parameters in the uniform buffer (the offset
/// alignment wgpu guarantees).
const PARAMS_STRIDE: u64 = 256;
/// The most draws in one blit.
const MAX_DRAWS: usize = 2;

/// The blit into a swapchain image: the first draw replaces the image, the
/// next go over it (premultiplied alpha). One per target format.
struct Blit {
    format: w::TextureFormat,
    replace: w::RenderPipeline,
    over: w::RenderPipeline,
    layout: w::BindGroupLayout,
    sampler: w::Sampler,
    params: w::Buffer,
}

/// The `OpenXR` session.
pub(super) struct Xr {
    // dropped in this order: the session's objects before the session,
    // and the session before the instance (field order)
    world: Option<Chain>,
    ui: Option<Chain>,
    actions: Option<Actions>,
    stream: xr::FrameStream<xr::Vulkan>,
    waiter: xr::FrameWaiter,
    space: xr::Space,
    head_space: xr::Space,
    session: xr::Session<xr::Vulkan>,
    instance: xr::Instance,
    system: xr::SystemId,
    blend: xr::EnvironmentBlendMode,
    /// The swapchains' format (Vulkan) and as wgpu sees it.
    format: (vk::Format, w::TextureFormat),
    blit: Option<Blit>,
    state: xr::SessionState,
    running: bool,
    /// The next frame's timing, from `xrWaitFrame`.
    next: Option<xr::FrameState>,
    ui_distance: f32,
    /// Frames ended (for the log's every-5-seconds line).
    frames: u64,
    /// Problems in a frame so far (noted at powers of two).
    problems: u64,
    /// The runtime's recentre takes effect at this display time.
    recenter_at: Option<xr::Time>,
    /// The runtime ended the session or is going away: the back end drops
    /// it ([`Xr::ended`]).
    ended: bool,
}

fn fail(what: &str, e: impl std::fmt::Display) -> String {
    format!("{what}: {e}")
}

/// Makes the Vulkan instance and device through the `OpenXR` runtime and
/// wraps them in wgpu, with `want` features where the GPU has them. Errs
/// (with the reason) when there is no runtime, no headset or no Vulkan.
pub(super) fn open(want: w::Features, ui_distance: f32) -> Result<Opened, String> {
    // SAFETY: loads the system's OpenXR loader; its functions are called
    // through the openxr crate as the loader declares them.
    let entry = xr::Entry::linked(&()).map_err(|e| fail("no OpenXR loader", e))?;
    let available = entry
        .enumerate_extensions()
        .map_err(|e| fail("the OpenXR runtime", e))?;
    if !available.khr_vulkan_enable2 {
        return Err("the OpenXR runtime has no Vulkan (XR_KHR_vulkan_enable2)".into());
    }
    let mut exts = xr::ExtensionSet::default();
    exts.khr_vulkan_enable2 = true;
    let instance = entry
        .create_instance(
            &xr::ApplicationInfo {
                application_name: "ffx-rust",
                application_version: 1,
                engine_name: "ffx-rust",
                engine_version: 1,
                api_version: xr::Version::new(1, 0, 0),
            },
            &exts,
            &[],
            &(),
        )
        .map_err(|e| fail("no OpenXR instance", e))?;
    let props = instance.properties().map_err(|e| fail("OpenXR", e))?;
    let system = instance
        .system(xr::FormFactor::HEAD_MOUNTED_DISPLAY)
        .map_err(|e| fail("no headset", e))?;
    let blend = instance
        .enumerate_environment_blend_modes(system, VIEW_TYPE)
        .map_err(|e| fail("OpenXR", e))?
        .first()
        .copied()
        .ok_or("the headset has no blend mode")?;
    let reqs = instance
        .graphics_requirements::<xr::Vulkan>(system)
        .map_err(|e| fail("OpenXR's Vulkan requirements", e))?;

    // SAFETY: the system's Vulkan loader.
    let vk_entry = unsafe { ash::Entry::load() }.map_err(|e| fail("no Vulkan loader", e))?;
    // SAFETY: a plain query.
    let loader_version = unsafe { vk_entry.try_enumerate_instance_version() }
        .ok()
        .flatten()
        .unwrap_or(vk::API_VERSION_1_0);
    // the newest the loader, the runtime and wgpu (1.3) agree on
    let max = reqs.max_api_version_supported;
    let api = [
        loader_version,
        vk::make_api_version(0, u32::from(max.major()), u32::from(max.minor()), 0),
        vk::API_VERSION_1_3,
    ]
    .into_iter()
    .min()
    .unwrap_or(vk::API_VERSION_1_1);
    let min = reqs.min_api_version_supported;
    if api < vk::make_api_version(0, u32::from(min.major()), u32::from(min.minor()), 0) {
        return Err(format!(
            "the OpenXR runtime needs Vulkan {}.{}, the loader has {}.{}",
            min.major(),
            min.minor(),
            vk::api_version_major(api),
            vk::api_version_minor(api)
        ));
    }
    let flags = w::InstanceFlags::empty();
    let extensions = w::hal::vulkan::Instance::desired_extensions(&vk_entry, api, flags)
        .map_err(|e| fail("Vulkan's extensions", e))?;
    let ext_ptrs: Vec<*const std::ffi::c_char> = extensions.iter().map(|e| e.as_ptr()).collect();
    let app = vk::ApplicationInfo::default()
        .application_name(c"ffx-rust")
        .engine_name(c"ffx-rust")
        .api_version(api);
    let create = vk::InstanceCreateInfo::default()
        .application_info(&app)
        .enabled_extension_names(&ext_ptrs);
    let gipa = vk_entry.static_fn().get_instance_proc_addr;
    // SAFETY: `create` lives through the call; the runtime makes the
    // instance with the loader's `vkGetInstanceProcAddr`, the same function
    // type under another name.
    let raw_instance = unsafe {
        instance.create_vulkan_instance(
            system,
            std::mem::transmute::<
                vk::PFN_vkGetInstanceProcAddr,
                xr::sys::platform::VkGetInstanceProcAddr,
            >(gipa),
            std::ptr::from_ref(&create).cast(),
        )
    }
    .map_err(|e| fail("OpenXR made no Vulkan instance", e))?
    .map_err(|e| fail("Vulkan made no instance", vk::Result::from_raw(e)))?;
    let vk_instance = vk::Instance::from_raw(raw_instance as u64);
    // SAFETY: the instance was just made from this entry.
    let ash_instance = unsafe { ash::Instance::load(vk_entry.static_fn(), vk_instance) };
    // SAFETY: as `from_raw` asks: made from `vk_entry` with `api`,
    // `extensions` and `flags`; wgpu-hal owns and destroys it.
    let hal_instance = unsafe {
        w::hal::vulkan::Instance::from_raw(
            vk_entry,
            ash_instance.clone(),
            api,
            0,
            None,
            extensions,
            flags,
            w::MemoryBudgetThresholds::default(),
            false,
            None,
        )
    }
    .map_err(|e| fail("wgpu took no Vulkan instance", e))?;
    // SAFETY: a query on the instance OpenXR made.
    let physical = unsafe { instance.vulkan_graphics_device(system, raw_instance) }
        .map_err(|e| fail("OpenXR named no GPU", e))?;
    let physical = vk::PhysicalDevice::from_raw(physical as u64);
    let exposed = hal_instance
        .expose_adapter(physical)
        .ok_or("wgpu can't use the headset's GPU")?;
    let features = exposed.features & want;
    let limits = exposed.capabilities.limits.clone();
    let dev_exts = exposed.adapter.required_device_extensions(features);
    let dev_ptrs: Vec<*const std::ffi::c_char> = dev_exts.iter().map(|e| e.as_ptr()).collect();
    let mut dev_features = exposed
        .adapter
        .physical_device_features(&dev_exts, features);
    // SAFETY: a query on the instance's own GPU.
    let families = unsafe { ash_instance.get_physical_device_queue_family_properties(physical) };
    let family = families
        .iter()
        .position(|f| {
            f.queue_flags
                .contains(vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE)
        })
        .ok_or("the GPU has no graphics queue")? as u32;
    let priorities = [1.0f32];
    let queues = [vk::DeviceQueueCreateInfo::default()
        .queue_family_index(family)
        .queue_priorities(&priorities)];
    let dev_create = vk::DeviceCreateInfo::default()
        .queue_create_infos(&queues)
        .enabled_extension_names(&dev_ptrs);
    let dev_create = dev_features.add_to_device_create(dev_create);
    // SAFETY: `dev_create` and what it points to live through the call.
    let raw_device = unsafe {
        instance.create_vulkan_device(
            system,
            std::mem::transmute::<
                vk::PFN_vkGetInstanceProcAddr,
                xr::sys::platform::VkGetInstanceProcAddr,
            >(gipa),
            physical.as_raw() as _,
            std::ptr::from_ref(&dev_create).cast(),
        )
    }
    .map_err(|e| fail("OpenXR made no Vulkan device", e))?
    .map_err(|e| fail("Vulkan made no device", vk::Result::from_raw(e)))?;
    let vk_device = vk::Device::from_raw(raw_device as u64);
    // SAFETY: the device was just made on this instance.
    let ash_device = unsafe { ash::Device::load(ash_instance.fp_v1_0(), vk_device) };
    // SAFETY: as `device_from_raw` asks: made from this adapter with
    // `family`, `dev_exts` and the adapter's features for `features`;
    // wgpu-hal owns and destroys it.
    let open = unsafe {
        exposed.adapter.device_from_raw(
            ash_device,
            None,
            &dev_exts,
            features,
            &limits,
            &w::MemoryHints::Performance,
            family,
            0,
        )
    }
    .map_err(|e| fail("wgpu took no Vulkan device", e))?;
    // SAFETY: the instance, the adapter and the device are wgpu-hal's
    // Vulkan objects made above, each from the one before.
    let wi = unsafe { w::Instance::from_hal::<w::hal::api::Vulkan>(hal_instance) };
    let adapter = unsafe { wi.create_adapter_from_hal(exposed) };
    let (device, queue) = unsafe {
        adapter.create_device_from_hal(
            open,
            &w::DeviceDescriptor {
                label: Some("ffx-rust (OpenXR)"),
                required_features: features,
                required_limits: limits,
                ..Default::default()
            },
        )
    }
    .map_err(|e| fail("wgpu made no device", e))?;
    // SAFETY: the Vulkan objects are the ones the device uses, and outlive
    // the session (`Xr` is dropped before the device: `Dev`'s field order).
    let (session, waiter, stream) = unsafe {
        instance.create_session::<xr::Vulkan>(
            system,
            &xr::vulkan::SessionCreateInfo {
                instance: raw_instance,
                physical_device: physical.as_raw() as _,
                device: raw_device,
                queue_family_index: family,
                queue_index: 0,
            },
        )
    }
    .map_err(|e| fail("no OpenXR session", e))?;
    let space = session
        .create_reference_space(xr::ReferenceSpaceType::LOCAL, xr::Posef::IDENTITY)
        .map_err(|e| fail("no OpenXR space", e))?;
    let head_space = session
        .create_reference_space(xr::ReferenceSpaceType::VIEW, xr::Posef::IDENTITY)
        .map_err(|e| fail("no OpenXR space", e))?;
    // the controllers: a failure leaves VR without them
    let actions = match Actions::new(&instance, &session) {
        Ok(a) => Some(a),
        Err(e) => {
            crate::log::note(&format!("xr: no controllers: {e}"));
            None
        }
    };
    let formats = session
        .enumerate_swapchain_formats()
        .map_err(|e| fail("OpenXR's formats", e))?;
    let format = [
        (vk::Format::R8G8B8A8_SRGB, w::TextureFormat::Rgba8UnormSrgb),
        (vk::Format::B8G8R8A8_SRGB, w::TextureFormat::Bgra8UnormSrgb),
        (vk::Format::R8G8B8A8_UNORM, w::TextureFormat::Rgba8Unorm),
        (vk::Format::B8G8R8A8_UNORM, w::TextureFormat::Bgra8Unorm),
    ]
    .into_iter()
    .find(|(f, _)| formats.contains(&(f.as_raw() as u32)))
    .ok_or("OpenXR offers no 8-bit colour format")?;
    crate::log::note(&format!(
        "xr: {} {}.{}.{}, Vulkan {}.{}, swapchains {:?}",
        props.runtime_name,
        props.runtime_version.major(),
        props.runtime_version.minor(),
        props.runtime_version.patch(),
        vk::api_version_major(api),
        vk::api_version_minor(api),
        format.1
    ));
    Ok(Opened {
        instance: wi,
        adapter,
        device,
        queue,
        xr: Xr {
            world: None,
            ui: None,
            actions,
            stream,
            waiter,
            space,
            head_space,
            session,
            instance,
            system,
            blend,
            format,
            blit: None,
            state: xr::SessionState::UNKNOWN,
            running: false,
            next: None,
            ui_distance,
            frames: 0,
            problems: 0,
            recenter_at: None,
            ended: false,
        },
    })
}

/// The tangents of an `OpenXR` field of view.
fn tangents(f: xr::Fovf) -> Tangents {
    Tangents {
        left: f.angle_left.tan(),
        right: f.angle_right.tan(),
        up: f.angle_up.tan(),
        down: f.angle_down.tan(),
    }
}

/// A quad's pose and size for a view of extent `t` at `distance` along
/// `-z` of `orientation`, from `origin`.
fn quad(
    orientation: Quat,
    origin: [f32; 3],
    t: Tangents,
    distance: f32,
) -> (xr::Posef, xr::Extent2Df) {
    let centre = [
        distance * (t.left + t.right) * 0.5,
        distance * (t.up + t.down) * 0.5,
        -distance,
    ];
    let p = orientation.rotate(centre);
    let [x, y, z, ww] = orientation.0;
    (
        xr::Posef {
            orientation: xr::Quaternionf { x, y, z, w: ww },
            position: xr::Vector3f {
                x: origin[0] + p[0],
                y: origin[1] + p[1],
                z: origin[2] + p[2],
            },
        },
        xr::Extent2Df {
            width: distance * (t.right - t.left),
            height: distance * (t.up - t.down),
        },
    )
}

/// The blit's shader: a full-screen triangle sampling `src` within `crop`
/// (offset, scale in texture coordinates), its sRGB-encoded colour turned
/// linear; `mode` 0 opaque, 1 premultiplied alpha kept.
const BLIT: &str = r"
struct Params { crop: vec4<f32>, mode: vec4<f32> };
@group(0) @binding(0) var src: texture_2d<f32>;
@group(0) @binding(1) var smp: sampler;
@group(0) @binding(2) var<uniform> params: Params;

struct Out { @builtin(position) pos: vec4<f32>, @location(0) uv: vec2<f32> };

@vertex
fn vs(@builtin(vertex_index) i: u32) -> Out {
    let p = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    var o: Out;
    o.pos = vec4<f32>(p * 2.0 - 1.0, 0.0, 1.0);
    o.uv = vec2<f32>(p.x, 1.0 - p.y);
    return o;
}

fn linear(c: vec3<f32>) -> vec3<f32> {
    let lo = c / 12.92;
    let hi = pow((c + 0.055) / 1.055, vec3<f32>(2.4));
    return select(hi, lo, c <= vec3<f32>(0.04045));
}

@fragment
fn fs(i: Out) -> @location(0) vec4<f32> {
    let c = textureSampleLevel(src, smp, params.crop.xy + i.uv * params.crop.zw, 0.0);
    if params.mode.x < 0.5 {
        return vec4<f32>(linear(c.rgb), 1.0);
    }
    if c.a <= 0.0 {
        // additive light over nothing: colour without coverage
        return vec4<f32>(linear(c.rgb), 0.0);
    }
    return vec4<f32>(linear(c.rgb / c.a) * c.a, c.a);
}
";

impl Blit {
    fn new(device: &w::Device, format: w::TextureFormat) -> Self {
        let module = device.create_shader_module(w::ShaderModuleDescriptor {
            label: Some("xr blit"),
            source: w::ShaderSource::Wgsl(BLIT.into()),
        });
        let layout = device.create_bind_group_layout(&w::BindGroupLayoutDescriptor {
            label: Some("xr blit"),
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
                w::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: w::ShaderStages::FRAGMENT,
                    ty: w::BindingType::Buffer {
                        ty: w::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
            ],
        });
        let pl = device.create_pipeline_layout(&w::PipelineLayoutDescriptor {
            label: Some("xr blit"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let pipeline = |blend: Option<w::BlendState>| {
            device.create_render_pipeline(&w::RenderPipelineDescriptor {
                label: Some("xr blit"),
                layout: Some(&pl),
                vertex: w::VertexState {
                    module: &module,
                    entry_point: Some("vs"),
                    compilation_options: w::PipelineCompilationOptions::default(),
                    buffers: &[],
                },
                fragment: Some(w::FragmentState {
                    module: &module,
                    entry_point: Some("fs"),
                    compilation_options: w::PipelineCompilationOptions::default(),
                    targets: &[Some(w::ColorTargetState {
                        format,
                        blend,
                        write_mask: w::ColorWrites::ALL,
                    })],
                }),
                primitive: w::PrimitiveState::default(),
                depth_stencil: None,
                multisample: w::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let replace = pipeline(None);
        let over = pipeline(Some(w::BlendState::PREMULTIPLIED_ALPHA_BLENDING));
        let sampler = device.create_sampler(&w::SamplerDescriptor {
            label: Some("xr blit"),
            mag_filter: w::FilterMode::Linear,
            min_filter: w::FilterMode::Linear,
            ..Default::default()
        });
        let params = device.create_buffer(&w::BufferDescriptor {
            label: Some("xr blit"),
            size: PARAMS_STRIDE * MAX_DRAWS as u64,
            usage: w::BufferUsages::UNIFORM | w::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            format,
            replace,
            over,
            layout,
            sampler,
            params,
        }
    }

    /// Draws `draws` into `target` (cleared to transparent first) and
    /// submits the work.
    fn run(
        &self,
        device: &w::Device,
        queue: &w::Queue,
        target: &w::TextureView,
        draws: &[Draw<'_>],
    ) {
        let draws = &draws[..draws.len().min(MAX_DRAWS)];
        let mut groups = Vec::with_capacity(draws.len());
        for (i, d) in draws.iter().enumerate() {
            let mode = match d.alpha {
                Alpha::Opaque => 0.0f32,
                Alpha::Premultiplied => 1.0,
            };
            let mut bytes = [0u8; 32];
            for (k, v) in d.crop.iter().chain(&[mode, 0.0, 0.0, 0.0]).enumerate() {
                bytes[k * 4..k * 4 + 4].copy_from_slice(&v.to_le_bytes());
            }
            let offset = PARAMS_STRIDE * i as u64;
            queue.write_buffer(&self.params, offset, &bytes);
            let view = d.src.create_view(&w::TextureViewDescriptor {
                format: Some(d.src.format().remove_srgb_suffix()),
                ..Default::default()
            });
            groups.push(device.create_bind_group(&w::BindGroupDescriptor {
                label: Some("xr blit"),
                layout: &self.layout,
                entries: &[
                    w::BindGroupEntry {
                        binding: 0,
                        resource: w::BindingResource::TextureView(&view),
                    },
                    w::BindGroupEntry {
                        binding: 1,
                        resource: w::BindingResource::Sampler(&self.sampler),
                    },
                    w::BindGroupEntry {
                        binding: 2,
                        resource: w::BindingResource::Buffer(w::BufferBinding {
                            buffer: &self.params,
                            offset,
                            size: std::num::NonZeroU64::new(32),
                        }),
                    },
                ],
            }));
        }
        let mut enc = device.create_command_encoder(&w::CommandEncoderDescriptor {
            label: Some("xr blit"),
        });
        {
            let mut rp = enc.begin_render_pass(&w::RenderPassDescriptor {
                label: Some("xr blit"),
                color_attachments: &[Some(w::RenderPassColorAttachment {
                    view: target,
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
            for (i, g) in groups.iter().enumerate() {
                rp.set_pipeline(if i == 0 { &self.replace } else { &self.over });
                rp.set_bind_group(0, g, &[]);
                rp.draw(0..3, 0..1);
            }
        }
        queue.submit([enc.finish()]);
    }
}

/// Where the game's own view lies within the drawn one, as a crop (offset
/// and size in texture coordinates, y down): the whole texture when they
/// are the same.
fn crop(game: Tangents, render: Tangents) -> [f32; 4] {
    let (rw, rh) = (render.right - render.left, render.up - render.down);
    if !game.is_valid() || !render.is_valid() || rw <= 0.0 || rh <= 0.0 {
        return [0.0, 0.0, 1.0, 1.0];
    }
    [
        (game.left - render.left) / rw,
        (render.up - game.up) / rh,
        (game.right - game.left) / rw,
        (game.up - game.down) / rh,
    ]
}

/// The two hands' paths.
const HANDS: [&str; 2] = ["/user/hand/left", "/user/hand/right"];
/// How long one haptic pulse lasts; the game's rumble renews it while it
/// stays on (every [`RUMBLE_RENEW`]).
const RUMBLE_PULSE: std::time::Duration = std::time::Duration::from_millis(100);
/// See [`RUMBLE_PULSE`].
const RUMBLE_RENEW: std::time::Duration = std::time::Duration::from_millis(50);

/// What a binding drives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Input {
    A,
    B,
    X,
    Y,
    Menu,
    /// A thumbstick's click (left 0, right 1).
    Click(usize),
    Trigger(usize),
    Squeeze(usize),
    Stick(usize),
    Haptic(usize),
}

/// The suggested bindings per interaction profile, full paths
/// (docs/spira-vr.md, "The controllers": each profile's gaps).
fn profiles() -> [(&'static str, Vec<(Input, String)>); 3] {
    use Input as I;
    let hand = |h: usize, leaf: &str| format!("{}/{leaf}", HANDS[h]);
    // what the Touch and the Index have alike, on both hands
    let common = |list: &mut Vec<(Input, String)>| {
        for h in 0..2 {
            list.extend([
                (I::Click(h), hand(h, "input/thumbstick/click")),
                (I::Trigger(h), hand(h, "input/trigger/value")),
                (I::Squeeze(h), hand(h, "input/squeeze/value")),
                (I::Stick(h), hand(h, "input/thumbstick")),
                (I::Haptic(h), hand(h, "output/haptic")),
            ]);
        }
    };
    let mut touch = vec![
        (I::A, hand(1, "input/a/click")),
        (I::B, hand(1, "input/b/click")),
        (I::X, hand(0, "input/x/click")),
        (I::Y, hand(0, "input/y/click")),
        (I::Menu, hand(0, "input/menu/click")),
    ];
    common(&mut touch);
    let mut index = vec![
        (I::A, hand(1, "input/a/click")),
        (I::B, hand(1, "input/b/click")),
        (I::X, hand(0, "input/a/click")),
        (I::Y, hand(0, "input/b/click")),
        // no menu button (system is the runtime's): a firm press on the
        // left trackpad
        (I::Menu, hand(0, "input/trackpad/force")),
    ];
    common(&mut index);
    let simple = vec![
        (I::A, hand(1, "input/select/click")),
        (I::B, hand(0, "input/select/click")),
        (I::Menu, hand(0, "input/menu/click")),
        (I::Menu, hand(1, "input/menu/click")),
        (I::Haptic(0), hand(0, "output/haptic")),
        (I::Haptic(1), hand(1, "output/haptic")),
    ];
    [
        ("/interaction_profiles/oculus/touch_controller", touch),
        ("/interaction_profiles/valve/index_controller", index),
        ("/interaction_profiles/khr/simple_controller", simple),
    ]
}

/// The action set "gameplay": the controllers as the game's pad.
struct Actions {
    set: xr::ActionSet,
    a: xr::Action<bool>,
    b: xr::Action<bool>,
    x: xr::Action<bool>,
    y: xr::Action<bool>,
    menu: xr::Action<bool>,
    clicks: [xr::Action<bool>; 2],
    triggers: [xr::Action<f32>; 2],
    squeezes: [xr::Action<f32>; 2],
    sticks: [xr::Action<xr::Vector2f>; 2],
    /// One haptic action with both hands as subaction paths.
    haptic: xr::Action<xr::Haptic>,
    hands: [xr::Path; 2],
    /// The newest pad (the hysteresis and the packet number go on from it).
    pad: Pad,
    /// When each hand's pulse was last (re)applied, `None` while still.
    pulsed: [Option<(std::time::Instant, u16)>; 2],
    /// Frames synced, sync failures (for the log).
    synced: u64,
    failures: u64,
}

impl Actions {
    /// Makes the action set, suggests the bindings and attaches it to the
    /// session (once: an attached set can't change).
    fn new(instance: &xr::Instance, session: &xr::Session<xr::Vulkan>) -> Result<Self, String> {
        let path = |p: &str| {
            instance
                .string_to_path(p)
                .map_err(|e| fail(&format!("the path {p}"), e))
        };
        let hands = [path(HANDS[0])?, path(HANDS[1])?];
        let set = instance
            .create_action_set("gameplay", "Gameplay", 0)
            .map_err(|e| fail("no action set", e))?;
        let flag = |name: &str, label: &str| {
            set.create_action::<bool>(name, label, &[])
                .map_err(|e| fail(&format!("the action {name}"), e))
        };
        let value = |name: &str, label: &str| {
            set.create_action::<f32>(name, label, &[])
                .map_err(|e| fail(&format!("the action {name}"), e))
        };
        let stick = |name: &str, label: &str| {
            set.create_action::<xr::Vector2f>(name, label, &[])
                .map_err(|e| fail(&format!("the action {name}"), e))
        };
        let a = Self {
            a: flag("a", "A")?,
            b: flag("b", "B")?,
            x: flag("x", "X")?,
            y: flag("y", "Y")?,
            menu: flag("menu", "Menu")?,
            clicks: [
                flag("left_stick_click", "Left stick click")?,
                flag("right_stick_click", "Right stick click")?,
            ],
            triggers: [
                value("left_trigger", "Left trigger")?,
                value("right_trigger", "Right trigger")?,
            ],
            squeezes: [
                value("left_squeeze", "Left grip")?,
                value("right_squeeze", "Right grip")?,
            ],
            sticks: [
                stick("left_stick", "Left stick")?,
                stick("right_stick", "Right stick")?,
            ],
            haptic: set
                .create_action::<xr::Haptic>("rumble", "Rumble", &hands)
                .map_err(|e| fail("the action rumble", e))?,
            hands,
            set,
            pad: Pad::default(),
            pulsed: [None; 2],
            synced: 0,
            failures: 0,
        };
        let mut suggested = 0;
        for (profile, list) in profiles() {
            let mut paths = Vec::with_capacity(list.len());
            for (input, full) in &list {
                paths.push((*input, path(full)?));
            }
            let bindings: Vec<xr::Binding<'_>> = paths
                .iter()
                .map(|(input, p)| a.binding(*input, *p))
                .collect();
            match path(profile).and_then(|pp| {
                instance
                    .suggest_interaction_profile_bindings(pp, &bindings)
                    .map_err(|e| fail(profile, e))
            }) {
                Ok(()) => suggested += 1,
                Err(e) => crate::log::note(&format!("xr: bindings: {e}")),
            }
        }
        if suggested == 0 {
            return Err("no interaction profile took the bindings".into());
        }
        session
            .attach_action_sets(&[&a.set])
            .map_err(|e| fail("xrAttachSessionActionSets", e))?;
        crate::log::note(&format!(
            "xr: action set gameplay attached ({suggested} of 3 profiles' bindings)"
        ));
        Ok(a)
    }

    /// The binding of `input` to `path`.
    fn binding(&self, input: Input, path: xr::Path) -> xr::Binding<'_> {
        match input {
            Input::A => xr::Binding::new(&self.a, path),
            Input::B => xr::Binding::new(&self.b, path),
            Input::X => xr::Binding::new(&self.x, path),
            Input::Y => xr::Binding::new(&self.y, path),
            Input::Menu => xr::Binding::new(&self.menu, path),
            Input::Click(h) => xr::Binding::new(&self.clicks[h], path),
            Input::Trigger(h) => xr::Binding::new(&self.triggers[h], path),
            Input::Squeeze(h) => xr::Binding::new(&self.squeezes[h], path),
            Input::Stick(h) => xr::Binding::new(&self.sticks[h], path),
            Input::Haptic(_) => xr::Binding::new(&self.haptic, path),
        }
    }

    /// The controllers' state now (after `xrSyncActions`); an input that
    /// can't be read reads as at rest.
    fn read(&self, session: &xr::Session<xr::Vulkan>) -> Result<Controllers, String> {
        let flag = |a: &xr::Action<bool>| {
            a.state(session, xr::Path::NULL)
                .map(|s| s.is_active && s.current_state)
                .map_err(|e| fail("xrGetActionStateBoolean", e))
        };
        let value = |a: &xr::Action<f32>| {
            a.state(session, xr::Path::NULL)
                .map(|s| if s.is_active { s.current_state } else { 0.0 })
                .map_err(|e| fail("xrGetActionStateFloat", e))
        };
        let stick = |a: &xr::Action<xr::Vector2f>| {
            a.state(session, xr::Path::NULL)
                .map(|s| {
                    if s.is_active {
                        [s.current_state.x, s.current_state.y]
                    } else {
                        [0.0; 2]
                    }
                })
                .map_err(|e| fail("xrGetActionStateVector2f", e))
        };
        Ok(Controllers {
            a: flag(&self.a)?,
            b: flag(&self.b)?,
            x: flag(&self.x)?,
            y: flag(&self.y)?,
            menu: flag(&self.menu)?,
            clicks: [flag(&self.clicks[0])?, flag(&self.clicks[1])?],
            triggers: [value(&self.triggers[0])?, value(&self.triggers[1])?],
            squeezes: [value(&self.squeezes[0])?, value(&self.squeezes[1])?],
            sticks: [stick(&self.sticks[0])?, stick(&self.sticks[1])?],
        })
    }

    /// One frame's input: with the focus, `xrSyncActions` and the states
    /// as the game's pad, and the game's rumble on the hands; without it,
    /// nothing pressed and the hands still.
    fn update(&mut self, session: &xr::Session<xr::Vulkan>, focused: bool) {
        let c = if focused {
            match session
                .sync_actions(&[xr::ActiveActionSet::new(&self.set)])
                .map_err(|e| fail("xrSyncActions", e))
                .and_then(|()| self.read(session))
            {
                Ok(c) => {
                    self.synced += 1;
                    if self.synced == 1 {
                        crate::log::note(&format!(
                            "xr: controllers synced and read (first frame with the focus): {c:?}"
                        ));
                    }
                    c
                }
                Err(e) => {
                    self.failures += 1;
                    if self.failures.is_power_of_two() {
                        crate::log::note(&format!("xr: controllers ({}x): {e}", self.failures));
                    }
                    Controllers::default()
                }
            }
        } else {
            Controllers::default()
        };
        self.pad = Pad::map(&c, &self.pad);
        crate::xr::set_pad(self.pad);
        let motors = if focused { crate::xr::rumble() } else { [0; 2] };
        self.rumble(session, motors);
    }

    /// The game's motors (left, right) on the hands (left, right):
    /// renewed pulses while on, stopped when it goes to 0.
    fn rumble(&mut self, session: &xr::Session<xr::Vulkan>, motors: [u16; 2]) {
        let now = std::time::Instant::now();
        for hand in 0..2 {
            let speed = motors[hand];
            let path = self.hands[hand];
            if speed == 0 {
                if self.pulsed[hand].take().is_some() {
                    let _ = self.haptic.stop_feedback(session, path);
                }
                continue;
            }
            let due = self.pulsed[hand]
                .is_none_or(|(at, was)| was != speed || now.duration_since(at) >= RUMBLE_RENEW);
            if !due {
                continue;
            }
            let pulse = xr::HapticVibration::new()
                .amplitude(f32::from(speed) / 65535.0)
                .duration(xr::Duration::from_nanos(
                    i64::try_from(RUMBLE_PULSE.as_nanos()).unwrap_or(i64::MAX),
                ))
                .frequency(xr::FREQUENCY_UNSPECIFIED);
            if let Err(e) = self.haptic.apply_feedback(session, path, &pulse) {
                self.failures += 1;
                if self.failures.is_power_of_two() {
                    crate::log::note(&format!("xr: haptics ({}x): {e}", self.failures));
                }
            }
            self.pulsed[hand] = Some((now, speed));
        }
    }
}

impl Xr {
    /// The controllers for the game's next update (before `xrWaitFrame`).
    fn input(&mut self) {
        let focused = self.running && self.state == xr::SessionState::FOCUSED;
        if let Some(a) = self.actions.as_mut() {
            a.update(&self.session, focused);
        }
    }

    /// Handles the runtime's events: the session's state, a recentre, the
    /// end.
    fn poll(&mut self) {
        let mut buf = xr::EventDataBuffer::new();
        loop {
            let event = match self.instance.poll_event(&mut buf) {
                Ok(Some(e)) => e,
                Ok(None) => break,
                Err(e) => {
                    crate::log::note(&format!("xr: events: {e}"));
                    break;
                }
            };
            match event {
                xr::Event::SessionStateChanged(s) => {
                    self.state = s.state();
                    crate::log::note(&format!("xr: session {:?}", self.state));
                    match self.state {
                        xr::SessionState::READY => match self.session.begin(VIEW_TYPE) {
                            Ok(_) => {
                                self.running = true;
                                self.next = None;
                            }
                            Err(e) => crate::xr::set_status(
                                Status::Ended,
                                &format!("the session didn't begin: {e}"),
                            ),
                        },
                        xr::SessionState::STOPPING => {
                            self.running = false;
                            self.next = None;
                            let _ = self.session.end();
                        }
                        xr::SessionState::EXITING | xr::SessionState::LOSS_PENDING => {
                            self.running = false;
                            self.ended = true;
                            crate::xr::set_status(Status::Ended, "the runtime ended VR");
                        }
                        _ => {}
                    }
                }
                // the runtime's recentre: once the change is in effect
                xr::Event::ReferenceSpaceChangePending(e) => {
                    self.recenter_at = Some(e.change_time());
                }
                xr::Event::InstanceLossPending(_) => {
                    self.running = false;
                    self.ended = true;
                    crate::xr::set_status(Status::Ended, "the OpenXR runtime is going away");
                }
                _ => {}
            }
        }
        if self.ended {
            return;
        }
        let shown = self.running
            && matches!(
                self.state,
                xr::SessionState::VISIBLE | xr::SessionState::FOCUSED
            );
        crate::xr::set_status(if shown { Status::Running } else { Status::Idle }, "");
    }

    /// `size` scaled down (keeping its shape) to what the system's
    /// swapchains can hold.
    fn fit(&self, size: (u32, u32)) -> (u32, u32) {
        let max = self
            .instance
            .system_properties(self.system)
            .map_or((u32::MAX, u32::MAX), |p| {
                (
                    p.graphics_properties.max_swapchain_image_width,
                    p.graphics_properties.max_swapchain_image_height,
                )
            });
        let scale = f64::min(
            1.0,
            f64::min(
                f64::from(max.0) / f64::from(size.0.max(1)),
                f64::from(max.1) / f64::from(size.1.max(1)),
            ),
        );
        (
            ((f64::from(size.0) * scale) as u32).max(1),
            ((f64::from(size.1) * scale) as u32).max(1),
        )
    }

    /// A swapchain for a source of `size` for `which` (remade when the size
    /// changes).
    fn chain(&mut self, device: &w::Device, which: bool, size: (u32, u32)) -> Result<(), String> {
        let fitted = self.fit(size);
        let slot = if which { &self.world } else { &self.ui };
        if slot.as_ref().is_some_and(|c| c.size == fitted) {
            return Ok(());
        }
        let (vk_format, format) = self.format;
        let size = self.fit(size);
        let swapchain = self
            .session
            .create_swapchain(&xr::SwapchainCreateInfo {
                create_flags: xr::SwapchainCreateFlags::EMPTY,
                usage_flags: xr::SwapchainUsageFlags::COLOR_ATTACHMENT
                    | xr::SwapchainUsageFlags::SAMPLED,
                format: vk_format.as_raw() as u32,
                sample_count: 1,
                width: size.0,
                height: size.1,
                face_count: 1,
                array_size: 1,
                mip_count: 1,
            })
            .map_err(|e| fail("no swapchain", e))?;
        let images = swapchain
            .enumerate_images()
            .map_err(|e| fail("no swapchain images", e))?;
        let hal_desc = w::hal::TextureDescriptor {
            label: Some("xr swapchain"),
            size: w::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: w::TextureDimension::D2,
            format,
            usage: w::TextureUses::COLOR_TARGET,
            memory_flags: w::hal::MemoryFlags::empty(),
            view_formats: vec![],
        };
        let desc = w::TextureDescriptor {
            label: Some("xr swapchain"),
            size: hal_desc.size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: w::TextureDimension::D2,
            format,
            usage: w::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        };
        let mut views = Vec::with_capacity(images.len());
        for image in images {
            let view = {
                // SAFETY: the image is the runtime's, alive as long as the
                // swapchain (kept beside the views, dropped with them); the
                // drop callback keeps wgpu-hal from destroying it, and it
                // only ever is a colour target, as the runtime hands it over.
                let hal = unsafe {
                    device
                        .as_hal::<w::hal::api::Vulkan>()
                        .ok_or("not a Vulkan device")?
                        .texture_from_raw(
                            vk::Image::from_raw(image),
                            &hal_desc,
                            Some(Box::new(|| {})),
                            w::hal::vulkan::TextureMemory::External,
                        )
                };
                // SAFETY: made above on this device, a colour target.
                let tex = unsafe {
                    device.create_texture_from_hal::<w::hal::api::Vulkan>(
                        hal,
                        &desc,
                        w::TextureUses::COLOR_TARGET,
                    )
                };
                tex.create_view(&w::TextureViewDescriptor::default())
            };
            views.push(view);
        }
        let chain = Chain {
            views,
            swapchain,
            size,
        };
        // the old chain's images may still be drawn into
        let _ = device.poll(w::PollType::Wait {
            submission_index: None,
            timeout: None,
        });
        if which {
            self.world = Some(chain);
        } else {
            self.ui = Some(chain);
        }
        Ok(())
    }

    /// Draws `draws` into the next image of `which` and releases it.
    fn fill(
        &mut self,
        device: &w::Device,
        queue: &w::Queue,
        which: bool,
        draws: &[Draw<'_>],
    ) -> Result<(), String> {
        let format = self.format.1;
        if self.blit.as_ref().is_none_or(|b| b.format != format) {
            self.blit = Some(Blit::new(device, format));
        }
        let (Some(blit), Some(chain)) = (
            self.blit.as_ref(),
            if which {
                self.world.as_mut()
            } else {
                self.ui.as_mut()
            },
        ) else {
            return Ok(());
        };
        let i = chain
            .swapchain
            .acquire_image()
            .map_err(|e| fail("no swapchain image", e))? as usize;
        chain
            .swapchain
            .wait_image(xr::Duration::INFINITE)
            .map_err(|e| fail("the swapchain image", e))?;
        // the work that writes the image is on the queue before its release
        blit.run(device, queue, &chain.views[i], draws);
        chain
            .swapchain
            .release_image()
            .map_err(|e| fail("the swapchain image's release", e))
    }

    /// Waits for the next frame and locates the head for it (the
    /// controllers first: the game's next update reads them).
    fn wait(&mut self) -> Result<(), String> {
        self.input();
        let state = self.waiter.wait().map_err(|e| fail("xrWaitFrame", e))?;
        if self
            .recenter_at
            .is_some_and(|t| state.predicted_display_time.as_nanos() >= t.as_nanos())
        {
            self.recenter_at = None;
            crate::xr::recenter();
        }
        let period = state.predicted_display_period.as_nanos();
        if period > 0 {
            crate::xr::set_refresh_hz(1e9 / period as f32);
        }
        if let Ok(loc) = self
            .head_space
            .locate(&self.space, state.predicted_display_time)
            && loc
                .location_flags
                .contains(xr::SpaceLocationFlags::ORIENTATION_VALID)
        {
            let o = loc.pose.orientation;
            let p = loc.pose.position;
            crate::xr::set_head(Quat([o.x, o.y, o.z, o.w]), [p.x, p.y, p.z]);
        }
        if let Ok((_, views)) =
            self.session
                .locate_views(VIEW_TYPE, state.predicted_display_time, &self.space)
        {
            let mut all: Option<Tangents> = None;
            for v in &views {
                let t = tangents(v.fov);
                all = Some(all.map_or(t, |a| Tangents {
                    left: a.left.min(t.left),
                    right: a.right.max(t.right),
                    up: a.up.max(t.up),
                    down: a.down.min(t.down),
                }));
            }
            if let Some(t) = all {
                crate::xr::set_eyes(t);
            }
        }
        self.next = Some(state);
        Ok(())
    }

    /// The game's frame into the headset: `world` (the layer's copy of it,
    /// `None` for a frame without one) and `ui` (the back buffer), with the
    /// mod's views. The game's commands are on the queue already.
    pub(super) fn present(
        &mut self,
        device: &w::Device,
        queue: &w::Queue,
        world: Option<&w::Texture>,
        ui: &w::Texture,
        view: FrameView,
    ) {
        self.poll();
        if !self.running {
            // nothing pressed, the hands still
            self.input();
            return;
        }
        if let Err(e) = self.frame(device, queue, world, ui, view) {
            self.problem(&e);
            self.next = None;
        }
    }

    /// A problem in a frame, noted the 1st, 2nd, 4th, 8th... time.
    fn problem(&mut self, what: &str) {
        self.problems += 1;
        if self.problems.is_power_of_two() {
            crate::log::note(&format!("xr: {what} ({} so far)", self.problems));
        }
    }

    /// Whether the runtime ended the session: the back end drops it.
    pub(super) fn ended(&self) -> bool {
        self.ended
    }

    /// The frame's layers into their swapchains: the world (head look) and
    /// the UI, or everything onto the UI's (`views`: the game's extent and
    /// the drawn one). Which layers have an image: (world, UI).
    fn draw_layers(
        &mut self,
        device: &w::Device,
        queue: &w::Queue,
        world: Option<&w::Texture>,
        world_quad: Option<&w::Texture>,
        ui: &w::Texture,
        (game, render): (Tangents, Tangents),
    ) -> Result<(bool, bool), String> {
        let full = [0.0, 0.0, 1.0, 1.0];
        let mut world_ok = false;
        if let Some(src) = world_quad {
            self.chain(device, true, (src.width(), src.height()))?;
            let draws = [Draw {
                src,
                crop: full,
                alpha: Alpha::Opaque,
            }];
            self.fill(device, queue, true, &draws)?;
            world_ok = true;
        }
        self.chain(device, false, (ui.width(), ui.height()))?;
        let ui_draw = |alpha| Draw {
            src: ui,
            crop: full,
            alpha,
        };
        match (world, world_quad) {
            // the UI alone over transparency
            (_, Some(_)) => {
                self.fill(device, queue, false, &[ui_draw(Alpha::Premultiplied)])?;
            }
            // flat: the game's part of the world under the UI
            (Some(w), None) => {
                let under = Draw {
                    src: w,
                    crop: crop(game, render),
                    alpha: Alpha::Opaque,
                };
                self.fill(
                    device,
                    queue,
                    false,
                    &[under, ui_draw(Alpha::Premultiplied)],
                )?;
            }
            // no split: the whole frame
            (None, None) => {
                self.fill(device, queue, false, &[ui_draw(Alpha::Opaque)])?;
            }
        }
        Ok((world_ok, true))
    }

    fn frame(
        &mut self,
        device: &w::Device,
        queue: &w::Queue,
        world: Option<&w::Texture>,
        ui: &w::Texture,
        view: FrameView,
    ) -> Result<(), String> {
        if self.next.is_none() {
            self.wait()?;
        }
        let Some(state) = self.next.take() else {
            return Ok(());
        };
        self.stream.begin().map_err(|e| fail("xrBeginFrame", e))?;
        let game = if view.game.is_valid() {
            view.game
        } else {
            // no mod view: the frame's own shape at 60 degrees high
            let aspect = ui.width() as f32 / ui.height().max(1) as f32;
            Tangents::from_fovy(std::f32::consts::FRAC_PI_3, aspect)
        };
        let render = if view.render.is_valid() {
            view.render
        } else {
            game
        };
        // the world quad: a world, head look on; else everything on the UI quad
        let world_quad = world.filter(|_| !view.flat);
        let drawn = if state.should_render {
            self.draw_layers(device, queue, world, world_quad, ui, (game, render))
        } else {
            Ok((false, false))
        };
        let layers_ok = drawn.clone().unwrap_or((false, false));
        if let Err(e) = drawn {
            // a swapchain in trouble: no layers this frame, new chains next
            self.problem(&e);
            let _ = device.poll(w::PollType::Wait {
                submission_index: None,
                timeout: None,
            });
            self.world = None;
            self.ui = None;
        }
        let forward = crate::xr::forward();
        let origin = crate::xr::origin();
        let world_pose = quad(
            (forward * view.head).normalized(),
            origin,
            render,
            WORLD_DISTANCE,
        );
        let ui_pose = quad(forward, origin, game, self.ui_distance);
        let world_layer = self.world.as_ref().filter(|_| layers_ok.0).map(|c| {
            xr::CompositionLayerQuad::new()
                .space(&self.space)
                .eye_visibility(xr::EyeVisibility::BOTH)
                .sub_image(c.sub_image())
                .pose(world_pose.0)
                .size(world_pose.1)
        });
        let ui_flags = if world_quad.is_some() {
            xr::CompositionLayerFlags::BLEND_TEXTURE_SOURCE_ALPHA
        } else {
            xr::CompositionLayerFlags::EMPTY
        };
        let ui_layer = self.ui.as_ref().filter(|_| layers_ok.1).map(|c| {
            xr::CompositionLayerQuad::new()
                .layer_flags(ui_flags)
                .space(&self.space)
                .eye_visibility(xr::EyeVisibility::BOTH)
                .sub_image(c.sub_image())
                .pose(ui_pose.0)
                .size(ui_pose.1)
        });
        let mut layers: Vec<&xr::CompositionLayerBase<'_, xr::Vulkan>> = Vec::with_capacity(2);
        if let Some(l) = &world_layer {
            layers.push(l);
        }
        if let Some(l) = &ui_layer {
            layers.push(l);
        }
        self.stream
            .end(state.predicted_display_time, self.blend, &layers)
            .map_err(|e| fail("xrEndFrame", e))?;
        self.frames += 1;
        if self.frames % 300 == 1 {
            let h = view.head.0;
            crate::log::note(&format!(
                "xr: frame {}: {} layer(s), {}, head ({:.3} {:.3} {:.3} {:.3}), drawn {:.3}..{:.3} x {:.3}..{:.3}, game {:.3}..{:.3} x {:.3}..{:.3}",
                self.frames,
                layers.len(),
                if view.flat { "flat" } else { "head look" },
                h[0],
                h[1],
                h[2],
                h[3],
                render.left,
                render.right,
                render.down,
                render.up,
                game.left,
                game.right,
                game.down,
                game.up
            ));
        }
        self.wait()
    }

    /// Whether frames go to the headset now.
    pub(super) fn running(&self) -> bool {
        self.running
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quad_covers_its_extent_at_its_distance() {
        let t = Tangents {
            left: -1.0,
            right: 0.5,
            up: 0.25,
            down: -0.75,
        };
        let (pose, size) = quad(Quat::IDENTITY, [0.0, 1.0, 0.0], t, 2.0);
        assert!((size.width - 3.0).abs() < 1e-6 && (size.height - 2.0).abs() < 1e-6);
        // the centre: x (-2 + 1) / 2, y 1 + (0.5 - 1.5) / 2, z -2
        assert!((pose.position.x + 0.5).abs() < 1e-6);
        assert!((pose.position.y - 0.5).abs() < 1e-6);
        assert!((pose.position.z + 2.0).abs() < 1e-6);
    }

    #[test]
    fn a_quad_turns_with_its_orientation() {
        // 90 degrees left: forward -z becomes -x
        let (s, c) = std::f32::consts::FRAC_PI_4.sin_cos();
        let t = Tangents::from_fovy(1.0, 1.0);
        let (pose, _) = quad(Quat([0.0, s, 0.0, c]), [0.0; 3], t, 10.0);
        assert!((pose.position.x + 10.0).abs() < 1e-4 && pose.position.z.abs() < 1e-4);
    }

    #[test]
    fn the_crop_is_the_game_view_within_the_drawn_one() {
        let game = Tangents::from_fovy(1.0, 16.0 / 9.0);
        assert_eq!(crop(game, game), [0.0, 0.0, 1.0, 1.0]);
        let render = Tangents {
            left: game.left * 2.0,
            right: game.right * 2.0,
            up: game.up * 2.0,
            down: game.down * 2.0,
        };
        let c = crop(game, render);
        for (got, want) in c.iter().zip([0.25, 0.25, 0.5, 0.5]) {
            assert!((got - want).abs() < 1e-6, "{c:?}");
        }
    }

    /// A device on any adapter (lavapipe without a GPU), `None` without.
    fn gpu() -> Option<(w::Device, w::Queue)> {
        let instance = w::Instance::new(w::InstanceDescriptor::new_without_display_handle());
        let adapter =
            pollster::block_on(instance.request_adapter(&w::RequestAdapterOptions::default()))
                .ok()?;
        pollster::block_on(adapter.request_device(&w::DeviceDescriptor::default())).ok()
    }

    /// One pixel of `rgba` (`Rgba8Unorm`) through the blit into an sRGB
    /// target, read back.
    fn blit_one(device: &w::Device, queue: &w::Queue, layers: &[([u8; 4], Alpha)]) -> [u8; 4] {
        let make = |px: [u8; 4], usage| {
            let t = device.create_texture(&w::TextureDescriptor {
                label: None,
                size: w::Extent3d {
                    width: 1,
                    height: 1,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: w::TextureDimension::D2,
                format: w::TextureFormat::Rgba8Unorm,
                usage,
                view_formats: &[],
            });
            queue.write_texture(
                t.as_image_copy(),
                &px,
                w::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(4),
                    rows_per_image: Some(1),
                },
                t.size(),
            );
            t
        };
        let sources: Vec<w::Texture> = layers
            .iter()
            .map(|(px, _)| {
                make(
                    *px,
                    w::TextureUsages::TEXTURE_BINDING | w::TextureUsages::COPY_DST,
                )
            })
            .collect();
        let target = device.create_texture(&w::TextureDescriptor {
            label: None,
            size: w::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: w::TextureDimension::D2,
            format: w::TextureFormat::Rgba8UnormSrgb,
            usage: w::TextureUsages::RENDER_ATTACHMENT | w::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let draws: Vec<Draw<'_>> = sources
            .iter()
            .zip(layers)
            .map(|(src, (_, alpha))| Draw {
                src,
                crop: [0.0, 0.0, 1.0, 1.0],
                alpha: *alpha,
            })
            .collect();
        let blit = Blit::new(device, w::TextureFormat::Rgba8UnormSrgb);
        blit.run(
            device,
            queue,
            &target.create_view(&w::TextureViewDescriptor::default()),
            &draws,
        );
        let out = device.create_buffer(&w::BufferDescriptor {
            label: None,
            size: 256,
            usage: w::BufferUsages::COPY_DST | w::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = device.create_command_encoder(&w::CommandEncoderDescriptor::default());
        enc.copy_texture_to_buffer(
            target.as_image_copy(),
            w::TexelCopyBufferInfo {
                buffer: &out,
                layout: w::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(256),
                    rows_per_image: Some(1),
                },
            },
            target.size(),
        );
        let index = queue.submit([enc.finish()]);
        // no game run behind the test: nothing is ever overdue
        let bytes = super::super::map_read(device, &out, index, &std::sync::Weak::new())
            .expect("read back");
        [bytes[0], bytes[1], bytes[2], bytes[3]]
    }

    fn near(a: [u8; 4], b: [u8; 4]) -> bool {
        a.iter().zip(b).all(|(x, y)| x.abs_diff(y) <= 1)
    }

    #[test]
    fn the_blit_keeps_the_games_colours_in_an_srgb_swapchain() {
        let Some((device, queue)) = gpu() else {
            eprintln!("no wgpu adapter: skipped");
            return;
        };
        // opaque: the stored bytes come back (decoded, then encoded again);
        // alpha becomes 1
        let got = blit_one(&device, &queue, &[([200, 128, 30, 0], Alpha::Opaque)]);
        assert!(near(got, [200, 128, 30, 255]), "{got:?}");
        // premultiplied: half-covered 128 grey stays half-covered; its
        // colour is linear 0.2158 x 0.5, stored as sRGB 93
        let got = blit_one(
            &device,
            &queue,
            &[([64, 64, 64, 128], Alpha::Premultiplied)],
        );
        assert!(near(got, [93, 93, 93, 128]), "{got:?}");
        // nothing covered stays transparent
        let got = blit_one(&device, &queue, &[([0, 0, 0, 0], Alpha::Premultiplied)]);
        assert_eq!(got, [0, 0, 0, 0]);
        // additive light over nothing keeps its colour, without coverage
        let got = blit_one(&device, &queue, &[([64, 64, 64, 0], Alpha::Premultiplied)]);
        assert!(near(got, [64, 64, 64, 0]), "{got:?}");
        // the UI over the world: fully covering UI wins, transparent UI keeps it
        let got = blit_one(
            &device,
            &queue,
            &[
                ([10, 20, 30, 0], Alpha::Opaque),
                ([255, 0, 0, 255], Alpha::Premultiplied),
            ],
        );
        assert!(near(got, [255, 0, 0, 255]), "{got:?}");
        let got = blit_one(
            &device,
            &queue,
            &[
                ([10, 20, 30, 0], Alpha::Opaque),
                ([0, 0, 0, 0], Alpha::Premultiplied),
            ],
        );
        assert!(near(got, [10, 20, 30, 255]), "{got:?}");
    }
}
