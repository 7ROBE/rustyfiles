//! HyperGlass Snipping Tool Preview & Editor Window (`rf-app::snip::editor`).
//!
//! Combines the best of Windows 11 Snipping Tool and HyperSnip in pure Rust + GPUI:
//! - Full interactive annotation suite: Pen, Highlighter, Arrow, Line, Rectangle, Ellipse, Text,
//!   Blur/Pixelate, Redact, Eraser, Crop, Eyedropper, 8-color palette, stroke sizes, Undo/Redo.
//! - Windows WinRT OCR Text Actions: click/drag selectable word boxes directly over the capture,
//!   one-click "Copy all text", one-click "Quick redact" (auto-redacts emails & phone numbers),
//!   and click any OCR word box to redact it individually.
//! - One-click Pin-on-Top floating reference card, New Snip (with delay), Copy (Ctrl+C), Save (Ctrl+S).
//! - Supports both full Editor Window mode and compact Inline On-Screen Annotation mode.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::*;
use rf_core::desktop::geom::Rect;
use rf_core::snip_annot::{
    AnnotDoc, Annotation, CropBox, OcrWordBox, PALETTE, Tool, detect_sensitive_boxes,
    rgb_to_hex, sample_pixel_rgb,
};
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex};
use rf_win::dock::panel as geo;
use rf_win::ocr::Text as OcrText;
use rf_win::snip::frame::Frame;
use rf_win::snip::text_draw::render_annotated_frame;

use crate::glass_watch::{self, PopupGlass};
use crate::t;
use crate::theme::Palette as ThemePalette;

fn with_alpha(mut c: Hsla, a: f32) -> Hsla {
    c.a = a;
    c
}

fn rgba_to_hsla([r, g, b, a]: [u8; 4]) -> Hsla {
    let hex = ((r as u32) << 16) | ((g as u32) << 8) | (b as u32);
    let mut h: Hsla = rgb(hex).into();
    h.a = (a as f32) / 255.0;
    h
}

fn frame_to_render_image(f: &Frame) -> Option<Arc<RenderImage>> {
    let buf = image::RgbaImage::from_raw(f.width, f.height, f.bgra.clone())?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

struct ActiveEditor {
    handle: WindowHandle<SnipEditorView>,
}
impl Global for ActiveEditor {}

pub fn is_open(cx: &App) -> bool {
    cx.try_global::<ActiveEditor>().is_some()
}

pub fn close(cx: &mut App) {
    let Some(active) = cx.try_global::<ActiveEditor>().map(|a| a.handle) else { return };
    cx.remove_global::<ActiveEditor>();
    let _ = active.update(cx, |v, window, _| {
        v.popup = None;
        window.remove_window();
    });
    super::ended(cx);
}

/// Opens the HyperGlass Snipping Tool Editor (or compact Inline Annotation frame) on `frame`.
pub fn open(frame: Frame, region: Rect, inline_mode: bool, autosave: bool, cx: &mut App) {
    close(cx);
    let dark = rf_win::accent::system_is_dark();
    let screens = rf_win::dock::winmove::screens();
    let mid_x = (region.left + region.right) / 2;
    let mid_y = (region.top + region.bottom) / 2;
    let screen = screens
        .iter()
        .copied()
        .find(|s| mid_x >= s.rect.left && mid_x < s.rect.right && mid_y >= s.rect.top && mid_y < s.rect.bottom)
        .or_else(|| screens.into_iter().find(|s| s.primary));
    let Some(screen) = screen else { return };
    let scale = rf_win::dock::monitors::displays()
        .into_iter()
        .find(|d| d.info.handle == screen.handle)
        .map_or(1.0, |d| (d.info.dpi as f32 / 96.0).max(1.0));

    let work_w = screen.work.width() as f32 / scale;
    let work_h = screen.work.height() as f32 / scale;
    let img_w = frame.width as f32 / scale;
    let img_h = frame.height as f32 / scale;

    let (win_w, win_h) = if inline_mode {
        ((img_w + 28.0).clamp(560.0, work_w - 40.0), (img_h + 116.0).clamp(320.0, work_h - 40.0))
    } else {
        ((img_w + 120.0).clamp(760.0, (work_w - 60.0).min(1220.0)), (img_h + 190.0).clamp(480.0, (work_h - 60.0).min(860.0)))
    };

    let w_px = (win_w * scale).round() as i32;
    let h_px = (win_h * scale).round() as i32;
    let (left, top) = if inline_mode {
        let l = (region.left - (14.0 * scale).round() as i32).clamp(screen.work.left + 8, (screen.work.right - w_px - 8).max(screen.work.left + 8));
        let t = (region.top - (52.0 * scale).round() as i32).clamp(screen.work.top + 8, (screen.work.bottom - h_px - 8).max(screen.work.top + 8));
        (l, t)
    } else {
        (
            screen.work.left + (screen.work.width() - w_px) / 2,
            screen.work.top + (screen.work.height() - h_px) / 2,
        )
    };
    let win_rect = rf_win::dock::Rect::new(left, top, left + w_px, top + h_px);
    let display = DisplayId::new(screen.handle as u64);
    let bounds = Bounds::centered(Some(display), size(px(win_w), px(win_h)), cx);
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        display_id: Some(display),
        titlebar: None,
        focus: true,
        show: false,
        kind: WindowKind::Normal,
        is_movable: true,
        is_resizable: true,
        is_minimizable: true,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };

    let Ok(handle) = cx.open_window_sync(opts, move |window, cx| {
        cx.new(|cx| SnipEditorView::new(frame, dark, inline_mode, autosave, window, cx))
    }) else {
        return;
    };
    let Ok(hwnd) = handle.update(cx, |v, _, _| v.hwnd) else { return };
    cx.set_global(ActiveEditor { handle });

    cx.spawn(async move |cx| {
        rf_win::window::set_dark_mode(hwnd, dark);
        geo::show_at(hwnd, win_rect);
        geo::show_at(hwnd, win_rect);
        rf_win::window::bring_to_front_quietly(hwnd);
        let _ = cx.update(|cx| {
            let _ = handle.update(cx, |v, window, cx| v.on_shown(window, cx));
        });
    })
    .detach();
}

