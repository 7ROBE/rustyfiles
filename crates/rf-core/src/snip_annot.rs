//! Pure-Rust non-destructive screenshot annotation, privacy Quick Redact, freeform polygon
//! masking, eyedropper sampling, and anti-aliased BGRA rasterization (`rf-core`).
//!
//! Zero external dependencies, 100% platform-independent and unit-tested.

/// Vivid HyperSnip / Windows Snipping Tool palette swatches (`[r, g, b, a]`).
pub const PALETTE: [[u8; 4]; 8] = [
    [239, 68, 68, 255],   // Red
    [249, 115, 22, 255],  // Orange
    [250, 204, 21, 255],  // Yellow
    [34, 197, 94, 255],   // Green
    [56, 189, 248, 255],  // Sky Blue
    [168, 85, 247, 255],  // Purple
    [255, 255, 255, 255], // White
    [17, 24, 39, 255],    // Ink Black
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Tool {
    #[default]
    Pen,
    Highlighter,
    Arrow,
    Line,
    Rect,
    Ellipse,
    Text,
    Blur,
    Redact,
    Eraser,
    Crop,
    Eyedropper,
    Pan,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CropBox {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Annotation {
    Pen { points: Vec<(f32, f32)>, color: [u8; 4], width: f32 },
    Highlighter { points: Vec<(f32, f32)>, color: [u8; 4], width: f32 },
    Arrow { x0: f32, y0: f32, x1: f32, y1: f32, color: [u8; 4], width: f32 },
    Line { x0: f32, y0: f32, x1: f32, y1: f32, color: [u8; 4], width: f32 },
    Rect { x: f32, y: f32, w: f32, h: f32, color: [u8; 4], width: f32 },
    Ellipse { cx: f32, cy: f32, rx: f32, ry: f32, color: [u8; 4], width: f32 },
    Blur { x: f32, y: f32, w: f32, h: f32, block_px: u32 },
    Redact { x: f32, y: f32, w: f32, h: f32 },
    Text { x: f32, y: f32, text: String, color: [u8; 4], size: f32 },
}

#[derive(Clone, Debug, Default)]
pub struct AnnotDoc {
    pub items: Vec<Annotation>,
    pub redo_stack: Vec<Annotation>,
    pub crop: Option<CropBox>,
}

impl AnnotDoc {
    pub fn push(&mut self, item: Annotation) {
        self.items.push(item);
        self.redo_stack.clear();
    }

    pub fn undo(&mut self) -> bool {
        if let Some(last) = self.items.pop() {
            self.redo_stack.push(last);
            true
        } else {
            false
        }
    }

    pub fn redo(&mut self) -> bool {
        if let Some(item) = self.redo_stack.pop() {
            self.items.push(item);
            true
        } else {
            false
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.items.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Removes the topmost annotation intersecting `(px, py)` within `radius` pixels.
    pub fn erase_at(&mut self, px: f32, py: f32, radius: f32) -> bool {
        let r = radius.max(6.0);
        for idx in (0..self.items.len()).rev() {
            if annotation_hit(&self.items[idx], px, py, r) {
                let removed = self.items.remove(idx);
                self.redo_stack.push(removed);
                return true;
            }
        }
        false
    }
}

fn dist_pt_seg(px: f32, py: f32, x0: f32, y0: f32, x1: f32, y1: f32) -> f32 {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len2 = dx * dx + dy * dy;
    if len2 <= 1e-4 {
        return ((px - x0).powi(2) + (py - y0).powi(2)).sqrt();
    }
    let t = (((px - x0) * dx + (py - y0) * dy) / len2).clamp(0.0, 1.0);
    let cx = x0 + t * dx;
    let cy = y0 + t * dy;
    ((px - cx).powi(2) + (py - cy).powi(2)).sqrt()
}

pub fn annotation_hit(a: &Annotation, px: f32, py: f32, radius: f32) -> bool {
    match a {
        Annotation::Pen { points, width, .. } | Annotation::Highlighter { points, width, .. } => {
            let tol = radius + width * 0.5;
            if points.len() == 1 {
                let (x, y) = points[0];
                return ((px - x).powi(2) + (py - y).powi(2)).sqrt() <= tol;
            }
            points.windows(2).any(|w| dist_pt_seg(px, py, w[0].0, w[0].1, w[1].0, w[1].1) <= tol)
        }
        Annotation::Arrow { x0, y0, x1, y1, width, .. } | Annotation::Line { x0, y0, x1, y1, width, .. } => {
            dist_pt_seg(px, py, *x0, *y0, *x1, *y1) <= radius + width * 0.5 + 4.0
        }
        Annotation::Rect { x, y, w, h, width, .. } => {
            let (l, t, r, b) = norm_box(*x, *y, *w, *h);
            let tol = radius + width * 0.5;
            let near_h = (px >= l - tol && px <= r + tol) && ((py - t).abs() <= tol || (py - b).abs() <= tol);
            let near_v = (py >= t - tol && py <= b + tol) && ((px - l).abs() <= tol || (px - r).abs() <= tol);
            near_h || near_v
        }
        Annotation::Ellipse { cx, cy, rx, ry, width, .. } => {
            let rx = rx.abs().max(2.0);
            let ry = ry.abs().max(2.0);
            let nx = (px - cx) / rx;
            let ny = (py - cy) / ry;
            let d = (nx * nx + ny * ny).sqrt();
            let tol = (radius + width * 0.5) / rx.min(ry);
            (d - 1.0).abs() <= tol
        }
        Annotation::Blur { x, y, w, h, .. } | Annotation::Redact { x, y, w, h } => {
            let (l, t, r, b) = norm_box(*x, *y, *w, *h);
            px >= l - radius && px <= r + radius && py >= t - radius && py <= b + radius
        }
        Annotation::Text { x, y, text, size, .. } => {
            let approx_w = (text.chars().count().max(2) as f32) * size * 0.62;
            let approx_h = size * 1.45;
            px >= *x - radius && px <= *x + approx_w + radius && py >= *y - radius && py <= *y + approx_h + radius
        }
    }
}

fn norm_box(x: f32, y: f32, w: f32, h: f32) -> (f32, f32, f32, f32) {
    let l = x.min(x + w);
    let r = x.max(x + w);
    let t = y.min(y + h);
    let b = y.max(y + h);
    (l, t, r, b)
}

#[inline]
fn blend_px(buf: &mut [u8], w: u32, h: u32, x: i32, y: i32, rgba: [u8; 4], cov: f32) {
    if x < 0 || y < 0 || x >= w as i32 || y >= h as i32 || cov <= 0.002 {
        return;
    }
    let a = ((rgba[3] as f32) / 255.0) * cov.clamp(0.0, 1.0);
    if a <= 0.001 {
        return;
    }
    let i = ((y as usize) * (w as usize) + (x as usize)) * 4;
    let inv = 1.0 - a;
    buf[i] = (rgba[2] as f32 * a + buf[i] as f32 * inv).round().clamp(0.0, 255.0) as u8;
    buf[i + 1] = (rgba[1] as f32 * a + buf[i + 1] as f32 * inv).round().clamp(0.0, 255.0) as u8;
    buf[i + 2] = (rgba[0] as f32 * a + buf[i + 2] as f32 * inv).round().clamp(0.0, 255.0) as u8;
    buf[i + 3] = 255;
}

fn draw_capsule(buf: &mut [u8], w: u32, h: u32, x0: f32, y0: f32, x1: f32, y1: f32, color: [u8; 4], width: f32) {
    let r = (width * 0.5).max(0.75);
    let min_x = (x0.min(x1) - r - 2.0).floor().max(0.0) as i32;
    let max_x = (x0.max(x1) + r + 2.0).ceil().min((w as i32 - 1).max(0) as f32) as i32;
    let min_y = (y0.min(y1) - r - 2.0).floor().max(0.0) as i32;
    let max_y = (y0.max(y1) + r + 2.0).ceil().min((h as i32 - 1).max(0) as f32) as i32;
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let d = dist_pt_seg(x as f32 + 0.5, y as f32 + 0.5, x0, y0, x1, y1);
            let cov = (r + 0.65 - d).clamp(0.0, 1.0);
            if cov > 0.0 {
                blend_px(buf, w, h, x, y, color, cov);
            }
        }
    }
}

fn draw_filled_triangle(buf: &mut [u8], w: u32, h: u32, p0: (f32, f32), p1: (f32, f32), p2: (f32, f32), color: [u8; 4]) {
    let min_x = p0.0.min(p1.0).min(p2.0).floor().max(0.0) as i32;
    let max_x = p0.0.max(p1.0).max(p2.0).ceil().min((w as i32 - 1).max(0) as f32) as i32;
    let min_y = p0.1.min(p1.1).min(p2.1).floor().max(0.0) as i32;
    let max_y = p0.1.max(p1.1).max(p2.1).ceil().min((h as i32 - 1).max(0) as f32) as i32;
    let edge = |a: (f32, f32), b: (f32, f32), p: (f32, f32)| (p.0 - a.0) * (b.1 - a.1) - (p.1 - a.1) * (b.0 - a.0);
    let area = edge(p0, p1, p2);
    if area.abs() < 0.5 {
        return;
    }
    let sign = if area >= 0.0 { 1.0 } else { -1.0 };
    for y in min_y..=max_y {
        for x in min_x..=max_x {
            let pt = (x as f32 + 0.5, y as f32 + 0.5);
            let e0 = edge(p0, p1, pt) * sign;
            let e1 = edge(p1, p2, pt) * sign;
            let e2 = edge(p2, p0, pt) * sign;
            if e0 >= -0.5 && e1 >= -0.5 && e2 >= -0.5 {
                blend_px(buf, w, h, x, y, color, 1.0);
            }
        }
    }
}

fn apply_pixelate(buf: &mut [u8], w: u32, h: u32, x: f32, y: f32, bw: f32, bh: f32, block_px: u32) {
    let (l, t, r, b) = norm_box(x, y, bw, bh);
    let x0 = l.floor().clamp(0.0, w as f32) as u32;
    let y0 = t.floor().clamp(0.0, h as f32) as u32;
    let x1 = r.ceil().clamp(0.0, w as f32) as u32;
    let y1 = b.ceil().clamp(0.0, h as f32) as u32;
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let bs = block_px.clamp(4, 48);
    let mut by = y0;
    while by < y1 {
        let by_end = (by + bs).min(y1);
        let mut bx = x0;
        while bx < x1 {
            let bx_end = (bx + bs).min(x1);
            let (mut sb, mut sg, mut sr, mut cnt) = (0u64, 0u64, 0u64, 0u64);
            for py in by..by_end {
                for px in bx..bx_end {
                    let i = ((py as usize) * (w as usize) + (px as usize)) * 4;
                    sb += buf[i] as u64;
                    sg += buf[i + 1] as u64;
                    sr += buf[i + 2] as u64;
                    cnt += 1;
                }
            }
            if cnt > 0 {
                let ab = (sb / cnt) as u8;
                let ag = (sg / cnt) as u8;
                let ar = (sr / cnt) as u8;
                for py in by..by_end {
                    for px in bx..bx_end {
                        let i = ((py as usize) * (w as usize) + (px as usize)) * 4;
                        buf[i] = ab;
                        buf[i + 1] = ag;
                        buf[i + 2] = ar;
                        buf[i + 3] = 255;
                    }
                }
            }
            bx = bx_end;
        }
        by = by_end;
    }
}

fn draw_ellipse_stroke(buf: &mut [u8], w: u32, h: u32, cx: f32, cy: f32, rx: f32, ry: f32, color: [u8; 4], width: f32) {
    let rx = rx.abs().max(2.0);
    let ry = ry.abs().max(2.0);
    let steps = ((rx + ry) * 1.4).clamp(32.0, 240.0) as usize;
    let mut prev = (cx + rx, cy);
    for s in 1..=steps {
        let ang = (s as f32 / steps as f32) * std::f32::consts::TAU;
        let cur = (cx + rx * ang.cos(), cy + ry * ang.sin());
        draw_capsule(buf, w, h, prev.0, prev.1, cur.0, cur.1, color, width);
        prev = cur;
    }
}

/// Renders all annotations in `items` onto a mutable BGRA8888 pixel buffer (`width * height * 4`),
/// invoking `draw_text` for each `Annotation::Text` so the host OS can render crisp native fonts.
pub fn render_annotations_bgra<F>(
    buf: &mut [u8],
    width: u32,
    height: u32,
    items: &[Annotation],
    mut draw_text: F,
) where
    F: FnMut(&mut [u8], u32, u32, f32, f32, &str, [u8; 4], f32),
{
    if width == 0 || height == 0 || buf.len() < (width as usize) * (height as usize) * 4 {
        return;
    }
    for item in items {
        match item {
            Annotation::Blur { x, y, w, h, block_px } => {
                apply_pixelate(buf, width, height, *x, *y, *w, *h, *block_px);
            }
            Annotation::Redact { x, y, w, h } => {
                let (l, t, r, b) = norm_box(*x, *y, *w, *h);
                let x0 = l.floor().clamp(0.0, width as f32) as i32;
                let y0 = t.floor().clamp(0.0, height as f32) as i32;
                let x1 = r.ceil().clamp(0.0, width as f32) as i32;
                let y1 = b.ceil().clamp(0.0, height as f32) as i32;
                for py in y0..y1 {
                    for px in x0..x1 {
                        blend_px(buf, width, height, px, py, [12, 14, 18, 255], 1.0);
                    }
                }
            }
            Annotation::Pen { points, color, width: sw } => {
                if points.len() == 1 {
                    let (x, y) = points[0];
                    draw_capsule(buf, width, height, x, y, x + 0.1, y + 0.1, *color, *sw);
                } else {
                    for pair in points.windows(2) {
                        draw_capsule(buf, width, height, pair[0].0, pair[0].1, pair[1].0, pair[1].1, *color, *sw);
                    }
                }
            }
            Annotation::Highlighter { points, color, width: sw } => {
                let c = [color[0], color[1], color[2], 98];
                if points.len() == 1 {
                    let (x, y) = points[0];
                    draw_capsule(buf, width, height, x, y, x + 0.1, y + 0.1, c, *sw);
                } else {
                    for pair in points.windows(2) {
                        draw_capsule(buf, width, height, pair[0].0, pair[0].1, pair[1].0, pair[1].1, c, *sw);
                    }
                }
            }
            Annotation::Line { x0, y0, x1, y1, color, width: sw } => {
                draw_capsule(buf, width, height, *x0, *y0, *x1, *y1, *color, *sw);
            }
            Annotation::Arrow { x0, y0, x1, y1, color, width: sw } => {
                let dx = x1 - x0;
                let dy = y1 - y0;
                let len = (dx * dx + dy * dy).sqrt();
                if len < 2.0 {
                    continue;
                }
                let head_len = (sw * 3.8).clamp(12.0, 34.0).min(len * 0.45);
                let head_w = head_len * 0.62;
                let ux = dx / len;
                let uy = dy / len;
                let bx = x1 - ux * head_len;
                let by = y1 - uy * head_len;
                draw_capsule(buf, width, height, *x0, *y0, bx, by, *color, *sw);
                let px = -uy * head_w;
                let py = ux * head_w;
                draw_filled_triangle(buf, width, height, (*x1, *y1), (bx + px, by + py), (bx - px, by - py), *color);
            }
            Annotation::Rect { x, y, w, h, color, width: sw } => {
                let (l, t, r, b) = norm_box(*x, *y, *w, *h);
                draw_capsule(buf, width, height, l, t, r, t, *color, *sw);
                draw_capsule(buf, width, height, r, t, r, b, *color, *sw);
                draw_capsule(buf, width, height, r, b, l, b, *color, *sw);
                draw_capsule(buf, width, height, l, b, l, t, *color, *sw);
            }
            Annotation::Ellipse { cx, cy, rx, ry, color, width: sw } => {
                draw_ellipse_stroke(buf, width, height, *cx, *cy, *rx, *ry, *color, *sw);
            }
            Annotation::Text { x, y, text, color, size } => {
                if !text.is_empty() {
                    draw_text(buf, width, height, *x, *y, text, *color, *size);
                }
            }
        }
    }
}

/// Crops a BGRA buffer to `crop` (clamped inside `src_w × src_h`).
pub fn crop_bgra(src: &[u8], src_w: u32, src_h: u32, crop: CropBox) -> Option<(Vec<u8>, u32, u32)> {
    let x0 = crop.x.min(src_w);
    let y0 = crop.y.min(src_h);
    let w = crop.w.min(src_w.saturating_sub(x0));
    let h = crop.h.min(src_h.saturating_sub(y0));
    if w == 0 || h == 0 || src.len() < (src_w as usize) * (src_h as usize) * 4 {
        return None;
    }
    let mut out = vec![0u8; (w as usize) * (h as usize) * 4];
    let row_bytes = (w as usize) * 4;
    for y in 0..h {
        let s = (((y0 + y) as usize) * (src_w as usize) + (x0 as usize)) * 4;
        let d = (y as usize) * row_bytes;
        out[d..d + row_bytes].copy_from_slice(&src[s..s + row_bytes]);
    }
    Some((out, w, h))
}

/// Applies a freeform polygon mask (coordinates local to the cropped image) to a BGRA frame,
/// zeroing pixels outside the lasso path to transparent `[0, 0, 0, 0]`.
pub fn apply_freeform_mask_bgra(buf: &mut [u8], w: u32, h: u32, poly: &[(f32, f32)]) {
    if poly.len() < 3 || buf.len() < (w as usize) * (h as usize) * 4 {
        return;
    }
    let n = poly.len();
    for y in 0..h {
        let py = y as f32 + 0.5;
        for x in 0..w {
            let px = x as f32 + 0.5;
            let mut inside = false;
            let mut j = n - 1;
            for i in 0..n {
                let (xi, yi) = poly[i];
                let (xj, yj) = poly[j];
                if ((yi > py) != (yj > py)) && (px < (xj - xi) * (py - yi) / (yj - yi) + xi) {
                    inside = !inside;
                }
                j = i;
            }
            if !inside {
                let idx = ((y as usize) * (w as usize) + (x as usize)) * 4;
                buf[idx..idx + 4].copy_from_slice(&[0, 0, 0, 0]);
            }
        }
    }
}

/// Samples the RGB pixel at `(x, y)` for the Eyedropper tool.
pub fn sample_pixel_rgb(buf: &[u8], w: u32, h: u32, x: u32, y: u32) -> Option<[u8; 3]> {
    if x >= w || y >= h || buf.len() < (w as usize) * (h as usize) * 4 {
        return None;
    }
    let i = ((y as usize) * (w as usize) + (x as usize)) * 4;
    Some([buf[i + 2], buf[i + 1], buf[i]])
}

pub fn rgb_to_hex([r, g, b]: [u8; 3]) -> String {
    format!("#{r:02X}{g:02X}{b:02X}")
}

/// One OCR word box in image pixel coordinates for privacy Quick Redact detection.
#[derive(Clone, Debug, PartialEq)]
pub struct OcrWordBox {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

fn is_email_token(s: &str) -> bool {
    let trimmed = s.trim_matches(|c: char| matches!(c, ',' | ';' | ':' | '(' | ')' | '<' | '>' | '"' | '\'' | '.'));
    let Some((local, domain)) = trimmed.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && !domain.is_empty()
        && domain.contains('.')
        && !domain.starts_with('.')
        && !domain.ends_with('.')
        && !trimmed.contains(char::is_whitespace)
}

fn is_phone_digits(s: &str) -> bool {
    let digits = s.chars().filter(|c| c.is_ascii_digit()).count();
    let allowed = s.chars().all(|c| c.is_ascii_digit() || matches!(c, '+' | '-' | '(' | ')' | ' ' | '.'));
    allowed && (7..=15).contains(&digits)
}

/// Detects email addresses and/or phone numbers across OCR word lines (Windows 11 Snipping Tool
/// "Quick Redact" parity) and returns padded pixel bounding boxes `(x, y, w, h)` to redact.
pub fn detect_sensitive_boxes_filtered(
    lines: &[Vec<OcrWordBox>],
    redact_emails: bool,
    redact_phones: bool,
) -> Vec<(f32, f32, f32, f32)> {
    if !redact_emails && !redact_phones {
        return Vec::new();
    }
    let mut out = Vec::new();
    for line in lines {
        let mut i = 0;
        while i < line.len() {
            let w = &line[i];
            if (redact_emails && is_email_token(&w.text)) || (redact_phones && is_phone_digits(&w.text)) {
                out.push((w.x - 3.0, w.y - 2.0, w.w + 6.0, w.h + 4.0));
                i += 1;
                continue;
            }
            if !redact_phones {
                i += 1;
                continue;
            }
            // Also detect multi-word phone numbers like "+1 (555) 123 4567" or "0532 123 45 67"
            let mut combined = w.text.clone();
            let mut end = i;
            let mut min_x = w.x;
            let mut min_y = w.y;
            let mut max_x = w.x + w.w;
            let mut max_y = w.y + w.h;
            let mut matched = false;
            if w.text.chars().all(|c| c.is_ascii_digit() || matches!(c, '+' | '-' | '(' | ')'))
                && w.text.chars().any(|c| c.is_ascii_digit())
            {
                for j in (i + 1)..(i + 5).min(line.len()) {
                    let nw = &line[j];
                    if !nw.text.chars().all(|c| c.is_ascii_digit() || matches!(c, '-' | '(' | ')')) {
                        break;
                    }
                    combined.push(' ');
                    combined.push_str(&nw.text);
                    min_x = min_x.min(nw.x);
                    min_y = min_y.min(nw.y);
                    max_x = max_x.max(nw.x + nw.w);
                    max_y = max_y.max(nw.y + nw.h);
                    end = j;
                    if is_phone_digits(&combined) {
                        matched = true;
                    }
                }
            }
            if matched {
                out.push((min_x - 3.0, min_y - 2.0, (max_x - min_x) + 6.0, (max_y - min_y) + 4.0));
                i = end + 1;
            } else {
                i += 1;
            }
        }
    }
    out
}

/// Detects both email addresses and phone numbers across OCR word lines.
pub fn detect_sensitive_boxes(lines: &[Vec<OcrWordBox>]) -> Vec<(f32, f32, f32, f32)> {
    detect_sensitive_boxes_filtered(lines, true, true)
}

/// Builds a Windows 11 Snipping Tool style "Text Actions" dim-backdrop layer:
/// subtly darkens non-text pixels across `bgra` while leaving detected OCR line bands
/// 100% crisp, uncovered, and readable (zero borders/boxes drawn over text!).
pub fn apply_ocr_dim_backdrop_bgra(
    buf: &mut [u8],
    width: u32,
    height: u32,
    line_rects: &[(f32, f32, f32, f32)],
    dim_alpha: f32,
) {
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 || buf.len() < w * h * 4 {
        return;
    }
    let alpha = dim_alpha.clamp(0.0, 0.85);
    if alpha <= 0.001 {
        return;
    }
    // 1-bit-per-pixel mask of cleared (text) pixels so overlapping/adjacent lines never double-process.
    let mut clear = vec![0u8; w * h];
    let pad_x = 5.0f32;
    let pad_y = 3.0f32;
    for &(rx, ry, rw, rh) in line_rects {
        if rw <= 0.0 || rh <= 0.0 {
            continue;
        }
        let x0 = (rx - pad_x).floor().clamp(0.0, w as f32) as usize;
        let y0 = (ry - pad_y).floor().clamp(0.0, h as f32) as usize;
        let x1 = (rx + rw + pad_x).ceil().clamp(0.0, w as f32) as usize;
        let y1 = (ry + rh + pad_y).ceil().clamp(0.0, h as f32) as usize;
        for y in y0..y1 {
            let row = y * w;
            clear[row + x0..row + x1].fill(1);
        }
    }
    // Blend dark wash `(18, 18, 22)` over every non-text pixel only.
    let keep = 1.0 - alpha;
    let add_b = 22.0 * alpha;
    let add_g = 18.0 * alpha;
    let add_r = 18.0 * alpha;
    for (idx, &is_text) in clear.iter().enumerate() {
        if is_text == 0 {
            let i = idx * 4;
            buf[i] = (buf[i] as f32 * keep + add_b).round().clamp(0.0, 255.0) as u8;
            buf[i + 1] = (buf[i + 1] as f32 * keep + add_g).round().clamp(0.0, 255.0) as u8;
            buf[i + 2] = (buf[i + 2] as f32 * keep + add_r).round().clamp(0.0, 255.0) as u8;
        }
    }
}

/// Converts OCR word lines into a tab-separated table (TSV) for Excel / Word ("Copy as table").
/// Groups visually co-planar lines into rows and clusters X-segments separated by wide column gaps.
pub fn format_ocr_as_table(lines: &[Vec<OcrWordBox>], spaced: bool) -> String {
    #[derive(Clone)]
    struct Seg {
        x0: f32,
        y_mid: f32,
        h: f32,
        text: String,
    }

    let gap_str = if spaced { " " } else { "" };
    let mut segs: Vec<Seg> = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let mut sorted: Vec<&OcrWordBox> = line.iter().collect();
        sorted.sort_by(|a, b| a.x.total_cmp(&b.x));
        let avg_h = (sorted.iter().map(|w| w.h).sum::<f32>() / sorted.len() as f32).max(8.0);
        // A horizontal gap wider than ~1.6× average line height separates table columns.
        let col_gap = (avg_h * 1.65).max(18.0);

        let mut cur_x0 = sorted[0].x;
        let mut cur_x1 = sorted[0].x + sorted[0].w;
        let mut cur_y0 = sorted[0].y;
        let mut cur_y1 = sorted[0].y + sorted[0].h;
        let mut cur_txt = sorted[0].text.clone();
        for w in &sorted[1..] {
            let gap = w.x - cur_x1;
            if gap > col_gap {
                segs.push(Seg {
                    x0: cur_x0,
                    y_mid: (cur_y0 + cur_y1) * 0.5,
                    h: (cur_y1 - cur_y0).max(8.0),
                    text: cur_txt,
                });
                cur_x0 = w.x;
                cur_x1 = w.x + w.w;
                cur_y0 = w.y;
                cur_y1 = w.y + w.h;
                cur_txt = w.text.clone();
            } else {
                if !cur_txt.is_empty() && !gap_str.is_empty() {
                    cur_txt.push_str(gap_str);
                }
                cur_txt.push_str(&w.text);
                cur_x1 = cur_x1.max(w.x + w.w);
                cur_y0 = cur_y0.min(w.y);
                cur_y1 = cur_y1.max(w.y + w.h);
            }
        }
        segs.push(Seg {
            x0: cur_x0,
            y_mid: (cur_y0 + cur_y1) * 0.5,
            h: (cur_y1 - cur_y0).max(8.0),
            text: cur_txt,
        });
    }
    if segs.is_empty() {
        return String::new();
    }

    // Group segments sharing roughly the same vertical band into rows.
    segs.sort_by(|a, b| a.y_mid.total_cmp(&b.y_mid).then_with(|| a.x0.total_cmp(&b.x0)));
    let mut rows: Vec<Vec<Seg>> = Vec::new();
    for seg in segs {
        let matched = rows.last_mut().and_then(|row| {
            let row_y = row.iter().map(|s| s.y_mid).sum::<f32>() / row.len() as f32;
            let row_h = (row.iter().map(|s| s.h).fold(8.0f32, f32::max)).max(seg.h);
            ((seg.y_mid - row_y).abs() <= row_h * 0.65).then_some(row)
        });
        if let Some(row) = matched {
            row.push(seg);
        } else {
            rows.push(vec![seg]);
        }
    }
    for row in &mut rows {
        row.sort_by(|a, b| a.x0.total_cmp(&b.x0));
    }

    // Build column anchor X positions across all rows so cells align into consistent TSV columns.
    let mut all_x0: Vec<f32> = rows.iter().flat_map(|r| r.iter().map(|s| s.x0)).collect();
    all_x0.sort_by(|a, b| a.total_cmp(b));
    let avg_h = (rows.iter().flat_map(|r| r.iter().map(|s| s.h)).sum::<f32>()
        / rows.iter().map(Vec::len).sum::<usize>().max(1) as f32)
        .max(10.0);
    let anchor_tol = (avg_h * 1.4).max(20.0);
    let mut anchors: Vec<f32> = Vec::new();
    for x in all_x0 {
        if let Some(last) = anchors.last_mut() {
            if (x - *last).abs() <= anchor_tol {
                *last = (*last + x) * 0.5;
                continue;
            }
        }
        anchors.push(x);
    }

    let mut out_lines: Vec<String> = Vec::with_capacity(rows.len());
    for row in rows {
        if anchors.len() <= 1 {
            out_lines.push(row.into_iter().map(|s| s.text).collect::<Vec<_>>().join("\t"));
            continue;
        }
        let mut cols = vec![String::new(); anchors.len()];
        for seg in row {
            let col_idx = anchors
                .iter()
                .enumerate()
                .min_by(|a, b| (a.1 - seg.x0).abs().total_cmp(&(b.1 - seg.x0).abs()))
                .map(|(i, _)| i)
                .unwrap_or(0);
            if !cols[col_idx].is_empty() {
                cols[col_idx].push(' ');
            }
            cols[col_idx].push_str(&seg.text);
        }
        // Trim trailing empty columns per row
        while cols.last().is_some_and(String::is_empty) {
            cols.pop();
        }
        out_lines.push(cols.join("\t"));
    }
    out_lines.join("\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn undo_redo_and_eraser_work_cleanly() {
        let mut doc = AnnotDoc::default();
        doc.push(Annotation::Arrow { x0: 10.0, y0: 10.0, x1: 90.0, y1: 10.0, color: PALETTE[0], width: 4.0 });
        doc.push(Annotation::Rect { x: 20.0, y: 20.0, w: 60.0, h: 40.0, color: PALETTE[4], width: 3.0 });
        assert!(doc.can_undo() && !doc.can_redo());
        assert!(doc.undo());
        assert_eq!(doc.items.len(), 1);
        assert!(doc.redo());
        assert_eq!(doc.items.len(), 2);
        // Erase arrow by clicking along its shaft
        assert!(doc.erase_at(50.0, 10.0, 8.0));
        assert_eq!(doc.items.len(), 1);
    }

    #[test]
    fn rasterizer_draws_arrow_blur_redact_and_crops_cleanly() {
        let mut bgra = vec![255u8; 64 * 64 * 4];
        // Put a red/blue checkerboard inside (10..30, 10..30) to verify blur averages colors
        for y in 10..30u32 {
            for x in 10..30u32 {
                let i = ((y * 64 + x) * 4) as usize;
                let odd = (x + y) % 2 == 1;
                bgra[i..i + 4].copy_from_slice(if odd { &[0, 0, 255, 255] } else { &[255, 0, 0, 255] });
            }
        }
        let items = vec![
            Annotation::Blur { x: 10.0, y: 10.0, w: 20.0, h: 20.0, block_px: 10 },
            Annotation::Redact { x: 40.0, y: 40.0, w: 12.0, h: 12.0 },
            Annotation::Arrow { x0: 4.0, y0: 4.0, x1: 58.0, y1: 4.0, color: [255, 0, 0, 255], width: 3.0 },
        ];
        render_annotations_bgra(&mut bgra, 64, 64, &items, |_, _, _, _, _, _, _, _| {});
        // Blurred checkerboard pixel should be blended (~127, 0, ~127)
        let bp = sample_pixel_rgb(&bgra, 64, 64, 15, 15).unwrap();
        assert!(bp[0] > 90 && bp[0] < 165 && bp[2] > 90 && bp[2] < 165, "blur: {bp:?}");
        // Redacted pixel should be dark ink
        let rp = sample_pixel_rgb(&bgra, 64, 64, 45, 45).unwrap();
        assert!(rp[0] < 25 && rp[1] < 25 && rp[2] < 25, "redact: {rp:?}");
        // Arrow pixel should be red
        let ap = sample_pixel_rgb(&bgra, 64, 64, 30, 4).unwrap();
        assert!(ap[0] > 200 && ap[1] < 40, "arrow: {ap:?}");
        // Crop to 20x20
        let (cropped, cw, ch) = crop_bgra(&bgra, 64, 64, CropBox { x: 40, y: 40, w: 20, h: 20 }).unwrap();
        assert_eq!((cw, ch, cropped.len()), (20, 20, 20 * 20 * 4));
        assert_eq!(rgb_to_hex([0x1E, 0x29, 0x3B]), "#1E293B");
    }

    #[test]
    fn quick_redact_finds_emails_and_multiword_phone_numbers() {
        let lines = vec![vec![
            OcrWordBox { text: "Contact".into(), x: 10.0, y: 10.0, w: 50.0, h: 16.0 },
            OcrWordBox { text: "alice@example.com".into(), x: 70.0, y: 10.0, w: 120.0, h: 16.0 },
            OcrWordBox { text: "or".into(), x: 200.0, y: 10.0, w: 16.0, h: 16.0 },
            OcrWordBox { text: "+1".into(), x: 220.0, y: 10.0, w: 20.0, h: 16.0 },
            OcrWordBox { text: "(555)".into(), x: 244.0, y: 10.0, w: 40.0, h: 16.0 },
            OcrWordBox { text: "234-5678".into(), x: 288.0, y: 10.0, w: 68.0, h: 16.0 },
        ]];
        let boxes = detect_sensitive_boxes(&lines);
        assert_eq!(boxes.len(), 2, "email + multi-word phone: {boxes:?}");
        assert!(boxes[0].0 < 70.0 && boxes[0].2 >= 120.0);
        assert!(boxes[1].0 < 220.0 && boxes[1].2 >= 136.0);
    }

    #[test]
    fn freeform_polygon_mask_clears_outside_and_keeps_inside() {
        let mut bgra = vec![255u8; 20 * 20 * 4];
        let poly = [(5.0, 5.0), (15.0, 5.0), (15.0, 15.0), (5.0, 15.0)];
        apply_freeform_mask_bgra(&mut bgra, 20, 20, &poly);
        assert_eq!(bgra[(10 * 20 + 10) * 4 + 3], 255, "inside kept");
        assert_eq!(bgra[(1 * 20 + 1) * 4 + 3], 0, "outside cleared");
    }

    #[test]
    fn ocr_dim_backdrop_keeps_text_band_untouched_and_dims_background() {
        let mut bgra = vec![240u8; 40 * 40 * 4];
        for px in bgra.chunks_exact_mut(4) {
            px[3] = 255;
        }
        apply_ocr_dim_backdrop_bgra(&mut bgra, 40, 40, &[(10.0, 10.0, 12.0, 8.0)], 0.5);
        // Inside text band stays bright untouched (240)
        let inside = sample_pixel_rgb(&bgra, 40, 40, 15, 14).unwrap();
        assert_eq!(inside, [240, 240, 240]);
        // Far outside text band is dimmed down
        let outside = sample_pixel_rgb(&bgra, 40, 40, 1, 1).unwrap();
        assert!(outside[0] < 160 && outside[1] < 160 && outside[2] < 160, "outside dimmed: {outside:?}");
    }

    #[test]
    fn format_ocr_as_table_groups_rows_and_aligns_columns() {
        let lines = vec![
            vec![
                OcrWordBox { text: "Name".into(), x: 10.0, y: 10.0, w: 40.0, h: 14.0 },
                OcrWordBox { text: "Score".into(), x: 180.0, y: 10.0, w: 45.0, h: 14.0 },
            ],
            vec![
                OcrWordBox { text: "Alice".into(), x: 12.0, y: 36.0, w: 36.0, h: 14.0 },
                OcrWordBox { text: "Smith".into(), x: 52.0, y: 36.0, w: 40.0, h: 14.0 },
                OcrWordBox { text: "98".into(), x: 182.0, y: 36.0, w: 20.0, h: 14.0 },
            ],
        ];
        assert_eq!(format_ocr_as_table(&lines, true), "Name\tScore\r\nAlice Smith\t98");
    }

    #[test]
    fn quick_redact_filter_can_toggle_emails_and_phones_independently() {
        let lines = vec![vec![
            OcrWordBox { text: "bob@test.org".into(), x: 10.0, y: 10.0, w: 80.0, h: 14.0 },
            OcrWordBox { text: "555-123-4567".into(), x: 120.0, y: 10.0, w: 80.0, h: 14.0 },
        ]];
        assert_eq!(detect_sensitive_boxes_filtered(&lines, true, false).len(), 1);
        assert_eq!(detect_sensitive_boxes_filtered(&lines, false, true).len(), 1);
        assert_eq!(detect_sensitive_boxes_filtered(&lines, false, false).len(), 0);
    }
}
