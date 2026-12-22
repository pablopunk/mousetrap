//! Software rendering of the grid and the free-mouse indicator.
//!
//! Pixels are premultiplied ARGB8888 in native (little-endian) byte order,
//! i.e. B, G, R, A in memory, which is what `wl_shm::Format::Argb8888`
//! means. Shapes are antialiased with signed distance functions; every loop
//! is bounded by the (clipped) shape's bounding box, so degenerate geometry
//! can never hang the renderer (a third-party rasterizer once did).
//!
//! The drawing mirrors the macOS `OverlayView` and the indicator view.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use ab_glyph::{Font, FontVec, PxScale, ScaleFont};

use crate::engine::GridView;
use crate::grid::{COLUMNS, Cell, ROWS, Rect, cell_rect};
use crate::keys::Labels;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Color {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl Color {
    pub const WHITE: Color = Color::rgb(1.0, 1.0, 1.0);
    pub const BLACK: Color = Color::rgb(0.0, 0.0, 0.0);

    pub const fn rgb(r: f32, g: f32, b: f32) -> Color {
        Color { r, g, b, a: 1.0 }
    }

    pub fn alpha(self, a: f32) -> Color {
        Color { a: (self.a * a).clamp(0.0, 1.0), ..self }
    }

    /// `NSColor.blended(withFraction:of:)`.
    pub fn blend(self, fraction: f32, other: Color) -> Color {
        let mix = |a: f32, b: f32| a + (b - a) * fraction;
        Color { r: mix(self.r, other.r), g: mix(self.g, other.g), b: mix(self.b, other.b), a: self.a }
    }

    pub fn from_hex(hex: &str) -> Option<Color> {
        let hex = hex.trim().trim_start_matches('#');
        if hex.len() != 6 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let v = u32::from_str_radix(hex, 16).ok()?;
        let c = |shift: u32| ((v >> shift) & 0xff) as f32 / 255.0;
        Some(Color::rgb(c(16), c(8), c(0)))
    }
}

/// A premultiplied BGRA pixel buffer with a clip rectangle.
pub struct Canvas<'a> {
    pub data: &'a mut [u8],
    pub width: usize,
    pub height: usize,
    /// Device pixels per logical pixel.
    pub scale: f32,
    clip: (usize, usize, usize, usize),
}

impl<'a> Canvas<'a> {
    pub fn new(data: &'a mut [u8], width: usize, height: usize, scale: f32) -> Self {
        assert!(data.len() >= width * height * 4);
        Self { data, width, height, scale, clip: (0, 0, width, height) }
    }

    /// Restrict drawing to a device-pixel rectangle.
    pub fn set_clip(&mut self, x0: usize, y0: usize, x1: usize, y1: usize) {
        self.clip = (x0.min(self.width), y0.min(self.height), x1.min(self.width), y1.min(self.height));
    }

    pub fn clear(&mut self, color: Color) {
        let px = premultiplied(color);
        let (x0, y0, x1, y1) = self.clip;
        for y in y0..y1 {
            let row = &mut self.data[(y * self.width + x0) * 4..(y * self.width + x1) * 4];
            for chunk in row.chunks_exact_mut(4) {
                chunk.copy_from_slice(&px);
            }
        }
    }

    /// Device-pixel bounds of a logical rect, clipped.
    fn bounds(&self, x: f32, y: f32, w: f32, h: f32, pad: f32) -> Option<(usize, usize, usize, usize)> {
        if !(w.is_finite() && h.is_finite() && x.is_finite() && y.is_finite()) || w <= 0.0 || h <= 0.0 {
            return None;
        }
        let s = self.scale;
        let (cx0, cy0, cx1, cy1) = self.clip;
        let x0 = ((x - pad) * s).floor().max(cx0 as f32) as usize;
        let y0 = ((y - pad) * s).floor().max(cy0 as f32) as usize;
        let x1 = (((x + w + pad) * s).ceil().max(0.0) as usize).min(cx1);
        let y1 = (((y + h + pad) * s).ceil().max(0.0) as usize).min(cy1);
        (x0 < x1 && y0 < y1).then_some((x0, y0, x1, y1))
    }