enum DragAction {
    Stroke { tool: Tool, points: Vec<(f32, f32)> },
    Shape { tool: Tool, x0: f32, y0: f32, x1: f32, y1: f32 },
    Crop { x0: f32, y0: f32, x1: f32, y1: f32 },
    Erase,
}

pub struct SnipEditorView {
    hwnd: isize,
    base: Frame,
    rendered: Frame,
    preview_img: Option<Arc<RenderImage>>,
    doc: AnnotDoc,
    tool: Tool,
    color: [u8; 4],
    stroke_w: f32,
    drag: Option<DragAction>,
    pending_crop: Option<CropBox>,
    /// Active inline text entry position `(img_x, img_y)` and current text buffer.
    text_entry: Option<(f32, f32, String)>,
    /// Eyedropper live hovered pixel RGB & coordinate.
    eyedrop: Option<([u8; 3], u32, u32)>,
    /// OCR Text Actions state.
    ocr_open: bool,
    ocr_loading: bool,
    ocr_text: Option<OcrText>,
    ocr_err: Option<String>,
    /// Transient status banner (e.g. "Copied to clipboard", "Saved PNG", "#38BDF8 copied").
    status_msg: Option<String>,
    /// Exact laid-out bounds of the canvas div in window coordinates (updated by `gpui::canvas`).
    canvas_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Last computed canvas display geometry `(origin_x, origin_y, disp_w, disp_h)` in canvas-box coords.
    canvas_fit: (f32, f32, f32, f32),
    zoom: f32,
    dark: bool,
    inline_mode: bool,
    focus: FocusHandle,
    popup: Option<PopupGlass>,
    _watch: Option<Task<()>>,
    _status_task: Option<Task<()>>,
}

impl SnipEditorView {
    fn new(base: Frame, dark: bool, inline_mode: bool, autosave: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        window.on_window_should_close(cx, |_, cx| {
            cx.defer(close);
            false
        });
        let preview_img = frame_to_render_image(&base);
        let rendered = base.clone();
        let mut this = Self {
            hwnd: crate::look::window::hwnd_of(window),
            base,
            rendered,
            preview_img,
            doc: AnnotDoc::default(),
            tool: Tool::Pen,
            color: PALETTE[0],
            stroke_w: 4.0,
            drag: None,
            pending_crop: None,
            text_entry: None,
            eyedrop: None,
            ocr_open: false,
            ocr_loading: false,
            ocr_text: None,
            ocr_err: None,
            status_msg: None,
            canvas_bounds: Rc::new(Cell::new(Bounds::default())),
            canvas_fit: (0.0, 0.0, 1.0, 1.0),
            zoom: 1.0,
            dark,
            inline_mode,
            focus: cx.focus_handle(),
            popup: None,
            _watch: None,
            _status_task: None,
        };
        if autosave {
            this.save_to_disk(cx);
        }
        this
    }

