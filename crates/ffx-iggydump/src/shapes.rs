//! `shapes <movie> [<id>] [<tol px>]`: a movie's DefineShape records as
//! absolute edges in pixels (twips / 20), and, with a tolerance, the
//! polyline Iggy's flattening rule predicts (`swf_polygonalize_quad_10048c50`:
//! split at t = 0.5 while the midpoint's distance from the chord midpoint
//! squared exceeds tol^2, depth cap 33, each leaf emits its end point).

use anyhow::{Context, Result};
use swf::{ShapeRecord, Tag};

pub fn main(args: &[String]) -> Result<()> {
    let name = args.first().context("shapes <movie> [<id>] [<tol px>]")?;
    let want: Option<u16> = args.get(1).map(|a| a.parse()).transpose()?;
    let tol: Option<f64> = args.get(2).map(|a| a.parse()).transpose()?;
    let data = crate::movie(name)?;
    let buf = swf::decompress_swf(&data[..])?;
    let movie = swf::parse_swf(&buf)?;
    for tag in &movie.tags {
        let Tag::DefineShape(s) = tag else { continue };
        if want.is_some_and(|w| w != s.id) {
            continue;
        }
        let b = &s.shape_bounds;
        println!(
            "shape {} v{} bounds x {}..{} y {}..{} px, {} fills, {} lines",
            s.id,
            s.version,
            px(b.x_min.get()),
            px(b.x_max.get()),
            px(b.y_min.get()),
            px(b.y_max.get()),
            s.styles.fill_styles.len(),
            s.styles.line_styles.len()
        );
        for (i, f) in s.styles.fill_styles.iter().enumerate() {
            println!("  fill {}: {f:?}", i + 1);
        }
        let (mut x, mut y) = (0i32, 0i32);
        for r in &s.shape {
            match r {
                ShapeRecord::StyleChange(c) => {
                    if let Some(p) = c.move_to {
                        x = p.x.get();
                        y = p.y.get();
                    }
                    println!(
                        "  style f0 {:?} f1 {:?} line {:?}{} move {} {}",
                        c.fill_style_0,
                        c.fill_style_1,
                        c.line_style,
                        if c.new_styles.is_some() {
                            " new styles"
                        } else {
                            ""
                        },
                        px(x),
                        px(y)
                    );
                }
                ShapeRecord::StraightEdge { delta } => {
                    x += delta.dx.get();
                    y += delta.dy.get();
                    println!("  L {} {}", px(x), px(y));
                }
                ShapeRecord::CurvedEdge {
                    control_delta,
                    anchor_delta,
                } => {
                    let (x0, y0) = (x, y);
                    let cx = x + control_delta.dx.get();
                    let cy = y + control_delta.dy.get();
                    x = cx + anchor_delta.dx.get();
                    y = cy + anchor_delta.dy.get();
                    println!("  Q {} {} {} {}", px(cx), px(cy), px(x), px(y));
                    if let Some(t) = tol {
                        let mut out = Vec::new();
                        let f = |v: i32| f64::from(v) / 20.0;
                        flatten(
                            [f(x0), f(y0)],
                            [f(cx), f(cy)],
                            [f(x), f(y)],
                            t * t,
                            0,
                            &mut out,
                        );
                        let pts: Vec<String> =
                            out.iter().map(|p| format!("({} {})", p[0], p[1])).collect();
                        println!("    flat {}: {}", out.len(), pts.join(" "));
                    }
                }
            }
        }
    }
    Ok(())
}

fn px(t: i32) -> f64 {
    f64::from(t) / 20.0
}

/// Iggy's quadratic rule (see the module doc), in f64.
fn flatten(
    p0: [f64; 2],
    c: [f64; 2],
    p2: [f64; 2],
    tol2: f64,
    depth: u32,
    out: &mut Vec<[f64; 2]>,
) {
    let (mut p0, mut c, mut depth) = (p0, c, depth);
    loop {
        let mid = [
            (p0[0] + 2.0 * c[0] + p2[0]) / 4.0,
            (p0[1] + 2.0 * c[1] + p2[1]) / 4.0,
        ];
        let d = [
            (p0[0] + p2[0]) / 2.0 - mid[0],
            (p0[1] + p2[1]) / 2.0 - mid[1],
        ];
        if d[0] * d[0] + d[1] * d[1] <= tol2 || depth >= 33 {
            out.push(p2);
            return;
        }
        let c0 = [(p0[0] + c[0]) / 2.0, (p0[1] + c[1]) / 2.0];
        let c1 = [(c[0] + p2[0]) / 2.0, (c[1] + p2[1]) / 2.0];
        flatten(p0, c0, mid, tol2, depth + 1, out);
        p0 = mid;
        c = c1;
        depth += 1;
    }
}
