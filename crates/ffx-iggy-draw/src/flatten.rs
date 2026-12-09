//! Edges and quadratic curves to polylines (`swf_polygonalize.c`).
//!
//! `swf_polygonalize_quad_10048c50` (thiscall, recursive) and the point
//! appender `0x100488d0`. The appender keeps one open polyline per fill
//! style: a point is dropped when the fill style word is 0 (no fill on that
//! side), and when it equals the last point.

/// The open polyline being built (`in_EAX` of `0x100488d0`: points, count,
/// .., current fill style).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Builder {
    pub points: Vec<[f32; 2]>,
    /// Fill style of the open polyline (word 3); 0 when none is open.
    pub style: u32,
    /// Polylines closed when the style changed.
    pub closed: Vec<(u32, Vec<[f32; 2]>)>,
}

impl Builder {
    /// `0x100488d0`: the edge `from -> to` with fill `style`.
    pub fn line(&mut self, style: u32, from: [f32; 2], to: [f32; 2]) {
        if !self.points.is_empty() && style != self.style {
            let pts = std::mem::take(&mut self.points);
            self.closed.push((self.style, pts));
            self.style = 0;
        }
        if style == 0 {
            return;
        }
        if self.points.is_empty() {
            self.style = style;
            self.points.push(from);
        }
        if self.points.last() != Some(&to) {
            self.points.push(to);
        }
    }
}

/// `swf_polygonalize_quad_10048c50`: the quadratic `p0, c, p2`, split at
/// t = 0.5 while the midpoint is further than `tol2` (squared) from the
/// chord's midpoint; each leaf emits its chord. Depth 33 and beyond emits
/// nothing (the original returns without a point).
pub fn quad(
    b: &mut Builder,
    style: u32,
    p0: [f32; 2],
    c: [f32; 2],
    p2: [f32; 2],
    tol2: f32,
    depth: i32,
) {
    let [mut x0, mut y0] = p0;
    let [mut cx, mut cy] = c;
    let [x2, y2] = p2;
    if depth >= 0x21 {
        return;
    }
    let mut my = (cy * 2.0 + y0 + y2) * 0.25;
    let mut mx = (cx * 2.0 + x0 + x2) * 0.25;
    let mut dx = (x0 + x2) * 0.5 - mx;
    let mut dy = (y0 + y2) * 0.5 - my;
    let mut d = depth + 1;
    while tol2 < dy * dy + dx * dx {
        quad(
            b,
            style,
            [x0, y0],
            [(x0 + cx) * 0.5, (y0 + cy) * 0.5],
            [mx, my],
            tol2,
            d,
        );
        x0 = mx;
        y0 = my;
        cx = (cx + x2) * 0.5;
        let nx = (cx * 2.0 + mx + x2) * 0.25;
        cy = (cy + y2) * 0.5;
        let ny = (cy * 2.0 + my + y2) * 0.25;
        d += 1;
        dx = (mx + x2) * 0.5 - nx;
        dy = (my + y2) * 0.5 - ny;
        mx = nx;
        my = ny;
        if d > 0x21 {
            // `inc esi; cmp esi, 0x21; jle` then `ret`: no chord at all.
            return;
        }
    }
    b.line(style, [x0, y0], [x2, y2]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn straight_edges_drop_repeats_and_unfilled() {
        let mut b = Builder::default();
        b.line(1, [0.0, 0.0], [1.0, 0.0]);
        b.line(1, [1.0, 0.0], [1.0, 0.0]);
        b.line(1, [1.0, 0.0], [1.0, 1.0]);
        assert_eq!(b.points, vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0]]);
        b.line(0, [1.0, 1.0], [0.0, 1.0]);
        assert_eq!(b.points, Vec::<[f32; 2]>::new());
        assert_eq!(b.closed.len(), 1);
    }

    #[test]
    fn quad_splits_to_power_of_two_chords() {
        let mut b = Builder::default();
        quad(
            &mut b,
            1,
            [0.0, 0.0],
            [8.0, 16.0],
            [16.0, 0.0],
            0.25 * 0.25,
            0,
        );
        let n = b.points.len() - 1;
        assert!(n.is_power_of_two(), "{n} chords");
        assert_eq!(b.points[0], [0.0, 0.0]);
        assert_eq!(*b.points.last().unwrap(), [16.0, 0.0]);
        // Symmetric curve: the apex (t = 0.5) is a point.
        assert!(b.points.contains(&[8.0, 8.0]));
    }
}
