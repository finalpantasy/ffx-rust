//! ADDITIONAL CREDITS: the launcher's staff roll (`CreditForm`), a
//! borderless picture centred on the menu that fades in, scrolls the staff
//! list of `credit.dat` under the remaster's logo with the wheel, the keys
//! or its scroll bar, and fades out from its close button or Esc.

use crate::app::{ARIAL_BOLD, Assets, outlined};
use crate::menu::{self, CREDIT};
use crate::settings::language_path;
use eframe::egui::{self, Color32, FontFamily, FontId, Pos2, Rect, TextureHandle, Vec2};

/// A line's element: the logo or a column's text.
enum Element {
    Logo { pos: Pos2, size: Vec2 },
    Text { pos: Pos2, size: Vec2, text: String },
}

impl Element {
    fn pos_size(&self) -> (Pos2, Vec2) {
        match self {
            Self::Logo { pos, size } | Self::Text { pos, size, .. } => (*pos, *size),
        }
    }
}

/// The open staff roll.
pub struct Credits {
    bg: TextureHandle,
    logo: Option<TextureHandle>,
    block: Option<TextureHandle>,
    buttons: [Option<TextureHandle>; 3],
    /// the picture's size (half of it on a small screen)
    size: Vec2,
    scale: f32,
    elements: Vec<Element>,
    /// the largest scroll position (`mLastLinePosY` after the list)
    last: f32,
    scroll: f32,
    opacity: f32,
    exiting: bool,
    mouse_down: bool,
    x_down: bool,
    /// the scroll bar's x and its ends (`mScrollBarX`, `mScrollBarYBegin`,
    /// `mScrollBarYEnd`)
    bar: (f32, f32, f32),
}

impl Credits {
    /// `CreditForm`'s constructor: the pictures and the list laid out;
    /// `None` without the archive.
    pub fn new(
        ctx: &egui::Context,
        assets: &mut Assets,
        language: &str,
        small: bool,
    ) -> Option<Self> {
        let bg = assets.texture(ctx, &format!("{CREDIT}credits_1280.png"))?;
        let rows = assets
            .data
            .as_ref()?
            .read(menu::CREDIT_DAT)
            .and_then(|b| menu::parse_staff(&b))?;
        let logo = assets
            .texture(
                ctx,
                &format!("{CREDIT}{}/credits_logo.png", language_path(language)),
            )
            .or_else(|| assets.texture(ctx, &format!("{CREDIT}us/credits_logo.png")));
        let block = assets.texture(ctx, &format!("{CREDIT}scollbar.png"));
        let buttons = ["button_up.png", "button_over.png", "button_down.png"]
            .map(|n| assets.texture(ctx, &format!("{CREDIT}{n}")));
        let scale = if small { 0.5 } else { 1.0 };
        let size = bg.size_vec2() * scale;
        // Arial 18 pt bold (12 pt small): measured at the point size, drawn
        // as a path whose em is the same number in pixels
        let measure = FontId::new(
            if small { 16.0 } else { 24.0 },
            FontFamily::Name(ARIAL_BOLD.into()),
        );
        let mut c = Self {
            bg,
            logo: logo.clone(),
            block,
            buttons,
            size,
            scale,
            elements: Vec::new(),
            last: 0.0,
            scroll: 0.0,
            opacity: 0.0,
            exiting: false,
            mouse_down: false,
            x_down: false,
            bar: (1072.0 * scale, 52.0 * scale, 478.0 * scale),
        };
        // the form's height when the constructor runs (ClientSize 239 x 194)
        let mut y: f32 = 64.0; // 194 / 3
        let gap = if small { 4.0 } else { 10.0 };
        if let Some(l) = &logo {
            let s = l.size_vec2() * scale;
            c.add_line(vec![(s, None)], &mut y, gap);
        }
        for row in rows {
            let texts = if row.is_empty() {
                vec![" ".to_owned()]
            } else {
                row
            };
            let line = texts
                .into_iter()
                .map(|t| {
                    let g = ctx.fonts_mut(|f| {
                        f.layout_no_wrap(t.clone(), measure.clone(), Color32::WHITE)
                    });
                    (g.size().floor(), Some(t))
                })
                .collect();
            c.add_line(line, &mut y, gap);
        }
        c.last = (y - c.size.y).max(0.0);
        Some(c)
    }

