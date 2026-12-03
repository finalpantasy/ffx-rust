//! Output tests for the wgpu back end: synthetic call sequences with known
//! pixels, read back from the GPU once at the end. They check what the
//! recording and its replay produce, not how a flush batches it into
//! passes, so they hold across any change to the batching: a clear that is
//! dropped or moved, a copy or resolve replayed out of order, a draw lost
//! at a target change, or a back buffer of the wrong size changes a pixel.
//!
//! The fixture is the composite's shaders and states (`composite.hlsl`):
//! a quad over the viewport that loads one texel of the bound 16 x 8
//! texture per pixel (texel `x = floor(u * 16)`, `u` across the viewport),
//! blended `ONE`, `INV_SRC_ALPHA` (premultiplied). An opaque texture
//! replaces the target; a texture with alpha 0 adds to it. Every value is
//! an 8-bit level and every clear a multiple of 0.2 (51 levels), so the
//! expected bytes are exact on any adapter.

use super::*;

/// Object ids.
const BACK: u32 = 1;
const BACK_RTV: u32 = 2;
const VS: u32 = 30;
const PS: u32 = 31;
const BLEND: u32 = 32;
const RASTER: u32 = 33;
/// Opaque red (200, 0, 0, 255), its view.
const RED: u32 = 40;
const RED_SRV: u32 = 41;
/// Blue to add (0, 0, 40, alpha 0), its view.
const ADD: u32 = 42;
const ADD_SRV: u32 = 43;
/// Opaque green (0, 150, 0, 255), its view.
const GREEN: u32 = 44;
const GREEN_SRV: u32 = 45;
/// A 16 x 8 render target and shader resource, its two views.
const TARGET: u32 = 50;
const TARGET_RTV: u32 = 51;
const TARGET_SRV: u32 = 52;
/// A 16 x 8 shader resource that `TARGET` is copied into.
const COPY: u32 = 53;
const COPY_SRV: u32 = 54;
/// A 16 x 8 target with 4 samples, the single-sampled texture it is
/// resolved into, and their views.
const MSAA: u32 = 60;
const MSAA_RTV: u32 = 61;
const RESOLVED: u32 = 62;
const RESOLVED_SRV: u32 = 63;

/// `DXGI_FORMAT_R8G8B8A8_UNORM`.
const RGBA8: u32 = 28;
/// Bind flags: shader resource, render target.
const SRV_BIND: u32 = 0x8;
const RTV_BIND: u32 = 0x20;

fn texture_desc(samples: u32, bind: u32) -> [u32; 11] {
    // 16 x 8, 1 mip, 1 layer, RGBA8, samples, quality 0, DEFAULT, bind
    [16, 8, 1, 1, RGBA8, samples, 0, 0, bind, 0, 0]
}

fn view(class: usize, resource: u32) -> Create<'static> {
    Create::View {
        class,
        resource,
        desc: None,
    }
}

fn texture(g: &mut dyn Backend, id: u32, desc: [u32; 11], init: &[(u32, u32, Vec<u8>)]) {
    let t = Create::Texture {
        dims: 2,
        desc: &desc,
        init,
    };
    assert_eq!(g.create(id, &t), S_OK, "texture {id}");
}

/// A 16 x 8 RGBA8 shader resource of one texel value, and its view.
fn uniform(g: &mut dyn Backend, id: u32, srv: u32, rgba: [u8; 4]) {
    texture(
        g,
        id,
        texture_desc(1, SRV_BIND),
        &[(64, 0, rgba.repeat(16 * 8))],
    );
    assert_eq!(g.create(srv, &view(class::SRV, id)), S_OK);
}

