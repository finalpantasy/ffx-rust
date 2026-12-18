//! `target_sizes <capture.ffxgfx> [--expect WIDTHxHEIGHT]` reports output,
//! attachment, and viewport extents by frame. Attachment size alone does
//! not identify a draw as the main scene.

use std::collections::{BTreeMap, HashMap};

use ffx_gfx::{Cmd, Draw, DrawKind, Frame, Id, Msg, TextureDesc, ViewKind};

type Extent = (u32, u32);

#[derive(Clone, Copy)]
enum Object {
    Texture(TextureDesc),
    View {
        kind: ViewKind,
        extent: Option<Extent>,
    },
}

fn view_extent(kind: ViewKind, tex: &TextureDesc, desc: Option<[u32; 6]>) -> Option<Extent> {
    let mip = match desc {
        None if kind != ViewKind::ShaderResource => 0,
        None => return None,
        Some(d) => match kind {
            ViewKind::RenderTarget => match d[1] {
                4 | 5 | 8 => d[2], // 2D, array, and 3D RTV MipSlice.
                6 | 7 => 0,        // Multisample RTVs have no mip selection.
                _ => return None,
            },
            ViewKind::DepthStencil => match d[1] {
                3 | 4 => d[3], // 2D and array DSV MipSlice.
                5 | 6 => 0,    // Multisample DSVs have no mip selection.
                _ => return None,
            },
            ViewKind::ShaderResource => return None,
        },
    };
    let (w, h) = (tex[0], tex[1]);
    if w == 0 || h == 0 {
        return None;
    }
    let levels = if tex[2] == 0 {
        w.max(h).ilog2() + 1
    } else {
        tex[2]
    };
    if mip >= levels {
        return None;
    }
    Some((w.checked_shr(mip)?.max(1), h.checked_shr(mip)?.max(1)))
}

fn apply(objects: &mut HashMap<Id, Object>, msg: &Msg) {
    match msg {
        Msg::Texture { id, desc, .. } => {
            objects.insert(*id, Object::Texture(*desc));
        }
        Msg::View {
            id,
            kind,
            resource,
            desc,
        } => {
            // Snapshot the extent at view creation: a live D3D view retains
            // its resource after the resource ID's own Release message.
            let extent = match objects.get(resource) {
                Some(Object::Texture(tex)) => view_extent(*kind, tex, *desc),
                _ => None,
            };
            objects.insert(
                *id,
                Object::View {
                    kind: *kind,
                    extent,
                },
            );
        }
        Msg::Buffer { id, .. }
        | Msg::Shader { id, .. }
        | Msg::Layout { id, .. }
        | Msg::State { id, .. }
        | Msg::Release { id } => {
            objects.remove(id);
        }
        _ => {}
    }
}

fn resolve(objects: &HashMap<Id, Object>, id: Id, kind: ViewKind) -> Option<Extent> {
    match objects.get(&id) {
        Some(Object::View {
            kind: actual,
            extent,
        }) if *actual == kind => *extent,
        _ => None,
    }
}

fn nonempty(draw: &Draw) -> bool {
    draw.count > 0
        && (!matches!(draw.kind, DrawKind::IndexedInstanced | DrawKind::Instanced)
            || draw.instances > 0)
}

// Store viewport width/height bits so fractional extents stay distinct.
fn viewport(draw: &Draw) -> Option<(u32, u32)> {
    let [x, y, w, h, _, _] = draw.viewport;
    if ![x, y, w, h].iter().all(|v| v.is_finite()) || w <= 0.0 || h <= 0.0 {
        return None;
    }
    Some((w.to_bits(), h.to_bits()))
}