    fn blend_px(&mut self, x: usize, y: usize, color: Color, coverage: f32) {
        let a = color.a * coverage.clamp(0.0, 1.0);
        if a <= 0.0 {
            return;
        }
        let i = (y * self.width + x) * 4;
        let p = &mut self.data[i..i + 4];
        let inv = 1.0 - a;
        p[0] = (color.b * 255.0 * a + p[0] as f32 * inv + 0.5) as u8;
        p[1] = (color.g * 255.0 * a + p[1] as f32 * inv + 0.5) as u8;
        p[2] = (color.r * 255.0 * a + p[2] as f32 * inv + 0.5) as u8;
        p[3] = (255.0 * a + p[3] as f32 * inv + 0.5) as u8;
    }

    pub fn fill_rect(&mut self, r: Rect, color: Color) {
        let Some((x0, y0, x1, y1)) = self.bounds(r.x as f32, r.y as f32, r.w as f32, r.h as f32, 0.0) else {
            return;
        };
        let s = self.scale;
        let (rx0, ry0) = (r.x as f32 * s, r.y as f32 * s);
        let (rx1, ry1) = ((r.x + r.w) as f32 * s, (r.y + r.h) as f32 * s);
        for y in y0..y1 {
            let cy = ((y as f32 + 1.0).min(ry1) - (y as f32).max(ry0)).clamp(0.0, 1.0);
            for x in x0..x1 {
                let cx = ((x as f32 + 1.0).min(rx1) - (x as f32).max(rx0)).clamp(0.0, 1.0);
                self.blend_px(x, y, color, cx * cy);
            }
        }
    }

    /// Rounded rectangle with optional fill and an inside-aligned stroke,
    /// like `NSBezierPath(roundedRect:)` filled then stroked (stroke centred
    /// on the edge).
    pub fn rounded_rect(&mut self, r: Rect, radius: f32, fill: Option<Color>, stroke: Option<(Color, f32)>) {
        let stroke_w = stroke.map(|(_, w)| w).unwrap_or(0.0);
        let pad = stroke_w / 2.0 + 1.0;
        let Some((x0, y0, x1, y1)) = self.bounds(r.x as f32, r.y as f32, r.w as f32, r.h as f32, pad) else {
            return;
        };
        let s = self.scale;
        let (cx, cy) = (((r.x + r.w / 2.0) as f32) * s, ((r.y + r.h / 2.0) as f32) * s);
        let (hw, hh) = ((r.w as f32) * s / 2.0, (r.h as f32) * s / 2.0);
        let rad = (radius * s).min(hw).min(hh).max(0.0);
        let half_stroke = stroke_w * s / 2.0;
        for y in y0..y1 {
            let py = y as f32 + 0.5 - cy;
            for x in x0..x1 {
                let px = x as f32 + 0.5 - cx;
                // Signed distance to the rounded box (negative inside).
                let qx = px.abs() - (hw - rad);
                let qy = py.abs() - (hh - rad);
                let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
                let d = outside + qx.max(qy).min(0.0) - rad;
                if let Some(color) = fill {
                    self.blend_px(x, y, color, 0.5 - d);
                }
                if let Some((color, _)) = stroke {
                    let coverage = (half_stroke + 0.5 - d.abs()).clamp(0.0, 1.0);
                    self.blend_px(x, y, color, coverage);
                }
            }
        }
    }

    pub fn circle(&mut self, cx: f32, cy: f32, radius: f32, fill: Option<Color>, stroke: Option<(Color, f32)>) {
        let r = Rect::new((cx - radius) as f64, (cy - radius) as f64, (2.0 * radius) as f64, (2.0 * radius) as f64);
        self.rounded_rect(r, radius, fill, stroke);
    }

    /// Draw `text` centred on (`cx`, `cy`) (logical), `size` in logical px.
    pub fn text_centered(&mut self, text: &str, font: &FontFace, size: f32, cx: f32, cy: f32, color: Color) {
        let px = (size * self.scale).max(1.0);
        let glyphs: Vec<_> = text.chars().map(|c| font.glyph(c, px)).collect();
        let width: f32 = glyphs.iter().map(|g| g.advance).sum();
        let scaled = font.font.as_scaled(font.scale(px));
        // Centre the line box (ascent to descent) on the requested point.
        let baseline = cy * self.scale + (scaled.ascent() + scaled.descent()) / 2.0;
        let mut pen = cx * self.scale - width / 2.0;
        for g in glyphs {
            let gx = (pen + g.left).round() as i64;
            let gy = (baseline + g.top).round() as i64;
            self.blit(&g.bitmap, g.width, g.height, gx, gy, color);
            pen += g.advance;
        }
    }