/// A device with a 16 x 8 back buffer and its view, the three uniform
/// textures and the composite's shaders and states bound; `None` without
/// an adapter (the test is skipped).
fn fixture() -> Option<Wgpu> {
    use super::super::composite::{PS_DXBC, VS_DXBC, blend_desc, raster_desc};
    let mut g = Wgpu::new(None);
    let mut desc = [0u32; 15];
    desc[0] = 16;
    desc[1] = 8;
    desc[4] = RGBA8;
    desc[7] = 1;
    desc[9] = 0x20;
    if g.create_device(&SwapChainDesc(desc), 0) != S_OK {
        return None;
    }
    if let Some(dev) = &g.dev {
        let ai = dev.adapter.get_info();
        eprintln!("adapter: {} ({:?})", ai.name, ai.backend);
    }
    assert_eq!(g.back_buffer(BACK), S_OK);
    assert_eq!(g.create(BACK_RTV, &view(class::RTV, BACK)), S_OK);
    uniform(&mut g, RED, RED_SRV, [200, 0, 0, 255]);
    uniform(&mut g, ADD, ADD_SRV, [0, 0, 40, 0]);
    uniform(&mut g, GREEN, GREEN_SRV, [0, 150, 0, 255]);
    for (id, stage, bytecode) in [(VS, b'v', &VS_DXBC[..]), (PS, b'p', &PS_DXBC[..])] {
        assert_eq!(g.create(id, &Create::Shader { stage, bytecode }), S_OK);
    }
    for (id, kind, desc) in [
        (BLEND, StateKind::Blend, blend_desc()),
        (RASTER, StateKind::Raster, raster_desc()),
    ] {
        let desc = &desc[..];
        assert_eq!(g.create(id, &Create::State { kind, desc }), S_OK);
    }
    g.op(&Op::Raster(RASTER));
    g.op(&Op::Blend(BLEND, [1.0; 4], u32::MAX));
    g.op(&Op::InputLayout(0));
    // D3D11_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP
    g.op(&Op::Topology(5));
    g.op(&Op::Shader(b'v', VS));
    g.op(&Op::Shader(b'g', 0));
    g.op(&Op::Shader(b'p', PS));
    Some(g)
}

/// The quad over columns `x .. x + w` (full height `h`) of the bound
/// target, reading the texture behind `srv`.
fn quad(g: &mut dyn Backend, srv: u32, x: u32, w: u32, h: u32) {
    g.op(&Op::Viewports(&[[
        x as f32, 0.0, w as f32, h as f32, 0.0, 1.0,
    ]]));
    g.op(&Op::Resources(b'p', 0, &[srv]));
    g.op(&Op::Draw(DrawKind::Plain, [4, 0, 0, 0, 0]));
}

/// A colour from RGB levels in units of 0.2 (51 levels), opaque.
fn clear(r: u8, g: u8, b: u8) -> [f32; 4] {
    [
        f32::from(r) * 0.2,
        f32::from(g) * 0.2,
        f32::from(b) * 0.2,
        1.0,
    ]
}

/// The pixels of a BGRA image, by column, that differ from `expect`
/// (column -> RGBA), with the column, row and both values.
fn wrong(
    (w, h, px): &(u32, u32, Vec<u8>),
    expect: impl Fn(u32) -> [u8; 4],
) -> Vec<(u32, u32, [u8; 4], [u8; 4])> {
    let mut out = Vec::new();
    for y in 0..*h {
        for x in 0..*w {
            let i = ((y * w + x) * 4) as usize;
            // BGRA as read back, to RGBA
            let got = [px[i + 2], px[i + 1], px[i], px[i + 3]];
            let want = expect(x);
            if got != want {
                out.push((x, y, got, want));
            }
        }
    }
    out
}