fn report_frame(
    label: &str,
    f: &Frame,
    objects: &HashMap<Id, Object>,
    expect: Option<Extent>,
) -> Option<usize> {
    type Group = (Vec<(u8, Extent)>, Extent, Option<(u32, u32)>);
    let (
        mut groups,
        mut draws,
        mut nonempty_draws,
        mut both_known,
        mut incomplete,
        mut bad_viewport,
    ) = (BTreeMap::<Group, usize>::new(), 0, 0, 0, 0, 0);
    let mut matched = None;
    for cmd in &f.cmds {
        let Cmd::Draw(d) = cmd else { continue };
        draws += 1;
        let live = nonempty(d);
        nonempty_draws += usize::from(live);
        let active_colors: Vec<_> = d
            .rtv
            .iter()
            .filter_map(|&(slot, id)| (id != 0).then_some((slot, id)))
            .collect();
        let colors = if active_colors.is_empty() {
            None
        } else {
            active_colors
                .iter()
                .map(|&(slot, id)| resolve(objects, id, ViewKind::RenderTarget).map(|s| (slot, s)))
                .collect::<Option<Vec<_>>>()
        };
        let depth = if d.dsv == 0 {
            None
        } else {
            resolve(objects, d.dsv, ViewKind::DepthStencil)
        };
        let vp = viewport(d);
        bad_viewport += usize::from(vp.is_none());
        let (Some(mut colors), Some(depth)) = (colors, depth) else {
            incomplete += 1;
            continue;
        };
        let targets_match = expect
            .is_some_and(|size| depth == size && colors.iter().all(|(_, color)| *color == size));
        both_known += 1;
        colors.sort();
        *groups.entry((colors, depth, vp)).or_default() += 1;
        if live
            && targets_match
            && vp.is_some_and(|(w, h)| {
                expect.is_some_and(|(ew, eh)| {
                    f32::from_bits(w) == ew as f32 && f32::from_bits(h) == eh as f32
                })
            })
        {
            matched.get_or_insert(draws);
        }
    }
    println!(
        "{label} {} output={}x{} draws={draws} nonempty={nonempty_draws} both-known-color+depth={both_known} missing-or-unresolved-attachment={incomplete} invalid-viewport={bad_viewport}",
        f.number, f.width, f.height
    );
    for ((colors, depth, vp), count) in groups {
        let colors = colors
            .iter()
            .map(|(slot, (w, h))| format!("slot{slot}:{w}x{h}"))
            .collect::<Vec<_>>()
            .join(",");
        let vp = vp.map_or_else(
            || "unresolved".into(),
            |(w, h)| format!("{}x{}", f32::from_bits(w), f32::from_bits(h)),
        );
        println!(
            "  count={count} color=[{colors}] depth={}x{} viewport={vp}",
            depth.0, depth.1
        );
    }
    matched
}

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args
        .next()
        .expect("usage: target_sizes <capture.ffxgfx> [--expect WIDTHxHEIGHT]");
    let expect = match args.next().as_deref() {
        None => None,
        Some("--expect") => {
            let value = args.next().expect("--expect requires WIDTHxHEIGHT");
            let (w, h) = value.split_once('x').expect("expected WIDTHxHEIGHT");
            let size = (
                w.parse().expect("invalid expected width"),
                h.parse().expect("invalid expected height"),
            );
            assert!(
                size.0 > 0 && size.1 > 0,
                "expected width and height must be positive"
            );
            Some(size)
        }
        Some(arg) => panic!("unexpected argument {arg:?}"),
    };
    assert!(args.next().is_none(), "too many arguments");
    let bytes = std::fs::read(&path).expect("read capture");
    let body = bytes
        .strip_prefix(ffx_gfx::CAPTURE_MAGIC)
        .expect("not an FFX graphics capture");
    let messages = ffx_gfx::read_all(body).expect("decode capture stream");
    println!("Output dimensions are the capture's frame width and height.");
    let (mut objects, mut found, mut frames) = (HashMap::new(), None, 0);
    for msg in &messages {
        if let Msg::Frame(frame) | Msg::Effects(frame) = msg {
            frames += 1;
            let label = if matches!(msg, Msg::Frame(_)) {
                "frame"
            } else {
                "effects"
            };
            if let Some(draw) = report_frame(label, frame, &objects, expect) {
                found.get_or_insert((label, frame.number, draw));
            }
        } else {
            apply(&mut objects, msg);
        }
    }
    if frames == 0 {
        println!("No frame or effects records were present.");
    }
    if let Some(expect) = expect {
        if let Some((label, frame, draw)) = found {
            println!(
                "gate: PASS {label} {frame} draw {draw} has known color+depth and the expected viewport"
            );
        } else {
            eprintln!(
                "gate: FAIL no nonempty draw had color+depth targets and viewport {}x{}",
                expect.0, expect.1
            );
            std::process::exit(1);
        }
    }
    println!("Bound extents do not establish which draw is the main scene.");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draw(viewport: [f32; 6]) -> Draw {
        Draw {
            kind: DrawKind::Plain,
            count: 3,
            instances: 1,
            start: 0,
            base: 0,
            first_instance: 0,
            topology: 4,
            layout: 0,
            vs: 0,
            ps: 0,
            vertex: Vec::new(),
            index: (0, 0, 0),
            vs_cb: Vec::new(),
            ps_cb: Vec::new(),
            vs_srv: Vec::new(),
            ps_srv: Vec::new(),
            vs_samplers: Vec::new(),
            ps_samplers: Vec::new(),
            blend: 0,
            blend_factor: [0.0; 4],
            sample_mask: u32::MAX,
            depth: 0,
            stencil_ref: 0,
            raster: 0,
            viewport,
            scissor: [0; 4],
            rtv: vec![(0, 101)],
            dsv: 102,
        }
    }

    fn objects() -> HashMap<Id, Object> {
        HashMap::from([
            (
                101,
                Object::View {
                    kind: ViewKind::RenderTarget,
                    extent: Some((3840, 2160)),
                },
            ),
            (
                102,
                Object::View {
                    kind: ViewKind::DepthStencil,
                    extent: Some((3840, 2160)),
                },
            ),
        ])
    }

    fn frame(d: Draw) -> Frame {
        Frame {
            number: 7,
            width: 1920,
            height: 1080,
            cmds: vec![Cmd::Draw(Box::new(d))],
        }
    }

    #[test]
    fn four_k_targets_and_viewport_gate_independently_of_output_size() {
        let o = objects();
        assert_eq!(resolve(&o, 101, ViewKind::RenderTarget), Some((3840, 2160)));
        assert_eq!(resolve(&o, 102, ViewKind::DepthStencil), Some((3840, 2160)));
        let wrong_viewport = frame(draw([0.0, 0.0, 1920.0, 1080.0, 0.0, 1.0]));
        assert_eq!((wrong_viewport.width, wrong_viewport.height), (1920, 1080));
        assert_eq!(
            report_frame("test", &wrong_viewport, &o, Some((3840, 2160))),
            None
        );

        let mut right_viewport = frame(draw([0.0, 0.0, 3840.0, 2160.0, 0.0, 1.0]));
        right_viewport.cmds.insert(
            0,
            Cmd::ClearTarget {
                view: 101,
                color: [0.0; 4],
            },
        );
        assert_eq!(
            report_frame("test", &right_viewport, &o, Some((3840, 2160))),
            Some(1)
        );
        // A 1080p viewport cannot pass when its active targets are 4K.
        assert_eq!(
            report_frame("test", &wrong_viewport, &o, Some((1920, 1080))),
            None
        );
    }

    #[test]
    fn zero_sized_viewport_does_not_pass_expected_gate() {
        let o = objects();
        let f = frame(draw([0.0, 0.0, 0.0, 1080.0, 0.0, 1.0]));
        assert_eq!(
            viewport(match &f.cmds[0] {
                Cmd::Draw(d) => d,
                _ => unreachable!(),
            }),
            None
        );
        assert_eq!(report_frame("test", &f, &o, Some((3840, 2160))), None);
    }

    #[test]
    fn texture_view_resolves_implicit_mips_and_rejects_overshift() {
        let mut tex = [3840, 2160, 0, 1, 28, 1, 0, 0, 0, 0, 0];
        assert_eq!(
            view_extent(ViewKind::RenderTarget, &tex, Some([28, 4, 1, 0, 0, 0])),
            Some((1920, 1080))
        );
        tex[2] = u32::MAX;
        assert_eq!(
            view_extent(ViewKind::RenderTarget, &tex, Some([28, 4, 32, 0, 0, 0])),
            None
        );
    }
}