    fn blit(&mut self, bitmap: &[u8], w: usize, h: usize, gx: i64, gy: i64, color: Color) {
        let (cx0, cy0, cx1, cy1) = self.clip;
        for row in 0..h {
            let y = gy + row as i64;
            if y < cy0 as i64 || y >= cy1 as i64 {
                continue;
            }
            for col in 0..w {
                let x = gx + col as i64;
                if x < cx0 as i64 || x >= cx1 as i64 {
                    continue;
                }
                let coverage = bitmap[row * w + col] as f32 / 255.0;
                self.blend_px(x as usize, y as usize, color, coverage);
            }
        }
    }
}

fn premultiplied(c: Color) -> [u8; 4] {
    let a = c.a.clamp(0.0, 1.0);
    let ch = |v: f32| (v.clamp(0.0, 1.0) * a * 255.0 + 0.5) as u8;
    [ch(c.b), ch(c.g), ch(c.r), (a * 255.0 + 0.5) as u8]
}

#[derive(Clone)]
pub struct Glyph {
    bitmap: Vec<u8>,
    width: usize,
    height: usize,
    /// Offset of the bitmap from the pen position on the baseline (y down).
    left: f32,
    top: f32,
    advance: f32,
}

/// A font with a small glyph cache. `ab_glyph` reads outlines on demand,
/// so a font costs about its file size, even large icon-patched fonts.
pub struct FontFace {
    font: FontVec,
    cache: std::sync::Mutex<HashMap<(char, u32), Glyph>>,
}

impl FontFace {
    fn from_bytes(bytes: Vec<u8>, index: u32) -> Option<FontFace> {
        let font = FontVec::try_from_vec_and_index(bytes, index).ok()?;
        Some(FontFace { font, cache: Default::default() })
    }

    /// The scale at which the em square is `px` pixels (CSS font size).
    fn scale(&self, px: f32) -> PxScale {
        let units = self.font.units_per_em().unwrap_or(1000.0);
        PxScale::from(px * self.font.height_unscaled() / units)
    }

    fn glyph(&self, c: char, px: f32) -> Glyph {
        let key = (c, (px * 4.0) as u32);
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if cache.len() > 2048 {
            cache.clear();
        }
        cache
            .entry(key)
            .or_insert_with(|| {
                let scaled = self.font.as_scaled(self.scale(px));
                let id = self.font.glyph_id(c);
                let advance = scaled.h_advance(id);
                let empty = Glyph { bitmap: Vec::new(), width: 0, height: 0, left: 0.0, top: 0.0, advance };
                let Some(outline) = self.font.outline_glyph(id.with_scale(scaled.scale())) else { return empty };
                let bounds = outline.px_bounds();
                let (width, height) = (bounds.width() as usize, bounds.height() as usize);
                let mut bitmap = vec![0u8; width * height];
                outline.draw(|x, y, coverage| {
                    if let Some(px) = bitmap.get_mut(y as usize * width + x as usize) {
                        *px = (coverage.clamp(0.0, 1.0) * 255.0) as u8;
                    }
                });
                Glyph { bitmap, width, height, left: bounds.min.x, top: bounds.min.y, advance }
            })
            .clone()
    }
}

/// Ask fontconfig for the desktop's font for `pattern` (e.g.
/// `monospace:bold`), like macOS uses the system fonts.
fn system_font(pattern: &str) -> Option<FontFace> {
    let output = std::process::Command::new("fc-match")
        .args(["-f", "%{file}\n%{index}", pattern])
        .output()
        .ok()?;
    let text = String::from_utf8(output.stdout).ok()?;
    let mut lines = text.lines();
    let file = lines.next()?;
    let index = lines.next().and_then(|i| i.trim().parse().ok()).unwrap_or(0);
    let bytes = std::fs::read(file).ok()?;
    let face = FontFace::from_bytes(bytes, index)?;
    // Variable fonts and symbol fonts can lack basic glyphs.
    (face.font.glyph_id('A').0 != 0).then_some(face)
}

fn embedded_font() -> FontFace {
    let bytes = include_bytes!("../assets/DejaVuSansMono.ttf").to_vec();
    FontFace::from_bytes(bytes, 0).expect("embedded font parses")
}

pub struct Fonts {
    /// Key labels (macOS: monospaced system font, bold).
    pub keys: FontFace,
    /// The hint line (macOS: system font, medium).
    pub hint: FontFace,
    /// Always available, with symbols such as ✦.
    pub symbols: FontFace,
}

static FONTS: Mutex<Option<Arc<Fonts>>> = Mutex::new(None);