    /// `AddLine`: the elements spread over equal columns, centred in each.
    fn add_line(&mut self, elems: Vec<(Vec2, Option<String>)>, y: &mut f32, gap: f32) {
        #[allow(clippy::cast_precision_loss)]
        let col = self.size.x / elems.len().max(1) as f32;
        let mut tallest: f32 = 0.0;
        for (j, (size, text)) in elems.into_iter().enumerate() {
            #[allow(clippy::cast_precision_loss)]
            let x = (j as f32 * col + col / 2.0).floor() - (size.x / 2.0).floor();
            let pos = Pos2::new(x, *y);
            tallest = tallest.max(size.y);
            self.elements.push(match text {
                Some(text) => Element::Text { pos, size, text },
                None => Element::Logo { pos, size },
            });
        }
        *y += tallest + gap;
    }

    fn scroll_by(&mut self, d: f32) {
        self.scroll = (self.scroll + d).clamp(0.0, self.last);
    }

    /// Draws it over the menu (`menu` is the menu's size) and handles its
    /// input; false once it has faded out.
    #[allow(clippy::too_many_lines)] // CreditForm's OnPaint, in its order
    pub fn show(&mut self, ui: &egui::Ui, menu: Vec2) -> bool {
        let ctx = ui.ctx().clone();
        let origin = ((menu - self.size) / 2.0).to_pos2();
        let area = Rect::from_min_size(origin, self.size);
        // the 25 ms timer: 0.05 of opacity a tick
        let dt = ctx.input(|i| i.stable_dt).min(0.1);
        if self.exiting {
            self.opacity -= 2.0 * dt;
            if self.opacity <= 0.0 {
                return false;
            }
        } else {
            self.opacity = (self.opacity + 2.0 * dt).min(1.0);
        }
        if self.opacity < 1.0 || self.exiting {
            ctx.request_repaint();
        }
        self.input(&ctx, origin);

        let p = ui.painter().clone();
        let uv = Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0));
        let alpha = |a: f32| {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // 0..=255
            let v = (a.clamp(0.0, 1.0) * 255.0).round() as u8;
            v
        };
        let tint = Color32::from_white_alpha(alpha(self.opacity));
        p.image(self.bg.id(), area, uv, tint);
        let (fade_top, fade) = (
            52.0 * self.scale,
            if self.scale < 1.0 { 80.0 } else { 150.0 },
        );
        let h = self.size.y;
        let clip = Rect::from_min_max(
            origin + Vec2::new(0.0, fade_top),
            origin + Vec2::new(self.size.x, h - fade_top),
        );
        let text_painter = p.with_clip_rect(clip.intersect(p.clip_rect()));
        let draw_font = FontId::new(
            18.0 * self.scale.max(2.0 / 3.0),
            FontFamily::Name(ARIAL_BOLD.into()),
        );
        for e in &self.elements {
            let (pos, size) = e.pos_size();
            let top = pos.y - self.scroll;
            let mid = top + size.y / 2.0;
            if !(0.0..=h).contains(&mid) {
                continue;
            }
            // the text layer's alpha: none above and below the bar's ends,
            // fading in over the next 150 rows
            let a = if mid < fade_top || mid >= h - fade_top {
                0.0
            } else if mid < fade_top + fade {
                (mid - fade_top) / fade
            } else if mid >= h - fade_top - fade {
                (h - fade_top - mid) / fade
            } else {
                1.0
            } * self.opacity;
            let at = origin + Vec2::new(pos.x, top);
            match e {
                Element::Logo { .. } => {
                    if let Some(l) = &self.logo {
                        text_painter.image(
                            l.id(),
                            Rect::from_min_size(at, size),
                            uv,
                            Color32::from_white_alpha(alpha(a)),
                        );
                    }
                }
                Element::Text { text, .. } => {
                    let g = text_painter.layout_no_wrap(
                        text.clone(),
                        draw_font.clone(),
                        Color32::WHITE,
                    );
                    let pos = at + (size - g.size()) / 2.0;
                    let width = if self.scale < 1.0 { 1.0 } else { 1.5 };
                    outlined(
                        &text_painter,
                        pos,
                        &g,
                        Color32::from_black_alpha(alpha(a)),
                        Color32::from_white_alpha(alpha(a)),
                        width,
                    );
                }
            }
        }
        // the scroll bar's block
        if let Some(b) = &self.block {
            // drawn at its own size even on a small screen
            let s = b.size_vec2();
            let (bx, b0, b1) = self.bar;
            let t = if self.last > 0.0 {
                self.scroll / self.last
            } else {
                0.0
            };
            let at = origin
                + Vec2::new(
                    bx - (s.x / 2.0).floor(),
                    b0 + (b1 - b0) * t - (s.y / 2.0).floor(),
                );
            p.image(b.id(), Rect::from_min_size(at, s), uv, tint);
        }
        // the close button: up, over, down
        let over = self.x_over(&ctx, origin);
        let which = if self.x_down { 2 } else { usize::from(over) };
        if let Some(b) = self.buttons[which].as_ref().or(self.buttons[0].as_ref()) {
            let s = b.size_vec2() * self.scale;
            p.image(
                b.id(),
                Rect::from_min_size(origin + Vec2::new(self.size.x - s.x, 0.0), s),
                uv,
                tint,
            );
        } else {
            let r = Rect::from_min_size(
                origin + Vec2::new(self.size.x - 32.0, 0.0),
                Vec2::splat(32.0),
            );
            p.text(
                r.center(),
                egui::Align2::CENTER_CENTER,
                "✕",
                FontId::proportional(20.0),
                tint,
            );
        }
        true
    }

    fn x_over(&self, ctx: &egui::Context, origin: Pos2) -> bool {
        let w = self.buttons[0]
            .as_ref()
            .map_or(32.0, |b| b.size_vec2().x * self.scale);
        let h = self.buttons[0]
            .as_ref()
            .map_or(32.0, |b| b.size_vec2().y * self.scale);
        ctx.input(|i| i.pointer.hover_pos()).is_some_and(|p| {
            let p = p - origin.to_vec2();
            p.x >= self.size.x - w && p.x <= self.size.x && p.y >= 0.0 && p.y <= h
        })
    }

    fn input(&mut self, ctx: &egui::Context, origin: Pos2) {
        if self.exiting {
            return;
        }
        let over = self.x_over(ctx, origin);
        let (pressed, released, pos, events) = ctx.input(|i| {
            (
                i.pointer.any_pressed(),
                i.pointer.any_released(),
                i.pointer.hover_pos(),
                i.events.clone(),
            )
        });
        if pressed {
            self.mouse_down = true;
            self.x_down = over;
        }
        // dragging on the scroll bar (CreditForm_MouseMove)
        if self.mouse_down
            && let Some(p) = pos
        {
            let p = p - origin.to_vec2();
            let (bx, b0, b1) = self.bar;
            if p.x > bx - 10.0 * self.scale && p.x < bx + 15.0 * self.scale {
                if p.y > b0 && p.y < b1 {
                    self.scroll = ((p.y - b0) / (b1 - b0) * self.last).floor();
                } else if p.y <= b0 && p.y > b0 - 5.0 {
                    self.scroll = 0.0;
                } else if p.y >= b1 {
                    self.scroll = self.last;
                }
            }
        }
        if released {
            self.mouse_down = false;
            self.x_down = false;
            if over {
                self.exiting = true;
            }
        }
        let page = self.size.y;
        for e in events {
            match e {
                // a notch is 120: -120 / 5 = 24 rows
                egui::Event::MouseWheel { unit, delta, .. } => {
                    let rows = match unit {
                        egui::MouseWheelUnit::Point => delta.y * 24.0 / 50.0,
                        egui::MouseWheelUnit::Line => delta.y * 24.0,
                        egui::MouseWheelUnit::Page => delta.y * page,
                    };
                    self.scroll_by(-rows);
                }
                egui::Event::Key {
                    key, pressed: true, ..
                } => match key {
                    egui::Key::ArrowUp => self.scroll_by(-(page / 10.0).floor()),
                    egui::Key::ArrowDown => self.scroll_by((page / 10.0).floor()),
                    egui::Key::Home => self.scroll = 0.0,
                    egui::Key::End => self.scroll = self.last,
                    egui::Key::PageUp => self.scroll_by(-(page * 0.8).floor()),
                    egui::Key::PageDown => self.scroll_by((page * 0.8).floor()),
                    egui::Key::Escape => self.exiting = true,
                    _ => {}
                },
                _ => {}
            }
        }
    }
}