/// Clears between draws, two draws on the same attachments, a target
/// change and back, a copy, and a multisampled resolve, in one recording
/// read back once. Each 2-pixel column of the back buffer shows one step:
///
/// | x      | step                                                    | RGBA            |
/// |--------|---------------------------------------------------------|-----------------|
/// | 0, 1   | clear, red, clear: the second clear wipes the red       | 0, 0, 102       |
/// | 2, 3   | blue added after the second clear                       | 0, 0, 142       |
/// | 4, 5   | red, then blue added on the same attachments            | 200, 0, 40      |
/// | 6, 7   | blue added after a draw on another target and back      | 0, 0, 142       |
/// | 8, 9   | that target: texel 4 drawn green, texel 12 cleared red  | green / 153,0,0 |
/// | 10, 11 | its copy, taken before the target is cleared again      | as 8, 9         |
/// | 12, 13 | the target after the clear that follows the copy        | 0, 204, 0       |
/// | 14, 15 | the resolve of a 4x target: red drawn, the rest cleared | red / 0,0,153   |
///
/// A clear dropped, a clear or copy or resolve moved past its neighbours,
/// or the draws of one pass reordered, changes a column.
/// The recording of that test on any back end (`g` after [`fixture`]'s).
fn clears_scenario(g: &mut dyn Backend) {
    texture(g, TARGET, texture_desc(1, RTV_BIND | SRV_BIND), &[]);
    assert_eq!(g.create(TARGET_RTV, &view(class::RTV, TARGET)), S_OK);
    assert_eq!(g.create(TARGET_SRV, &view(class::SRV, TARGET)), S_OK);
    texture(g, COPY, texture_desc(1, SRV_BIND), &[]);
    assert_eq!(g.create(COPY_SRV, &view(class::SRV, COPY)), S_OK);
    texture(g, MSAA, texture_desc(4, RTV_BIND), &[]);
    assert_eq!(g.create(MSAA_RTV, &view(class::RTV, MSAA)), S_OK);
    texture(g, RESOLVED, texture_desc(1, RTV_BIND | SRV_BIND), &[]);
    assert_eq!(g.create(RESOLVED_SRV, &view(class::SRV, RESOLVED)), S_OK);

    // columns 0-1: clear, draw, clear (between draws)
    g.op(&Op::Targets(&[BACK_RTV], 0));
    g.op(&Op::ClearTarget(BACK_RTV, clear(1, 1, 1)));
    quad(g, RED_SRV, 0, 2, 8);
    g.op(&Op::ClearTarget(BACK_RTV, clear(0, 0, 2)));
    // columns 2-3: a draw over the second clear
    quad(g, ADD_SRV, 2, 2, 8);
    // columns 4-5: two draws sharing the attachments (order matters)
    quad(g, RED_SRV, 4, 2, 8);
    quad(g, ADD_SRV, 4, 2, 8);
    // another target: cleared red, its left half drawn green
    g.op(&Op::Targets(&[TARGET_RTV], 0));
    g.op(&Op::ClearTarget(TARGET_RTV, clear(3, 0, 0)));
    quad(g, GREEN_SRV, 0, 8, 8);
    // and back: columns 6-7, then the target itself at 8-9
    g.op(&Op::Targets(&[BACK_RTV], 0));
    quad(g, ADD_SRV, 6, 2, 8);
    quad(g, TARGET_SRV, 8, 2, 8);
    // a copy of the target, then the target cleared: 10-11 and 12-13
    g.op(&Op::Copy(COPY, TARGET));
    g.op(&Op::ClearTarget(TARGET_RTV, clear(0, 4, 0)));
    quad(g, COPY_SRV, 10, 2, 8);
    quad(g, TARGET_SRV, 12, 2, 8);
    // 4x target: cleared blue, its left half drawn red, resolved; 14-15
    g.op(&Op::Targets(&[MSAA_RTV], 0));
    g.op(&Op::ClearTarget(MSAA_RTV, clear(0, 0, 3)));
    quad(g, RED_SRV, 0, 8, 8);
    g.op(&Op::Resolve([RESOLVED, 0, MSAA, 0, RGBA8]));
    g.op(&Op::Targets(&[BACK_RTV], 0));
    quad(g, RESOLVED_SRV, 14, 2, 8);
}