/// The fonts, loaded on first use while the grid is up.
pub fn fonts() -> Arc<Fonts> {
    let mut fonts = FONTS.lock().unwrap_or_else(|e| e.into_inner());
    fonts
        .get_or_insert_with(|| {
            Arc::new(Fonts {
                keys: system_font("monospace:bold").unwrap_or_else(embedded_font),
                hint: system_font("sans-serif:medium").unwrap_or_else(embedded_font),
                symbols: embedded_font(),
            })
        })
        .clone()
}

/// Free the fonts and their glyph caches while nothing is on screen.
pub fn release_fonts() {
    FONTS.lock().unwrap_or_else(|e| e.into_inner()).take();
}

/// Everything that styles the grid besides its state.
#[derive(Debug, Clone, PartialEq)]
pub struct Style {
    pub accent: Color,
    pub labels: Labels,
    /// Pulse setting for levels 1, 2 and 3.
    pub pulse: [bool; 3],
    pub hint: String,
}

pub fn should_pulse(style: &Style, level: usize) -> bool {
    style.pulse[level.clamp(1, 3) - 1]
}

/// Opacity of the pulse animation `elapsed` seconds after it started
/// (macOS: a 1.5s cosine starting fully visible).
pub fn pulse_opacity(elapsed: f64) -> f32 {
    (((elapsed * 2.0 * std::f64::consts::PI / 1.5).cos() + 1.0) / 2.0) as f32
}

/// Draw the static part of the grid: the dimmed screen and the hint.
pub fn draw_backdrop(canvas: &mut Canvas, view: &GridView, style: &Style) {
    canvas.clear(Color::BLACK.alpha(0.18));
    let fonts = fonts();
    let w = view.screen.w as f32;
    let h = view.screen.h as f32;
    // macOS draws the hint 24pt above the bottom edge, 24pt tall.
    canvas.text_centered(&style.hint, &fonts.hint, 16.0, w / 2.0, h - 36.0, Color::WHITE.alpha(0.9));
}

/// The region `draw_grid` paints, in logical coordinates (with margin for
/// antialiasing and the preview point).
pub fn grid_region(view: &GridView) -> Rect {
    let r = view.current;
    Rect::new(r.x - 10.0, r.y - 10.0, r.w + 20.0, r.h + 20.0).intersection(&view.screen)
}

/// Draw the current grid level on top of the backdrop. `opacity` is the
/// pulse opacity (1 when not pulsing).
pub fn draw_grid(canvas: &mut Canvas, view: &GridView, style: &Style, pulsing: bool, opacity: f32) {
    let fonts = fonts();
    let current = view.current;
    let is_final = view.level >= 3;
    let current_overlay = if pulsing { 0.0 } else if is_final { 0.03 } else { 0.10 };
    canvas.fill_rect(current, Color::BLACK.alpha(current_overlay));

    let inset = if view.level == 1 { 4.0 } else { 0.0 };
    let base_fill = if is_final { 0.10 } else { 0.08 };
    let base_stroke = if is_final { 0.24 } else { 0.20 };
    let base_text = if is_final { 0.80 } else { 0.94 };
    let fill_opacity = (if pulsing { 0.82 } else { base_fill }) * opacity;
    let stroke_opacity = (if pulsing { 0.88 } else { base_stroke }) * opacity;
    let text_opacity = (if pulsing { 1.0 } else { base_text }) * opacity;
    let font_scale = if is_final { 0.10 } else { 0.32 };
    let min_font = if is_final { 8.0 } else { 16.0 };
    let accent = style.accent;

    for row in 0..ROWS {
        for column in 0..COLUMNS {
            let cell = Cell::new(row, column);
            let r = cell_rect(current, cell);
            let r = Rect::new(r.x + inset, r.y + inset, r.w - 2.0 * inset, r.h - 2.0 * inset);
            if r.is_empty() {
                continue;
            }
            let previewed = view.preview_keys.contains(&cell);
            let pressed = view.pressed.contains(&cell);
            let (fill, stroke, stroke_w) = if previewed {
                (
                    accent.alpha((if pressed { 0.42 } else { 0.22 }) * opacity),
                    accent.alpha((if pressed { 0.92 } else { 0.70 }) * opacity),
                    if pressed { 2.0 } else { 1.5 },
                )
            } else if pulsing {
                (Color::BLACK.alpha(fill_opacity), Color::WHITE.alpha(stroke_opacity), 1.0)
            } else {
                (Color::WHITE.alpha(fill_opacity), Color::WHITE.alpha(stroke_opacity), 1.0)
            };
            canvas.rounded_rect(r, 8.0, Some(fill), Some((stroke, stroke_w)));

            let text_color = if previewed { accent.blend(0.15, Color::WHITE) } else { Color::WHITE };
            let size = (r.w.min(r.h) as f32 * font_scale).max(min_font);
            let label: String = style.labels.get(cell).to_uppercase().collect();
            let c = r.center();
            canvas.text_centered(&label, &fonts.keys, size, c.x as f32, c.y as f32, text_color.alpha(text_opacity));
        }
    }

    if let Some(p) = view.preview_point {
        let (x, y) = (p.x as f32, p.y as f32);
        canvas.circle(x, y, 7.0, None, Some((accent.alpha(0.95 * opacity), 2.0)));
        canvas.circle(x, y, 3.0, Some(accent.alpha(0.95 * opacity)), None);
    }
}

