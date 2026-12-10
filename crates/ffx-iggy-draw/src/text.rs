//! Glyph placement of Iggy's text-field draw loop (the call to `0x1007db90`
//! at `0x10079c3a`): per glyph `(font, size, glyph, x, y)`. Verified against
//! the original by `ffx-iggydump` (`text-x`, `text-y` stages).
//!
//! `DefineFont3` metrics are in a 20480-unit em. A run's glyph `k + 1` starts
//! where glyph `k` ends: `x[k+1] = x[k] + advance[k] * size / 20480`, and
//! every glyph of the run sits at `y = ascent * size / 20480` (the baseline
//! of a line whose top is the field's top).

/// Units per em of a `DefineFont3` metric.
pub const EM_UNITS: f32 = 20480.0;

/// Pen advance in pixels of a glyph with SWF advance `advance` at `size`.
#[must_use]
pub fn advance_px(advance: u16, size: f32) -> f32 {
    f32::from(advance) * size / EM_UNITS
}

/// Baseline of a line in pixels: the font's ascent at `size`.
#[must_use]
pub fn baseline_px(ascent: u16, size: f32) -> f32 {
    f32::from(ascent) * size / EM_UNITS
}

/// Glyph pen positions of one run starting at `x0`.
#[must_use]
pub fn run_positions(x0: f32, advances: &[u16], size: f32) -> Vec<f32> {
    let mut x = x0;
    advances
        .iter()
        .map(|&a| {
            let at = x;
            x += advance_px(a, size);
            at
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn captured_run() {
        // box.swf "Freecamera on"'s first glyphs at size 32, x0 = 1 (captured).
        let p = run_positions(1.0, &[14380, 14820, 9900], 32.0);
        assert_eq!(p, [1.0, 23.46875, 46.625]);
        assert_eq!(baseline_px(24420, 32.0), 38.15625);
    }
}