    fn on_shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.popup = Some(PopupGlass::start_dock_panel_thin_rim(self.hwnd, self.dark, 1.0));
        self._watch = Some(glass_watch::watch(cx, |this: &mut Self| this.popup.as_mut()));
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn flash_status(&mut self, msg: impl Into<String>, cx: &mut Context<Self>) {
        self.status_msg = Some(msg.into());
        self._status_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_secs(3)).await;
            let _ = this.update(cx, |this, cx| {
                this.status_msg = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn rebuild_preview(&mut self, cx: &mut Context<Self>) {
        let mut temp_doc = self.doc.clone();
        if let Some(ref drag) = self.drag {
            if let Some(a) = self.drag_to_annotation(drag) {
                temp_doc.items.push(a);
            }
        }
        self.rendered = render_annotated_frame(&self.base, &temp_doc);
        self.preview_img = frame_to_render_image(&self.rendered);
        cx.notify();
    }

    fn drag_to_annotation(&self, drag: &DragAction) -> Option<Annotation> {
        match drag {
            DragAction::Stroke { tool: Tool::Pen, points } => Some(Annotation::Pen {
                points: points.clone(),
                color: self.color,
                width: self.stroke_w,
            }),
            DragAction::Stroke { tool: Tool::Highlighter, points } => Some(Annotation::Highlighter {
                points: points.clone(),
                color: self.color,
                width: (self.stroke_w * 4.2).max(16.0),
            }),
            DragAction::Shape { tool: Tool::Arrow, x0, y0, x1, y1 } => Some(Annotation::Arrow {
                x0: *x0, y0: *y0, x1: *x1, y1: *y1, color: self.color, width: self.stroke_w,
            }),
            DragAction::Shape { tool: Tool::Line, x0, y0, x1, y1 } => Some(Annotation::Line {
                x0: *x0, y0: *y0, x1: *x1, y1: *y1, color: self.color, width: self.stroke_w,
            }),
            DragAction::Shape { tool: Tool::Rect, x0, y0, x1, y1 } => Some(Annotation::Rect {
                x: *x0, y: *y0, w: *x1 - *x0, h: *y1 - *y0, color: self.color, width: self.stroke_w,
            }),
            DragAction::Shape { tool: Tool::Ellipse, x0, y0, x1, y1 } => Some(Annotation::Ellipse {
                cx: (*x0 + *x1) * 0.5,
                cy: (*y0 + *y1) * 0.5,
                rx: (*x1 - *x0).abs() * 0.5,
                ry: (*y1 - *y0).abs() * 0.5,
                color: self.color,
                width: self.stroke_w,
            }),
            DragAction::Shape { tool: Tool::Blur, x0, y0, x1, y1 } => Some(Annotation::Blur {
                x: *x0, y: *y0, w: *x1 - *x0, h: *y1 - *y0, block_px: 12,
            }),
            DragAction::Shape { tool: Tool::Redact, x0, y0, x1, y1 } => Some(Annotation::Redact {
                x: *x0, y: *y0, w: *x1 - *x0, h: *y1 - *y0,
            }),
            _ => None,
        }
    }

    fn copy_image(&mut self, close_after: bool, cx: &mut Context<Self>) {
        let frame = render_annotated_frame(&self.base, &self.doc);
        let msg_ok = t!("Panoya kopyalandı").to_string();
        let msg_err = t!("Panoya kopyalanamadı").to_string();
        cx.spawn(async move |this, cx| {
            let ok = cx
                .background_executor()
                .spawn(async move {
                    let formats = rf_win::snip::encode::Formats::of(&frame);
                    match rf_win::snip::clip::SystemClipboard::new() {
                        Ok(mut clip) => rf_win::snip::clip::write(&mut clip, &formats).is_ok(),
                        Err(_) => false,
                    }
                })
                .await;
            if close_after && ok {
                let _ = cx.update(close);
            } else {
                let _ = this.update(cx, |this, cx| {
                    this.flash_status(if ok { msg_ok } else { msg_err }, cx);
                });
            }
        })
        .detach();
    }

    fn save_to_disk(&mut self, cx: &mut Context<Self>) {
        let frame = render_annotated_frame(&self.base, &self.doc);
        let stem = t!("Ekran alıntısı").to_string();
        let msg_err = t!("Dosya kaydedilemedi").to_string();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let formats = rf_win::snip::encode::Formats::of(&frame);
                    let dir = rf_win::snip::save::screenshots_dir()?;
                    let now = rf_win::snip::save::local_time();
                    rf_win::snip::save::save_png(&dir, &formats.png, &stem, &now).ok()
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                if let Some(p) = res {
                    let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    this.flash_status(format!("{}: {name}", t!("Kaydedildi")), cx);
                } else {
                    this.flash_status(msg_err, cx);
                }
            });
        })
        .detach();
    }

    fn pin_on_screen(&mut self, cx: &mut Context<Self>) {
        let frame = render_annotated_frame(&self.base, &self.doc);
        cx.defer(move |cx| {
            super::pin::open(frame, cx);
        });
        self.flash_status(t!("Ekrana sabitlendi"), cx);
    }

    fn toggle_ocr(&mut self, cx: &mut Context<Self>) {
        if self.ocr_open {
            self.ocr_open = false;
            cx.notify();
            return;
        }
        self.ocr_open = true;
        if self.ocr_text.is_some() || self.ocr_loading {
            cx.notify();
            return;
        }
        self.ocr_loading = true;
        self.ocr_err = None;
        let frame = self.rendered.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    let formats = rf_win::snip::encode::Formats::of(&frame);
                    rf_win::ocr::recognize_encoded(&formats.png)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.ocr_loading = false;
                match res {
                    Ok(txt) if txt.is_empty() => this.ocr_err = Some(t!("Alıntıda metin bulunamadı").into()),
                    Ok(txt) => this.ocr_text = Some(txt),
                    Err(rf_win::ocr::OcrError::NoLanguage) => this.ocr_err = Some(t!("Windows'ta OCR dili yüklü değil").into()),
                    Err(_) => this.ocr_err = Some(t!("Metin okunamadı").into()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn quick_redact_ocr(&mut self, cx: &mut Context<Self>) {
        let Some(ref ocr) = self.ocr_text else { return };
        let lines: Vec<Vec<OcrWordBox>> = ocr
            .lines
            .iter()
            .map(|l| {
                l.iter()
                    .map(|w| OcrWordBox { text: w.text.clone(), x: w.x, y: w.y, w: w.w, h: w.h })
                    .collect()
            })
            .collect();
        let boxes = detect_sensitive_boxes(&lines);
        if boxes.is_empty() {
            self.flash_status(t!("E-posta veya telefon bulunamadı"), cx);
            return;
        }
        let n = boxes.len();
        for (x, y, w, h) in boxes {
            self.doc.push(Annotation::Redact { x, y, w, h });
        }
        self.rebuild_preview(cx);
        self.flash_status(format!("{n} {}", t!("hassas alan karartıldı")), cx);
    }

    fn commit_text_entry(&mut self, cx: &mut Context<Self>) {
        if let Some((x, y, txt)) = self.text_entry.take() {
            if !txt.trim().is_empty() {
                self.doc.push(Annotation::Text {
                    x,
                    y,
                    text: txt,
                    color: self.color,
                    size: (18.0 + self.stroke_w * 2.0).clamp(18.0, 44.0),
                });
                self.rebuild_preview(cx);
            } else {
                cx.notify();
            }
        }
    }

    fn apply_pending_crop(&mut self, cx: &mut Context<Self>) {
        if let Some(c) = self.pending_crop.take() {
            // Bake current annotations + crop into new base frame cleanly
            let mut doc = self.doc.clone();
            doc.crop = Some(c);
            let next_base = render_annotated_frame(&self.base, &doc);
            self.base = next_base;
            self.doc = AnnotDoc::default();
            self.ocr_text = None;
            self.ocr_open = false;
            self.rebuild_preview(cx);
            self.flash_status(t!("Kırpma uygulandı"), cx);
        }
    }

    fn canvas_pos_to_img(&self, win_x: f32, win_y: f32) -> Option<(f32, f32)> {
        let cb = self.canvas_bounds.get();
        let local_x = win_x - f32::from(cb.origin.x);
        let local_y = win_y - f32::from(cb.origin.y);
        let (ox, oy, dw, dh) = self.canvas_fit;
        if dw <= 1.0 || dh <= 1.0 {
            return None;
        }
        let u = ((local_x - ox) / dw).clamp(0.0, 1.0);
        let v = ((local_y - oy) / dh).clamp(0.0, 1.0);
        Some((u * self.rendered.width as f32, v * self.rendered.height as f32))
    }

    fn on_canvas_down(&mut self, local: Point<Pixels>, cx: &mut Context<Self>) {
        let Some((ix, iy)) = self.canvas_pos_to_img(f32::from(local.x), f32::from(local.y)) else { return };
        if self.ocr_open {
            if let Some(ref ocr) = self.ocr_text {
                if let Some(at) = ocr.word_under(ix, iy, 6.0) {
                    if let Some(w) = ocr.lines.get(at.0).and_then(|l| l.get(at.1)) {
                        self.doc.push(Annotation::Redact { x: w.x - 2.0, y: w.y - 2.0, w: w.w + 4.0, h: w.h + 4.0 });
                        self.rebuild_preview(cx);
                        return;
                    }
                }
            }
        }
        match self.tool {
            Tool::Eyedropper => {
                if let Some(rgb) = sample_pixel_rgb(&self.rendered.bgra, self.rendered.width, self.rendered.height, ix as u32, iy as u32) {
                    let hex = rgb_to_hex(rgb);
                    cx.write_to_clipboard(ClipboardItem::new_string(hex.clone()));
                    self.flash_status(format!("{hex} {}", t!("Panoya kopyalandı")), cx);
                }
            }
            Tool::Text => {
                self.commit_text_entry(cx);
                self.text_entry = Some((ix, iy, String::new()));
                cx.notify();
            }
            Tool::Eraser => {
                self.drag = Some(DragAction::Erase);
                if self.doc.erase_at(ix, iy, 12.0) {
                    self.rebuild_preview(cx);
                }
            }
            Tool::Crop => {
                self.pending_crop = None;
                self.drag = Some(DragAction::Crop { x0: ix, y0: iy, x1: ix, y1: iy });
                cx.notify();
            }
            Tool::Pen | Tool::Highlighter => {
                self.drag = Some(DragAction::Stroke { tool: self.tool, points: vec![(ix, iy)] });
                self.rebuild_preview(cx);
            }
            Tool::Arrow | Tool::Line | Tool::Rect | Tool::Ellipse | Tool::Blur | Tool::Redact => {
                self.drag = Some(DragAction::Shape { tool: self.tool, x0: ix, y0: iy, x1: ix, y1: iy });
                self.rebuild_preview(cx);
            }
        }
    }

    fn on_canvas_move(&mut self, local: Point<Pixels>, cx: &mut Context<Self>) {
        let Some((ix, iy)) = self.canvas_pos_to_img(f32::from(local.x), f32::from(local.y)) else { return };
        if self.tool == Tool::Eyedropper {
            if let Some(rgb) = sample_pixel_rgb(&self.rendered.bgra, self.rendered.width, self.rendered.height, ix as u32, iy as u32) {
                self.eyedrop = Some((rgb, ix as u32, iy as u32));
                cx.notify();
            }
            return;
        }
        let Some(ref mut drag) = self.drag else { return };
        match drag {
            DragAction::Stroke { points, .. } => {
                if points.last().is_none_or(|&(lx, ly)| (lx - ix).abs() + (ly - iy).abs() >= 2.0) {
                    points.push((ix, iy));
                    self.rebuild_preview(cx);
                }
            }
            DragAction::Shape { x1, y1, .. } => {
                *x1 = ix;
                *y1 = iy;
                self.rebuild_preview(cx);
            }
            DragAction::Crop { x1, y1, .. } => {
                *x1 = ix;
                *y1 = iy;
                cx.notify();
            }
            DragAction::Erase => {
                if self.doc.erase_at(ix, iy, 12.0) {
                    self.rebuild_preview(cx);
                }
            }
        }
    }

    fn on_canvas_up(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.drag.take() else { return };
        match drag {
            DragAction::Crop { x0, y0, x1, y1 } => {
                let l = x0.min(x1).round().clamp(0.0, self.rendered.width as f32) as u32;
                let t = y0.min(y1).round().clamp(0.0, self.rendered.height as f32) as u32;
                let r = x0.max(x1).round().clamp(0.0, self.rendered.width as f32) as u32;
                let b = y0.max(y1).round().clamp(0.0, self.rendered.height as f32) as u32;
                if r.saturating_sub(l) >= 16 && b.saturating_sub(t) >= 16 {
                    self.pending_crop = Some(CropBox { x: l, y: t, w: r - l, h: b - t });
                }
                cx.notify();
            }
            DragAction::Erase => {}
            other => {
                if let Some(a) = self.drag_to_annotation(&other) {
                    self.doc.push(a);
                }
                self.rebuild_preview(cx);
            }
        }
    }
}

impl Render for SnipEditorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = if self.dark { ThemePalette::dark() } else { ThemePalette::light() };
        let fill = glass_watch::dock_panel_fill(self.dark, self.popup.as_ref().is_none_or(|g| g.fallback()));
        let border = if self.dark { with_alpha(gpui::white(), 0.14) } else { with_alpha(gpui::black(), 0.14) };
        let wash = if self.dark { with_alpha(gpui::white(), 0.07) } else { with_alpha(gpui::black(), 0.06) };

        let vp = window.viewport_size();
        let cb = self.canvas_bounds.get();
        let top_h: f32 = if self.ocr_open || self.text_entry.is_some() || self.pending_crop.is_some() { 138.0 } else { 98.0 };
        let canvas_w = if f32::from(cb.size.width) > 40.0 {
            f32::from(cb.size.width)
        } else {
            (f32::from(vp.width) - 24.0).max(200.0)
        };
        let canvas_h = if f32::from(cb.size.height) > 40.0 {
            f32::from(cb.size.height)
        } else {
            (f32::from(vp.height) - top_h - 16.0).max(160.0)
        };
        let iw = self.rendered.width.max(1) as f32;
        let ih = self.rendered.height.max(1) as f32;
        let base_scale = (canvas_w / iw).min(canvas_h / ih).min(1.0);
        let fit_scale = (base_scale * self.zoom).clamp(0.15, 3.0);
        let disp_w = iw * fit_scale;
        let disp_h = ih * fit_scale;
        let ox = ((canvas_w - disp_w) * 0.5).max(0.0);
        let oy = ((canvas_h - disp_h) * 0.5).max(0.0);
        self.canvas_fit = (ox, oy, disp_w, disp_h);

        let tools: [(Tool, L, &'static str); 12] = [
            (Tool::Pen, L::Pencil, t!("Kalem")),
            (Tool::Highlighter, L::PenTool, t!("Fosforlu kalem")),
            (Tool::Arrow, L::ArrowUpRight, t!("Ok")),
            (Tool::Line, L::Minus, t!("Çizgi")),
            (Tool::Rect, L::Square, t!("Dikdörtgen")),
            (Tool::Ellipse, L::Disc3, t!("Daire")),
            (Tool::Text, L::Type, t!("Metin")),
            (Tool::Blur, L::EyeOff, t!("Bulanıklaştır")),
            (Tool::Redact, L::ShieldAlert, t!("Karart")),
            (Tool::Eraser, L::Eraser, t!("Silgi")),
            (Tool::Crop, L::Crop, t!("Kırp")),
            (Tool::Eyedropper, L::Palette, t!("Renk seçici")),
        ];

        // Live crop rectangle overlay in canvas coordinates
        let live_crop_box = match &self.drag {
            Some(DragAction::Crop { x0, y0, x1, y1 }) => Some((x0.min(*x1), y0.min(*y1), (x1 - x0).abs(), (y1 - y0).abs())),
            _ => self.pending_crop.map(|c| (c.x as f32, c.y as f32, c.w as f32, c.h as f32)),
        };

        let mut root = div()
            .id("snip-editor-root")
            .font_family(super::ui_font(cx))
            .size_full()
            .rounded(px(14.))
            .bg(fill)
            .border_1()
            .border_color(border)
            .text_color(theme.text)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                // Handle inline text entry keyboard input first
                if let Some((_, _, ref mut buf)) = this.text_entry {
                    match ev.keystroke.key.as_str() {
                        "enter" => {
                            this.commit_text_entry(cx);
                            return;
                        }
                        "escape" => {
                            this.text_entry = None;
                            cx.notify();
                            return;
                        }
                        "backspace" => {
                            buf.pop();
                            cx.notify();
                            return;
                        }
                        "space" => {
                            buf.push(' ');
                            cx.notify();
                            return;
                        }
                        _ => {
                            if let Some(ref ch) = ev.keystroke.key_char {
                                if !ev.keystroke.modifiers.control && !ev.keystroke.modifiers.alt {
                                    buf.push_str(ch);
                                    cx.notify();
                                    return;
                                }
                            }
                        }
                    }
                    return;
                }
                let ctrl = ev.keystroke.modifiers.control;
                match ev.keystroke.key.as_str() {
                    "escape" => cx.defer(close),
                    "enter" if this.inline_mode => this.copy_image(true, cx),
                    "c" if ctrl => this.copy_image(this.inline_mode, cx),
                    "s" if ctrl => this.save_to_disk(cx),
                    "z" if ctrl => {
                        if this.doc.undo() {
                            this.rebuild_preview(cx);
                        }
                    }
                    "y" if ctrl => {
                        if this.doc.redo() {
                            this.rebuild_preview(cx);
                        }
                    }
                    _ => {}
                }
            }))
            .p_3()
            .flex()
            .flex_col()
            .gap_2();

        // Row 1: Header (App title + New Snip + OCR + Pin + Copy + Save + Close)
        root = root.child(
            h_flex()
                .h(px(34.))
                .justify_between()
                .items_center()
                .gap_2()
                .child(
                    h_flex()
                        .flex_1()
                        .h_full()
                        .gap_2()
                        .items_center()
                        .window_control_area(WindowControlArea::Drag)
                        .child(Icon::new(L::Scissors).size(px(15.)).text_color(theme.accent))
                        .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(t!("Ekran Alıntısı Aracı")))
                        .child(
                            div()
                                .text_xs()
                                .text_color(theme.text_secondary)
                                .child(format!("{} × {}", self.rendered.width, self.rendered.height)),
                        )
                        .when_some(self.status_msg.clone(), |d, msg| {
                            d.child(
                                div()
                                    .px_2()
                                    .py_0p5()
                                    .rounded(px(6.))
                                    .bg(with_alpha(theme.accent, 0.22))
                                    .text_xs()
                                    .text_color(theme.text)
                                    .child(msg),
                            )
                        }),
                )
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        .child(
                            div()
                                .id("snip-ed-new")
                                .h(px(28.))
                                .px_2p5()
                                .rounded(px(7.))
                                .bg(wash)
                                .border_1()
                                .border_color(border)
                                .flex()
                                .items_center()
                                .gap_1()
                                .text_xs()
                                .cursor_pointer()
                                .hover(|s| s.border_color(theme.accent))
                                .child(Icon::new(L::Plus).size(px(13.)))
                                .child(t!("Yeni"))
                                .on_click(|_, _, cx| {
                                    cx.defer(|cx| {
                                        close(cx);
                                        super::start_own_public(cx);
                                    });
                                }),
                        )
                        .child(
                            div()
                                .id("snip-ed-ocr")
                                .h(px(28.))
                                .px_2p5()
                                .rounded(px(7.))
                                .border_1()
                                .flex()
                                .items_center()
                                .gap_1()
                                .text_xs()
                                .cursor_pointer()
                                .when(self.ocr_open, |d| d.bg(with_alpha(theme.accent, 0.26)).border_color(theme.accent))
                                .when(!self.ocr_open, |d| d.bg(wash).border_color(border).hover(|s| s.border_color(theme.accent)))
                                .child(Icon::new(L::FileText).size(px(13.)))
                                .child(t!("Metin işlemleri (OCR)"))
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_ocr(cx))),
                        )
                        .child(
                            div()
                                .id("snip-ed-pin")
                                .h(px(28.))
                                .px_2p5()
                                .rounded(px(7.))
                                .bg(wash)
                                .border_1()
                                .border_color(border)
                                .flex()
                                .items_center()
                                .gap_1()
                                .text_xs()
                                .cursor_pointer()
                                .hover(|s| s.border_color(theme.accent))
                                .child(Icon::new(L::Pin).size(px(13.)))
                                .child(t!("Sabitle"))
                                .on_click(cx.listener(|this, _, _, cx| this.pin_on_screen(cx))),
                        )
                        .child(
                            div()
                                .id("snip-ed-copy")
                                .h(px(28.))
                                .px_2p5()
                                .rounded(px(7.))
                                .bg(with_alpha(theme.accent, 0.24))
                                .border_1()
                                .border_color(theme.accent)
                                .flex()
                                .items_center()
                                .gap_1()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .cursor_pointer()
                                .hover(|s| s.bg(with_alpha(theme.accent, 0.36)))
                                .child(Icon::new(L::Copy).size(px(13.)))
                                .child(t!("Kopyala"))
                                .on_click(cx.listener(|this, _, _, cx| this.copy_image(this.inline_mode, cx))),
                        )
                        .child(
                            div()
                                .id("snip-ed-save")
                                .h(px(28.))
                                .px_2p5()
                                .rounded(px(7.))
                                .bg(wash)
                                .border_1()
                                .border_color(border)
                                .flex()
                                .items_center()
                                .gap_1()
                                .text_xs()
                                .cursor_pointer()
                                .hover(|s| s.border_color(theme.accent))
                                .child(Icon::new(L::Save).size(px(13.)))
                                .child(t!("Kaydet"))
                                .on_click(cx.listener(|this, _, _, cx| this.save_to_disk(cx))),
                        )
                        .child(
                            div()
                                .id("snip-ed-close")
                                .size(px(28.))
                                .rounded(px(7.))
                                .bg(wash)
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .hover(|s| s.bg(with_alpha(rgb(0xEF4444).into(), 0.25)))
                                .child(Icon::new(L::X).size(px(13.)))
                                .on_click(|_, _, cx| cx.defer(close)),
                        ),
                ),
        );

        // Row 2: Annotation Tools + Color Palette + Stroke Width + Undo/Redo
        root = root.child(
            h_flex()
                .h(px(36.))
                .px_2()
                .rounded(px(9.))
                .bg(wash)
                .border_1()
                .border_color(border)
                .justify_between()
                .items_center()
                .gap_2()
                .child(
                    h_flex()
                        .gap_1()
                        .items_center()
                        .children(tools.into_iter().enumerate().map(|(i, (tl, ic, lbl))| {
                            let active = self.tool == tl;
                            div()
                                .id(("snip-tool", i))
                                .size(px(28.))
                                .rounded(px(6.))
                                .border_1()
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .tooltip(move |_, cx| rf_ui::tooltip::label(lbl, cx))
                                .when(active, |d| d.bg(with_alpha(theme.accent, 0.30)).border_color(theme.accent))
                                .when(!active, |d| d.border_color(transparent_black()).hover(|s| s.bg(wash)))
                                .child(Icon::new(ic).size(px(14.)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.commit_text_entry(cx);
                                    this.tool = tl;
                                    if tl != Tool::Eyedropper {
                                        this.eyedrop = None;
                                    }
                                    cx.notify();
                                }))
                        })),
                )
                .child(
                    h_flex()
                        .gap_1p5()
                        .items_center()
                        // Color swatches
                        .children(PALETTE.into_iter().enumerate().map(|(i, c)| {
                            let active = self.color == c;
                            div()
                                .id(("snip-col", i))
                                .size(px(18.))
                                .rounded_full()
                                .bg(rgba_to_hsla(c))
                                .border_2()
                                .border_color(if active { theme.accent } else { border })
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.color = c;
                                    cx.notify();
                                }))
                        }))
                        .child(div().w(px(1.)).h(px(18.)).mx_1().bg(border))
                        // Stroke sizes S / M / L
                        .children([(2.5f32, "S"), (4.5, "M"), (8.0, "L")].into_iter().enumerate().map(|(i, (sw, lbl))| {
                            let active = (self.stroke_w - sw).abs() < 0.8;
                            div()
                                .id(("snip-sw", i))
                                .w(px(22.))
                                .h(px(22.))
                                .rounded(px(5.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_xs()
                                .cursor_pointer()
                                .when(active, |d| d.bg(with_alpha(theme.accent, 0.30)).font_weight(FontWeight::BOLD))
                                .when(!active, |d| d.text_color(theme.text_secondary).hover(|s| s.bg(wash)))
                                .child(lbl)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.stroke_w = sw;
                                    cx.notify();
                                }))
                        }))
                        .child(div().w(px(1.)).h(px(18.)).mx_1().bg(border))
                        // Undo / Redo
                        .child(
                            div()
                                .id("snip-ed-undo")
                                .size(px(26.))
                                .rounded(px(6.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .opacity(if self.doc.can_undo() { 1.0 } else { 0.4 })
                                .hover(|s| s.bg(wash))
                                .child(Icon::new(L::Undo2).size(px(14.)))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if this.doc.undo() {
                                        this.rebuild_preview(cx);
                                    }
                                })),
                        )
                        .child(
                            div()
                                .id("snip-ed-redo")
                                .size(px(26.))
                                .rounded(px(6.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .cursor_pointer()
                                .opacity(if self.doc.can_redo() { 1.0 } else { 0.4 })
                                .hover(|s| s.bg(wash))
                                .child(Icon::new(L::Redo2).size(px(14.)))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if this.doc.redo() {
                                        this.rebuild_preview(cx);
                                    }
                                })),
                        ),
                ),
        );

        // Contextual bar: OCR Actions / Inline Text Entry / Pending Crop Confirm
        if self.ocr_open {
            root = root.child(
                h_flex()
                    .h(px(32.))
                    .px_2p5()
                    .rounded(px(8.))
                    .bg(with_alpha(theme.accent, 0.12))
                    .border_1()
                    .border_color(with_alpha(theme.accent, 0.45))
                    .justify_between()
                    .items_center()
                    .child(
                        div().text_xs().text_color(theme.text).child(if self.ocr_loading {
                            t!("Metin okunuyor…").to_string()
                        } else if let Some(ref e) = self.ocr_err {
                            e.clone()
                        } else {
                            t!("Bir sözcüğe tıklayarak karartabilir ya da tüm metni kopyalayabilirsiniz.").to_string()
                        }),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .when(self.ocr_text.is_some(), |d| {
                                d.child(
                                    div()
                                        .id("snip-ocr-copy-all")
                                        .px_2()
                                        .py_0p5()
                                        .rounded(px(6.))
                                        .bg(with_alpha(theme.accent, 0.25))
                                        .text_xs()
                                        .cursor_pointer()
                                        .child(t!("Tüm metni kopyala"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(ref txt) = this.ocr_text {
                                                cx.write_to_clipboard(ClipboardItem::new_string(txt.all()));
                                                this.flash_status(t!("Metin panoya kopyalandı"), cx);
                                            }
                                        })),
                                )
                                .child(
                                    div()
                                        .id("snip-ocr-redact")
                                        .px_2()
                                        .py_0p5()
                                        .rounded(px(6.))
                                        .bg(wash)
                                        .border_1()
                                        .border_color(border)
                                        .text_xs()
                                        .cursor_pointer()
                                        .child(t!("Hızlı karart (E-posta / Telefon)"))
                                        .on_click(cx.listener(|this, _, _, cx| this.quick_redact_ocr(cx))),
                                )
                            }),
                    ),
            );
        } else if let Some((_, _, ref txt)) = self.text_entry {
            let shown = if txt.is_empty() { t!("Yazın ve Enter'a basın…").to_string() } else { format!("{txt}|") };
            root = root.child(
                h_flex()
                    .h(px(32.))
                    .px_2p5()
                    .rounded(px(8.))
                    .bg(with_alpha(theme.accent, 0.14))
                    .border_1()
                    .border_color(theme.accent)
                    .justify_between()
                    .items_center()
                    .child(div().text_xs().child(shown))
                    .child(
                        div()
                            .id("snip-text-ok")
                            .px_2()
                            .py_0p5()
                            .rounded(px(6.))
                            .bg(with_alpha(theme.accent, 0.30))
                            .text_xs()
                            .cursor_pointer()
                            .child(t!("Ekle"))
                            .on_click(cx.listener(|this, _, _, cx| this.commit_text_entry(cx))),
                    ),
            );
        } else if self.pending_crop.is_some() {
            root = root.child(
                h_flex()
                    .h(px(32.))
                    .px_2p5()
                    .rounded(px(8.))
                    .bg(with_alpha(theme.accent, 0.14))
                    .border_1()
                    .border_color(theme.accent)
                    .justify_between()
                    .items_center()
                    .child(div().text_xs().child(t!("Seçili alanı kırpmak için onaylayın")))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(
                                div()
                                    .id("snip-crop-apply")
                                    .px_2()
                                    .py_0p5()
                                    .rounded(px(6.))
                                    .bg(with_alpha(theme.accent, 0.32))
                                    .text_xs()
                                    .cursor_pointer()
                                    .child(t!("Kırpmayı uygula"))
                                    .on_click(cx.listener(|this, _, _, cx| this.apply_pending_crop(cx))),
                            )
                            .child(
                                div()
                                    .id("snip-crop-cancel")
                                    .px_2()
                                    .py_0p5()
                                    .rounded(px(6.))
                                    .bg(wash)
                                    .text_xs()
                                    .cursor_pointer()
                                    .child(t!("İptal"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.pending_crop = None;
                                        cx.notify();
                                    })),
                            ),
                    ),
            );
        }

        // Row 3: Interactive Screenshot Canvas
        let bounds_probe = self.canvas_bounds.clone();
        let mut canvas = div()
            .id("snip-editor-canvas")
            .relative()
            .flex_1()
            .w_full()
            .rounded(px(10.))
            .bg(if self.dark { with_alpha(gpui::black(), 0.35) } else { with_alpha(gpui::black(), 0.08) })
            .border_1()
            .border_color(border)
            .overflow_hidden()
            .cursor_crosshair()
            .child(canvas(move |b, _, _| bounds_probe.set(b), |_, _, _, _| ()).absolute().top_0().left_0().size_full())
            .when_some(self.preview_img.clone(), |d, image| {
                d.child(
                    img(image)
                        .absolute()
                        .left(px(ox))
                        .top(px(oy))
                        .w(px(disp_w))
                        .h(px(disp_h))
                        .object_fit(ObjectFit::Fill),
                )
            })
            .on_scroll(cx.listener(|this, ev: &ScrollEvent, _, cx| {
                let dy = match ev.delta {
                    ScrollDelta::Lines(p) => p.y,
                    ScrollDelta::Pixels(p) => f32::from(p.y) / 40.0,
                };
                if dy.abs() > 0.01 {
                    let factor = if dy > 0.0 { 1.12 } else { 1.0 / 1.12 };
                    this.zoom = (this.zoom * factor).clamp(0.25, 3.0);
                    cx.notify();
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, _, cx| this.on_canvas_down(ev.position, cx)),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| this.on_canvas_move(ev.position, cx)))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| this.on_canvas_up(cx)))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, _, cx| this.on_canvas_up(cx)));

        // OCR interactive word boxes
        if self.ocr_open {
            if let Some(ref ocr) = self.ocr_text {
                for (_, w) in ocr.words() {
                    let bx = ox + (w.x / iw) * disp_w;
                    let by = oy + (w.y / ih) * disp_h;
                    let bw = ((w.w / iw) * disp_w).max(6.0);
                    let bh = ((w.h / ih) * disp_h).max(6.0);
                    canvas = canvas.child(
                        div()
                            .absolute()
                            .left(px(bx))
                            .top(px(by))
                            .w(px(bw))
                            .h(px(bh))
                            .rounded(px(3.))
                            .bg(with_alpha(theme.accent, 0.22))
                            .border_1()
                            .border_color(with_alpha(theme.accent, 0.72)),
                    );
                }
            }
        }

        // Pending / active crop outline
        if let Some((cx0, cy0, cw, ch)) = live_crop_box {
            canvas = canvas.child(
                div()
                    .absolute()
                    .left(px(ox + (cx0 / iw) * disp_w))
                    .top(px(oy + (cy0 / ih) * disp_h))
                    .w(px((cw / iw) * disp_w))
                    .h(px((ch / ih) * disp_h))
                    .border_2()
                    .border_color(theme.accent)
                    .bg(with_alpha(theme.accent, 0.12)),
            );
        }

        // Eyedropper live HUD badge
        if let Some((c_rgb, ex, ey)) = self.eyedrop {
            let hex = rgb_to_hex(c_rgb);
            canvas = canvas.child(
                h_flex()
                    .absolute()
                    .left(px(12.))
                    .bottom(px(12.))
                    .px_2p5()
                    .py_1()
                    .gap_2()
                    .rounded(px(8.))
                    .bg(with_alpha(gpui::black(), 0.80))
                    .border_1()
                    .border_color(border)
                    .items_center()
                    .child(div().size(px(16.)).rounded(px(4.)).bg(rgba_to_hsla([c_rgb[0], c_rgb[1], c_rgb[2], 255])))
                    .child(
                        div()
                            .text_xs()
                            .text_color(gpui::white())
                            .child(format!("{hex}  ·  rgb({}, {}, {})  ·  ({ex}, {ey})", c_rgb[0], c_rgb[1], c_rgb[2])),
                    ),
            );
        }

        root.child(canvas)
    }
}