/// The columns' pixels the recording of [`clears_scenario`] must give.
fn check_clears(image: &(u32, u32, Vec<u8>)) {
    assert_eq!((image.0, image.1), (16, 8));
    let bad = wrong(image, |x| match x {
        0 | 1 => [0, 0, 102, 255],
        2 | 3 | 6 | 7 => [0, 0, 142, 255],
        4 | 5 => [200, 0, 40, 255],
        8 | 10 => [0, 150, 0, 255],
        9 | 11 => [153, 0, 0, 255],
        12 | 13 => [0, 204, 0, 255],
        14 => [200, 0, 0, 255],
        _ => [0, 0, 153, 255],
    });
    assert!(bad.is_empty(), "(x, y, got, want): {bad:?}");
}

#[test]
fn clears_copies_resolves_and_target_changes_keep_their_order() {
    let Some(mut g) = fixture() else {
        eprintln!("no wgpu adapter: skipped");
        return;
    };
    clears_scenario(&mut g);
    assert!(g.problems().is_empty(), "{:?}", g.problems());
    let image = g.back_buffer_image().expect("an image");
    check_clears(&image);
    assert!(g.problems().is_empty(), "{:?}", g.problems());
}

/// The same recording through the render worker
/// ([`super::super::async_backend`]): the pixels do not change.
#[test]
fn the_render_worker_keeps_the_clears_copies_and_resolves() {
    let Some(g) = fixture() else {
        eprintln!("no wgpu adapter: skipped");
        return;
    };
    let mut g = super::super::async_backend::AsyncBackend::new(Box::new(g), std::sync::Weak::new());
    clears_scenario(&mut g);
    let image = g.back_buffer_image().expect("an image");
    check_clears(&image);
}

/// One frame at the back buffer's current size `(w, h)`: a new view of
/// it, cleared, the left `w / 2` columns drawn red, blue added over the
/// whole buffer, presented, read back and checked, the view released.
fn frame_at(g: &mut dyn Backend, (w, h): (u32, u32), level: u8) {
    assert_eq!(g.back_buffer(BACK), S_OK);
    assert_eq!(g.back_buffer_size(), Some((w, h)));
    assert_eq!(g.create(BACK_RTV, &view(class::RTV, BACK)), S_OK);
    g.op(&Op::Targets(&[BACK_RTV], 0));
    g.op(&Op::ClearTarget(BACK_RTV, clear(0, level, 0)));
    quad(g, RED_SRV, 0, w / 2, h);
    quad(g, ADD_SRV, 0, w, h);
    assert_eq!(g.present(0, 0), S_OK);
    let image = g.back_buffer_image().expect("an image");
    assert_eq!(
        (image.0, image.1, image.2.len()),
        (w, h, (w * h * 4) as usize)
    );
    let green = 51 * level;
    let bad = wrong(&image, |x| {
        if x < w / 2 {
            [200, 0, 40, 255]
        } else {
            [0, green, 40, 255]
        }
    });
    assert!(bad.is_empty(), "at {w} x {h} (x, y, got, want): {bad:?}");
    // DXGI: every reference released before ResizeBuffers
    g.op(&Op::Targets(&[], 0));
    g.release(BACK_RTV);
}

/// Successive `ResizeBuffers` with no window: grow (to a width whose rows
/// need padding to 256 bytes when read back), shrink to odd sizes, a zero
/// on one axis (that axis keeps the current size), and back to the first
/// size. Every size gets a frame drawn, presented and read back, the last
/// one at the first size.
fn resize_sequence(g: &mut dyn Backend) {
    g.release(BACK_RTV);
    frame_at(g, (16, 8), 1);
    for (i, (ask, got)) in [
        ((100, 30), (100, 30)),
        ((7, 3), (7, 3)),
        ((0, 5), (7, 5)),
        ((9, 0), (9, 5)),
        ((16, 8), (16, 8)),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(
            g.resize_buffers(BACK, ask.0, ask.1, 0),
            Some(got),
            "{ask:?}"
        );
        // the old buffer is gone until the next GetBuffer
        assert_eq!(g.back_buffer_size(), None, "{ask:?}");
        frame_at(g, got, 2 + i as u8 % 3);
    }
}

