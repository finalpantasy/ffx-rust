//! The aspect-preserving transform between a back buffer and its surface.

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Viewport {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Viewport {
    /// Centers the source inside the target, leaving any excess space outside.
    #[allow(clippy::cast_possible_truncation)] // wgpu uses f32 viewports.
    pub(crate) fn fit(source: (u32, u32), target: (u32, u32)) -> Option<Self> {
        let ((sw, sh), (tw, th)) = (source, target);
        if sw == 0 || sh == 0 || tw == 0 || th == 0 {
            return None;
        }

        let scale = (f64::from(tw) / f64::from(sw)).min(f64::from(th) / f64::from(sh));
        let width = (f64::from(sw) * scale).min(f64::from(tw));
        let height = (f64::from(sh) * scale).min(f64::from(th));
        Some(Self {
            x: ((f64::from(tw) - width) / 2.0) as f32,
            y: ((f64::from(th) - height) / 2.0) as f32,
            width: width as f32,
            height: height as f32,
        })
    }

    /// Fractions of the visible game image. Bar coordinates stay outside 0–1.
    pub(crate) fn fractions(self, x: f32, y: f32) -> (f32, f32) {
        ((x - self.x) / self.width, (y - self.y) / self.height)
    }
}

#[cfg(test)]
mod tests {
    use super::Viewport;

    #[test]
    fn smaller_matching_surface_maps_the_whole_image() {
        let fit = Viewport::fit((3840, 2160), (1920, 1080)).unwrap();
        assert_eq!(fit.fractions(0.0, 0.0), (0.0, 0.0));
        assert_eq!(fit.fractions(960.0, 540.0), (0.5, 0.5));
        assert_eq!(fit.fractions(1920.0, 1080.0), (1.0, 1.0));
    }

    #[test]
    fn vertical_bars_do_not_cover_interactive_image_coordinates() {
        let fit = Viewport::fit((1600, 1200), (1920, 1080)).unwrap();
        assert_eq!(fit.fractions(240.0, 0.0), (0.0, 0.0));
        assert_eq!(fit.fractions(1680.0, 1080.0), (1.0, 1.0));
        assert!(fit.fractions(239.0, 540.0).0 < 0.0);
        assert!(fit.fractions(1681.0, 540.0).0 > 1.0);
    }

    #[test]
    fn horizontal_bars_do_not_cover_interactive_image_coordinates() {
        let fit = Viewport::fit((3840, 2160), (1000, 1000)).unwrap();
        assert_eq!(fit.fractions(0.0, 218.75), (0.0, 0.0));
        assert_eq!(fit.fractions(1000.0, 781.25), (1.0, 1.0));
        assert!(fit.fractions(500.0, 218.0).1 < 0.0);
        assert!(fit.fractions(500.0, 782.0).1 > 1.0);
    }

    #[test]
    fn zero_extent_has_no_transform() {
        assert_eq!(Viewport::fit((3840, 2160), (0, 1080)), None);
        assert_eq!(Viewport::fit((3840, 2160), (1920, 0)), None);
        assert_eq!(Viewport::fit((0, 2160), (1920, 1080)), None);
    }
}