/// Logical size of the free-mouse indicator surface.
pub const INDICATOR_SIZE: u32 = 28;
/// Where the indicator sits relative to the pointer (macOS: 14pt right,
/// vertically centred on the hot spot).
pub const INDICATOR_OFFSET: (i32, i32) = (14, -14);

/// The free-mouse indicator: a pulsing yellow ✦ (macOS `IndicatorView`).
pub fn draw_indicator(canvas: &mut Canvas, elapsed: f64) {
    canvas.clear(Color { r: 0.0, g: 0.0, b: 0.0, a: 0.0 });
    // 0.55s ease-in-out, auto-reversing: scale 0.9→1.15, opacity 0.7→1.
    let phase = (elapsed / 0.55) % 2.0;
    let t = if phase <= 1.0 { phase } else { 2.0 - phase };
    let eased = (0.5 - (t * std::f64::consts::PI).cos() / 2.0) as f32;
    let scale = 0.9 + 0.25 * eased;
    let opacity = 0.7 + 0.3 * eased;
    let size = INDICATOR_SIZE as f32;
    // systemYellow (dark appearance).
    let yellow = Color::rgb(1.0, 0.839, 0.039).alpha(opacity);
    canvas.text_centered("✦", &fonts().symbols, 18.0 * scale, size / 2.0, size / 2.0, yellow);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn premultiplied_bgra_byte_order() {
        let mut data = vec![0u8; 4];
        let mut c = Canvas::new(&mut data, 1, 1, 1.0);
        c.clear(Color::rgb(1.0, 0.0, 0.0).alpha(0.5));
        assert_eq!(data, vec![0, 0, 128, 128], "B, G, R, A in memory");
    }

    #[test]
    fn degenerate_shapes_draw_nothing_and_terminate() {
        let mut data = vec![0u8; 16 * 16 * 4];
        let mut c = Canvas::new(&mut data, 16, 16, 1.25);
        for r in [
            Rect::new(f64::NAN, 0.0, 10.0, 10.0),
            Rect::new(0.0, 0.0, f64::INFINITY, 10.0),
            Rect::new(0.0, 0.0, -5.0, 10.0),
            Rect::new(-1e12, -1e12, 1.0, 1.0),
            Rect::new(1e12, 1e12, 1e12, 1e12),
        ] {
            c.rounded_rect(r, 8.0, Some(Color::WHITE), Some((Color::WHITE, 2.0)));
            c.fill_rect(r, Color::WHITE);
        }
        c.text_centered("", &fonts().symbols, 0.0, 0.0, 0.0, Color::WHITE);
        assert!(data.iter().all(|&b| b == 0));
    }

    #[test]
    fn clip_limits_drawing() {
        let mut data = vec![0u8; 10 * 10 * 4];
        let mut c = Canvas::new(&mut data, 10, 10, 1.0);
        c.set_clip(0, 0, 5, 10);
        c.clear(Color::WHITE);
        assert_eq!(data[(0 * 10 + 4) * 4 + 3], 255);
        assert_eq!(data[(0 * 10 + 5) * 4 + 3], 0);
    }

    #[test]
    fn pulse_starts_visible_and_cycles_in_1_5s() {
        assert!((pulse_opacity(0.0) - 1.0).abs() < 1e-6);
        assert!(pulse_opacity(0.75) < 1e-6);
        assert!((pulse_opacity(1.5) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn hex_colors() {
        assert_eq!(Color::from_hex("#26BBD9"), Some(Color::rgb(38.0 / 255.0, 187.0 / 255.0, 217.0 / 255.0)));
        assert_eq!(Color::from_hex("nope"), None);
    }
}