#[test]
fn back_buffer_resizes_draw_and_read_back_at_each_size() {
    let Some(mut g) = fixture() else {
        eprintln!("no wgpu adapter: skipped");
        return;
    };
    resize_sequence(&mut g);
    assert!(g.problems().is_empty(), "{:?}", g.problems());
}

/// The same sizes through the render worker: its `back_buffer_size` is the
/// worker's last, as the layer's overlay reads it.
#[test]
fn the_render_worker_resizes_and_reads_back_at_each_size() {
    let Some(g) = fixture() else {
        eprintln!("no wgpu adapter: skipped");
        return;
    };
    let mut g = super::super::async_backend::AsyncBackend::new(Box::new(g), std::sync::Weak::new());
    resize_sequence(&mut g);
}

/// A texture the growth test rewrites, and its view.
const GROW: u32 = 70;
const GROW_SRV: u32 = 71;

/// One frame of `updates` rewrites of a 16 x 8 texture (the last one
/// `rgba`), the texture drawn over the back buffer, presented and read
/// back. The updates' bytes go through the upload arena, which a frame
/// with enough of them has to grow before it writes.
fn growth_frame(g: &mut dyn Backend, updates: u32, rgba: [u8; 4]) {
    assert_eq!(g.back_buffer(BACK), S_OK);
    assert_eq!(g.create(BACK_RTV, &view(class::RTV, BACK)), S_OK);
    g.op(&Op::Targets(&[BACK_RTV], 0));
    g.op(&Op::ClearTarget(BACK_RTV, clear(0, 0, 0)));
    for i in 0..updates {
        let c = if i + 1 == updates {
            rgba
        } else {
            [i as u8, 7, 9, 255]
        };
        g.op(&Op::Update(GROW, 0, None, &c.repeat(16 * 8), 64, 0));
    }
    quad(g, GROW_SRV, 0, 16, 8);
    assert_eq!(g.present(0, 0), S_OK);
    let image = g.back_buffer_image().expect("an image");
    let bad = wrong(&image, |_| rgba);
    assert!(
        bad.is_empty(),
        "{updates} updates (x, y, got, want): {bad:?}"
    );
    g.op(&Op::Targets(&[], 0));
    g.release(BACK_RTV);
}

/// Frames that grow the upload arena (a small one, then two that need
/// more than the 64 KiB it starts with, then a small one again).
fn growth_sequence(g: &mut dyn Backend) {
    g.release(BACK_RTV);
    texture(
        g,
        GROW,
        texture_desc(1, SRV_BIND),
        &[(64, 0, [1, 2, 3, 255].repeat(16 * 8))],
    );
    assert_eq!(g.create(GROW_SRV, &view(class::SRV, GROW)), S_OK);
    for (updates, rgba) in [
        (1, [0, 100, 0, 255]),
        (200, [100, 0, 0, 255]),
        (900, [0, 0, 200, 255]),
        (2, [50, 60, 70, 255]),
    ] {
        growth_frame(g, updates, rgba);
    }
}

#[test]
fn a_frame_that_grows_the_upload_arena_draws_what_was_written() {
    let Some(mut g) = fixture() else {
        eprintln!("no wgpu adapter: skipped");
        return;
    };
    growth_sequence(&mut g);
    assert!(g.problems().is_empty(), "{:?}", g.problems());
}

/// The same through the render worker: the arena is the worker's alone,
/// grown by the flush that uploads it.
#[test]
fn the_render_worker_draws_a_frame_that_grows_the_upload_arena() {
    let Some(g) = fixture() else {
        eprintln!("no wgpu adapter: skipped");
        return;
    };
    let mut g = super::super::async_backend::AsyncBackend::new(Box::new(g), std::sync::Weak::new());
    growth_sequence(&mut g);
}
