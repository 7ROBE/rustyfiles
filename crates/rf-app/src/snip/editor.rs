//! Windows 11 Snipping Tool + HyperSnip HyperGlass Preview & Editor Window (`rf-app::snip::editor`).
//!
//! Layout modeled directly on Windows 11 Snipping Tool:
//! - Native window title bar (`rf_ui::title_bar`) with Minimize / Maximize / Close and Snap support.
//! - Clean single-row top command bar:
//!   - Left: `[+ New]` `[Snip | Record]` `[Mode ▾]` `[Delay ▾]`
//!   - Center: Pen, Highlighter, Shapes/Arrows (`▾`), Text, Privacy Blur/Redact (`▾`), Eraser, Crop,
//!     Color & Thickness (`▾`), Text Actions (OCR), Eyedropper, Undo, Redo
//!   - Right: `[Edit in Paint]` `[Pin]` `[Copy]` `[Save]` `[⋯]`
//! - Windows 11 "Text Actions" OCR mode:
//!   - Subtly dims ONLY the non-text background pixels while leaving detected text lines 100% sharp
//!     and completely uncovered (zero borders or boxes drawn over text).
//!   - Smooth I-beam click-and-drag across detected text with clean translucent accent selection
//!     highlight, `Ctrl+C` to copy selected text (or all text), `Ctrl+A` to select all, and
//!     right-click context menu (`Copy selected text`, `Redact selected`, `Blur selected`,
//!     `Copy all text`, `Select all`).
//!   - Slim centered Text Actions sub-bar: `[Copy all text]` `[Copy as table]` `[Quick redact ▾]`
//!     (with independent Email / Phone toggles).
//! - Bottom Windows 11-style status & zoom bar: dimensions, active tool / eyedropper swatch, zoom
//!   controls (`-` / `%` / `+` / `Fit` / `100%`), plus pan when zoomed (middle-drag or Space+drag).

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::*;
use rf_core::desktop::geom::Rect;
use rf_core::snip_annot::{
    AnnotDoc, Annotation, CropBox, OcrWordBox, PALETTE, Tool, apply_ocr_dim_backdrop_bgra,
    detect_sensitive_boxes_filtered, format_ocr_as_table, rgb_to_hex, sample_pixel_rgb,
};
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex};
use rf_win::ocr::{At as OcrAt, Text as OcrText};
use rf_win::snip::frame::Frame;
use rf_win::snip::model::Mode as CaptureMode;
use rf_win::snip::text_draw::render_annotated_frame;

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
    let _ = active.update(cx, |_, window, _| {
        window.remove_window();
    });
    super::ended(cx);
}

/// Opens the Snipping Tool Editor (or compact Inline Annotation frame) on `frame`.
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
        ((img_w + 48.0).clamp(680.0, work_w - 40.0), (img_h + 152.0).clamp(380.0, work_h - 40.0))
    } else {
        (
            (img_w + 140.0).clamp(920.0, (work_w - 60.0).min(1380.0)),
            (img_h + 190.0).clamp(560.0, (work_h - 60.0).min(920.0)),
        )
    };

    let display = cx
        .displays()
        .into_iter()
        .find(|d| {
            let b = d.bounds();
            let sx = screen.rect.left as f32 / scale;
            let sy = screen.rect.top as f32 / scale;
            (f32::from(b.origin.x) - sx).abs() < 4.0 && (f32::from(b.origin.y) - sy).abs() < 4.0
        })
        .map(|d| d.id());

    let bounds = if inline_mode {
        let l = (region.left as f32 / scale - 24.0).clamp(screen.work.left as f32 / scale + 8.0, (screen.work.right as f32 / scale - win_w - 8.0).max(screen.work.left as f32 / scale + 8.0));
        let t = (region.top as f32 / scale - 84.0).clamp(screen.work.top as f32 / scale + 8.0, (screen.work.bottom as f32 / scale - win_h - 8.0).max(screen.work.top as f32 / scale + 8.0));
        Bounds::new(point(px(l), px(t)), size(px(win_w), px(win_h)))
    } else {
        Bounds::centered(display, size(px(win_w), px(win_h)), cx)
    };

    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(size(px(720.), px(420.))),
        display_id: display,
        focus: true,
        show: true,
        window_background: crate::theme::cleartype_material(WindowBackgroundAppearance::MicaBackdrop),
        ..rf_ui::title_bar::window_options()
    };

    let Ok(handle) = cx.open_window_sync(opts, move |window, cx| {
        window.set_window_title(t!("Ekran Alıntısı Aracı"));
        let hwnd = crate::look::window::hwnd_of(window);
        rf_win::window::set_dark_mode(hwnd, dark);
        crate::glass::keep_out_of_capture(hwnd);
        cx.new(|cx| SnipEditorView::new(frame, dark, inline_mode, autosave, window, cx))
    }) else {
        return;
    };
    cx.set_global(ActiveEditor { handle });
    let _ = handle.update(cx, |v, window, cx| {
        window.activate_window();
        v.glass.notify_shown();
        window.focus(&v.focus, cx);
        cx.notify();
    });
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Popover {
    Mode,
    Delay,
    Shapes,
    Privacy,
    Style,
    QuickRedact,
    More,
}

enum DragAction {
    Stroke { tool: Tool, points: Vec<(f32, f32)> },
    Shape { tool: Tool, x0: f32, y0: f32, x1: f32, y1: f32 },
    Crop { x0: f32, y0: f32, x1: f32, y1: f32 },
    Erase,
    OcrSelect { anchor: OcrAt },
    Pan { start_win: (f32, f32), start_pan: (f32, f32) },
}

/// Computes the merged per-line bounding boxes `(x, y, w, h)` of detected OCR lines in image pixels.
fn ocr_line_rects(ocr: &OcrText) -> Vec<(f32, f32, f32, f32)> {
    ocr.lines
        .iter()
        .filter(|l| !l.is_empty())
        .map(|l| {
            let mut min_x = f32::INFINITY;
            let mut min_y = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let mut max_y = f32::NEG_INFINITY;
            for w in l {
                min_x = min_x.min(w.x);
                min_y = min_y.min(w.y);
                max_x = max_x.max(w.x + w.w);
                max_y = max_y.max(w.y + w.h);
            }
            (min_x, min_y, (max_x - min_x).max(1.0), (max_y - min_y).max(1.0))
        })
        .collect()
}

/// Computes per-line merged highlight rectangles `(x, y, w, h)` in image pixels for an OCR word
/// selection range `(a, b)`, so multi-word selections look like one smooth continuous text highlight
/// (no awkward gaps between adjacent words on the same line).
fn ocr_selection_line_rects(ocr: &OcrText, a: OcrAt, b: OcrAt) -> Vec<(f32, f32, f32, f32)> {
    let (from, to) = if a <= b { (a, b) } else { (b, a) };
    let mut rects = Vec::new();
    for (li, line) in ocr.lines.iter().enumerate() {
        if li < from.0 || li > to.0 || line.is_empty() {
            continue;
        }
        let s = if li == from.0 { from.1 } else { 0 };
        let e = if li == to.0 { (to.1 + 1).min(line.len()) } else { line.len() };
        if s >= e {
            continue;
        }
        let slice = &line[s..e];
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for w in slice {
            min_x = min_x.min(w.x);
            min_y = min_y.min(w.y);
            max_x = max_x.max(w.x + w.w);
            max_y = max_y.max(w.y + w.h);
        }
        rects.push((min_x - 2.0, min_y - 1.5, (max_x - min_x) + 4.0, (max_y - min_y) + 3.0));
    }
    rects
}

fn ocr_to_word_boxes(ocr: &OcrText) -> Vec<Vec<OcrWordBox>> {
    ocr.lines
        .iter()
        .map(|l| {
            l.iter()
                .map(|w| OcrWordBox { text: w.text.clone(), x: w.x, y: w.y, w: w.w, h: w.h })
                .collect()
        })
        .collect()
}

pub struct SnipEditorView {
    base: Frame,
    rendered: Frame,
    preview_img: Option<Arc<RenderImage>>,
    /// Cached Windows 11 Text Actions dim-backdrop image (non-text dimmed, text bands 100% crisp).
    ocr_backdrop_img: Option<Arc<RenderImage>>,
    doc: AnnotDoc,
    tool: Tool,
    /// Last selected shape tool so the grouped Shapes toolbar button remembers the user's pick.
    last_shape_tool: Tool,
    /// Last selected privacy tool (`Blur` or `Redact`).
    last_privacy_tool: Tool,
    color: [u8; 4],
    stroke_w: f32,
    drag: Option<DragAction>,
    pending_crop: Option<CropBox>,
    /// Active inline text entry position `(img_x, img_y)`, current text buffer, and undo/redo history for text typing.
    text_entry: Option<TextEntryState>,
    /// Eyedropper live hovered pixel RGB & coordinate.
    eyedrop: Option<([u8; 3], u32, u32)>,
    /// Capture settings for "+ New" button right inside the Snipping Tool window.
    capture_record: bool,
    capture_mode: CaptureMode,
    capture_delay: u64,
    /// Open toolbar popover (only one at a time).
    popover: Option<Popover>,
    /// OCR Text Actions state.
    ocr_open: bool,
    ocr_loading: bool,
    ocr_text: Option<OcrText>,
    ocr_err: Option<String>,
    /// Smooth drag selection range across OCR words `(anchor, focus)`.
    ocr_sel: Option<(OcrAt, OcrAt)>,
    /// Whether the pointer is currently hovering over detected OCR text (switches cursor to I-beam).
    ocr_hover_text: bool,
    /// Quick Redact filter toggles (matching Win11 Snipping Tool dropdown).
    redact_emails: bool,
    redact_phones: bool,
    /// Right-click context menu anchored in canvas coordinates `(local_x, local_y)`.
    ocr_ctx_menu: Option<(f32, f32)>,
    /// Transient status banner in the bottom bar.
    status_msg: Option<String>,
    /// Exact laid-out bounds of the canvas div in window coordinates.
    canvas_bounds: Rc<Cell<Bounds<Pixels>>>,
    /// Last computed canvas display geometry `(origin_x, origin_y, disp_w, disp_h)` in canvas-box coords.
    canvas_fit: (f32, f32, f32, f32),
    /// Zoom factor (`zoom_fit` tracks fit mode vs explicit zoom; `pan` is offset from centered fit).
    zoom: f32,
    zoom_fit: bool,
    pan: (f32, f32),
    space_down: bool,
    dark: bool,
    inline_mode: bool,
    /// Live HyperGlass window backdrop (turns window see-through as soon as DComp glass renders).
    glass: crate::glass_watch::WindowGlass,
    focus: FocusHandle,
    _status_task: Option<Task<()>>,
}

struct TextEntryState {
    x: f32,
    y: f32,
    buf: String,
    all_selected: bool,
    undo: Vec<String>,
    redo: Vec<String>,
}

impl TextEntryState {
    fn new(x: f32, y: f32) -> Self {
        Self { x, y, buf: String::new(), all_selected: false, undo: Vec::new(), redo: Vec::new() }
    }

    fn push_undo(&mut self) {
        if self.undo.last().map(String::as_str) != Some(self.buf.as_str()) {
            self.undo.push(self.buf.clone());
            if self.undo.len() > 64 {
                self.undo.remove(0);
            }
        }
        self.redo.clear();
    }

    fn insert_str(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        self.push_undo();
        if self.all_selected {
            self.buf.clear();
            self.all_selected = false;
        }
        self.buf.push_str(s);
    }

    fn backspace(&mut self, whole_word: bool) {
        if self.buf.is_empty() {
            return;
        }
        self.push_undo();
        if self.all_selected {
            self.buf.clear();
            self.all_selected = false;
            return;
        }
        if whole_word {
            // Trim trailing spaces, then trim the last word
            while self.buf.chars().last().is_some_and(char::is_whitespace) {
                self.buf.pop();
            }
            while self.buf.chars().last().is_some_and(|c| !c.is_whitespace()) {
                self.buf.pop();
            }
        } else {
            self.buf.pop();
        }
    }

    fn undo(&mut self) -> bool {
        if let Some(prev) = self.undo.pop() {
            self.redo.push(self.buf.clone());
            self.buf = prev;
            self.all_selected = false;
            true
        } else {
            false
        }
    }

    fn redo(&mut self) -> bool {
        if let Some(next) = self.redo.pop() {
            self.undo.push(self.buf.clone());
            self.buf = next;
            self.all_selected = false;
            true
        } else {
            false
        }
    }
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
            base,
            rendered,
            preview_img,
            ocr_backdrop_img: None,
            doc: AnnotDoc::default(),
            tool: Tool::Pen,
            last_shape_tool: Tool::Arrow,
            last_privacy_tool: Tool::Blur,
            color: PALETTE[0],
            stroke_w: 4.5,
            drag: None,
            pending_crop: None,
            text_entry: None,
            eyedrop: None,
            capture_record: false,
            capture_mode: CaptureMode::Region,
            capture_delay: 0,
            popover: None,
            ocr_open: false,
            ocr_loading: false,
            ocr_text: None,
            ocr_err: None,
            ocr_sel: None,
            ocr_hover_text: false,
            redact_emails: true,
            redact_phones: true,
            ocr_ctx_menu: None,
            status_msg: None,
            canvas_bounds: Rc::new(Cell::new(Bounds::default())),
            canvas_fit: (0.0, 0.0, 1.0, 1.0),
            zoom: 1.0,
            zoom_fit: true,
            pan: (0.0, 0.0),
            space_down: false,
            dark,
            inline_mode,
            glass: Default::default(),
            focus: cx.focus_handle(),
            _status_task: None,
        };
        if autosave {
            this.save_to_disk(cx);
        }
        this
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

    fn rebuild_ocr_backdrop(&mut self) {
        if !self.ocr_open {
            self.ocr_backdrop_img = None;
            return;
        }
        let Some(ref ocr) = self.ocr_text else {
            self.ocr_backdrop_img = None;
            return;
        };
        let mut dimmed = self.rendered.clone();
        let line_rects = ocr_line_rects(ocr);
        apply_ocr_dim_backdrop_bgra(&mut dimmed.bgra, dimmed.width, dimmed.height, &line_rects, 0.44);
        self.ocr_backdrop_img = frame_to_render_image(&dimmed);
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
        if self.ocr_open {
            self.rebuild_ocr_backdrop();
        }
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

    fn select_tool(&mut self, tl: Tool, cx: &mut Context<Self>) {
        self.commit_text_entry(cx);
        self.popover = None;
        self.ocr_ctx_menu = None;
        if self.ocr_open {
            // Switching to an annotation tool exits OCR text-selection mode cleanly
            self.ocr_open = false;
            self.ocr_sel = None;
            self.ocr_hover_text = false;
            self.ocr_backdrop_img = None;
        }
        self.tool = tl;
        if matches!(tl, Tool::Arrow | Tool::Line | Tool::Rect | Tool::Ellipse) {
            self.last_shape_tool = tl;
        }
        if matches!(tl, Tool::Blur | Tool::Redact) {
            self.last_privacy_tool = tl;
        }
        if tl != Tool::Eyedropper {
            self.eyedrop = None;
        }
        cx.notify();
    }

    fn start_new_capture(&mut self, cx: &mut Context<Self>) {
        let mode = if self.capture_record { CaptureMode::Record } else { self.capture_mode };
        let delay = self.capture_delay;
        self.popover = None;
        cx.defer(move |cx| {
            close(cx);
            if delay > 0 {
                super::start_delayed_with_mode(delay, mode, cx);
            } else {
                super::start_own_with_mode(mode, cx);
            }
        });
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

    fn open_in_external(&mut self, paint: bool, cx: &mut Context<Self>) {
        self.popover = None;
        let frame = render_annotated_frame(&self.base, &self.doc);
        let msg_err = t!("Paint başlatılamadı").to_string();
        cx.spawn(async move |this, cx| {
            let ok = cx
                .background_executor()
                .spawn(async move {
                    let formats = rf_win::snip::encode::Formats::of(&frame);
                    let dir = std::env::temp_dir().join("rustyfiles-snip");
                    let now = rf_win::snip::save::local_time();
                    let path = rf_win::snip::save::save_png(&dir, &formats.png, "snip-edit", &now).ok()?;
                    if paint {
                        std::process::Command::new("mspaint.exe").arg(&path).spawn().ok()?;
                    } else {
                        rf_win::shell::open(&path).ok()?;
                    }
                    Some(())
                })
                .await
                .is_some();
            if !ok {
                let _ = this.update(cx, |this, cx| this.flash_status(msg_err, cx));
            }
        })
        .detach();
    }

    fn pin_on_screen(&mut self, cx: &mut Context<Self>) {
        self.popover = None;
        let frame = render_annotated_frame(&self.base, &self.doc);
        cx.defer(move |cx| {
            super::pin::open(frame, cx);
        });
        self.flash_status(t!("Ekrana sabitlendi"), cx);
    }

    fn toggle_ocr(&mut self, cx: &mut Context<Self>) {
        self.popover = None;
        self.ocr_ctx_menu = None;
        if self.ocr_open {
            self.ocr_open = false;
            self.ocr_sel = None;
            self.ocr_hover_text = false;
            self.ocr_backdrop_img = None;
            cx.notify();
            return;
        }
        self.commit_text_entry(cx);
        self.ocr_open = true;
        self.ocr_sel = None;
        if self.ocr_text.is_some() {
            self.rebuild_ocr_backdrop();
            cx.notify();
            return;
        }
        if self.ocr_loading {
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
                    let bgra = rf_win::thumbs::Bgra {
                        width: frame.width,
                        height: frame.height,
                        data: frame.bgra,
                    };
                    rf_win::ocr::recognize(&bgra)
                })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.ocr_loading = false;
                match res {
                    Ok(txt) if txt.is_empty() => this.ocr_err = Some(t!("Alıntıda metin bulunamadı").into()),
                    Ok(txt) => {
                        this.ocr_text = Some(txt);
                        if this.ocr_open {
                            this.rebuild_ocr_backdrop();
                        }
                    }
                    Err(rf_win::ocr::OcrError::NoLanguage) => {
                        this.ocr_err = Some(t!("Windows'ta OCR dili yüklü değil").into());
                    }
                    Err(_) => this.ocr_err = Some(t!("Metin okunamadı").into()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn copy_selected_ocr(&mut self, cx: &mut Context<Self>) -> bool {
        let (Some(ocr), Some((a, b))) = (&self.ocr_text, self.ocr_sel) else {
            return false;
        };
        let txt = ocr.between(a, b);
        if txt.is_empty() {
            return false;
        }
        cx.write_to_clipboard(ClipboardItem::new_string(txt));
        self.ocr_ctx_menu = None;
        self.flash_status(t!("Metin panoya kopyalandı"), cx);
        true
    }

    fn copy_all_ocr(&mut self, cx: &mut Context<Self>) {
        if let Some(ref txt) = self.ocr_text {
            cx.write_to_clipboard(ClipboardItem::new_string(txt.all()));
            self.ocr_ctx_menu = None;
            self.flash_status(t!("Metin panoya kopyalandı"), cx);
        }
    }

    fn copy_ocr_as_table(&mut self, cx: &mut Context<Self>) {
        if let Some(ref txt) = self.ocr_text {
            let boxes = ocr_to_word_boxes(txt);
            let tsv = format_ocr_as_table(&boxes, txt.spaced);
            if !tsv.is_empty() {
                cx.write_to_clipboard(ClipboardItem::new_string(tsv));
                self.flash_status(t!("Tablo panoya kopyalandı"), cx);
            }
        }
    }

    fn redact_selected_ocr(&mut self, blur: bool, cx: &mut Context<Self>) {
        let (Some(ocr), Some((a, b))) = (&self.ocr_text, self.ocr_sel) else {
            return;
        };
        let rects = ocr_selection_line_rects(ocr, a, b);
        if rects.is_empty() {
            return;
        }
        for (x, y, w, h) in rects {
            if blur {
                self.doc.push(Annotation::Blur { x, y, w, h, block_px: 10 });
            } else {
                self.doc.push(Annotation::Redact { x, y, w, h });
            }
        }
        self.ocr_sel = None;
        self.ocr_ctx_menu = None;
        self.rebuild_preview(cx);
    }

    fn quick_redact_ocr(&mut self, cx: &mut Context<Self>) {
        self.popover = None;
        let Some(ref ocr) = self.ocr_text else { return };
        let lines = ocr_to_word_boxes(ocr);
        let boxes = detect_sensitive_boxes_filtered(&lines, self.redact_emails, self.redact_phones);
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
        if let Some(entry) = self.text_entry.take() {
            if !entry.buf.trim().is_empty() {
                self.doc.push(Annotation::Text {
                    x: entry.x,
                    y: entry.y,
                    text: entry.buf,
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
            let mut doc = self.doc.clone();
            doc.crop = Some(c);
            let next_base = render_annotated_frame(&self.base, &doc);
            self.base = next_base;
            self.doc = AnnotDoc::default();
            self.ocr_text = None;
            self.ocr_open = false;
            self.ocr_sel = None;
            self.ocr_backdrop_img = None;
            self.pan = (0.0, 0.0);
            self.zoom = 1.0;
            self.zoom_fit = true;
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

    fn canvas_local(&self, win_pos: Point<Pixels>) -> (f32, f32) {
        let cb = self.canvas_bounds.get();
        (f32::from(win_pos.x) - f32::from(cb.origin.x), f32::from(win_pos.y) - f32::from(cb.origin.y))
    }

    fn canvas_dims(&self) -> (f32, f32) {
        let cb = self.canvas_bounds.get();
        let cw = f32::from(cb.size.width).max(200.0);
        let ch = f32::from(cb.size.height).max(160.0);
        (cw, ch)
    }

    fn fit_scale_for(&self, canvas_w: f32, canvas_h: f32) -> f32 {
        let pad = 20.0f32;
        let iw = self.rendered.width.max(1) as f32;
        let ih = self.rendered.height.max(1) as f32;
        ((canvas_w - pad * 2.0).max(40.0) / iw)
            .min((canvas_h - pad * 2.0).max(40.0) / ih)
            .min(1.0)
    }

    fn effective_scale(&self) -> f32 {
        let (cw, ch) = self.canvas_dims();
        let fit = self.fit_scale_for(cw, ch);
        if self.zoom_fit { fit } else { self.zoom }
    }

    fn clamp_pan(&mut self, scale: f32) {
        let (cw, ch) = self.canvas_dims();
        let dw = self.rendered.width.max(1) as f32 * scale;
        let dh = self.rendered.height.max(1) as f32 * scale;
        // Always allow generous panning (even at Fit/100% zoom) while keeping the image on screen
        let max_px = ((dw - cw) * 0.5 + cw * 0.35).max(dw * 0.35);
        let max_py = ((dh - ch) * 0.5 + ch * 0.35).max(dh * 0.35);
        self.pan.0 = self.pan.0.clamp(-max_px, max_px);
        self.pan.1 = self.pan.1.clamp(-max_py, max_py);
    }

    fn set_zoom_explicit(&mut self, next_scale: f32, anchor_local: Option<(f32, f32)>, cx: &mut Context<Self>) {
        let (cw, ch) = self.canvas_dims();
        let fit = self.fit_scale_for(cw, ch);
        let old = if self.zoom_fit { fit } else { self.zoom };
        let min_z = 0.15f32.min(fit);
        let new = next_scale.clamp(min_z, 6.0);
        if (new - old).abs() < 1e-4 {
            return;
        }
        if let Some((lx, ly)) = anchor_local {
            // Keep the exact image pixel under `(lx, ly)` stationary across the zoom step
            let (ox, oy, _, _) = self.canvas_fit;
            let k = new / old.max(1e-4);
            let new_ox = lx - (lx - ox) * k;
            let new_oy = ly - (ly - oy) * k;
            let new_dw = self.rendered.width.max(1) as f32 * new;
            let new_dh = self.rendered.height.max(1) as f32 * new;
            self.pan = (new_ox - (cw - new_dw) * 0.5, new_oy - (ch - new_dh) * 0.5);
        }
        self.zoom_fit = false;
        self.zoom = new;
        self.clamp_pan(new);
        cx.notify();
    }

    fn zoom_step(&mut self, factor: f32, anchor_local: Option<(f32, f32)>, cx: &mut Context<Self>) {
        let cur = self.effective_scale();
        self.set_zoom_explicit(cur * factor, anchor_local, cx);
    }

    fn zoom_wheel(&mut self, ev: &ScrollEvent, cx: &mut Context<Self>) {
        // Use Windows' configured wheel lines per notch (typically 3; handles trackpad pixels too)
        let notches = match ev.delta {
            ScrollDelta::Lines(p) => {
                let v = if p.y.abs() >= p.x.abs() { p.y } else { p.x };
                rf_win::appvolume::notches_of_lines(v, rf_win::appvolume::wheel_lines())
            }
            ScrollDelta::Pixels(p) => {
                let v = if f32::from(p.y).abs() >= f32::from(p.x).abs() { f32::from(p.y) } else { f32::from(p.x) };
                v / 100.0
            }
        };
        if notches.abs() < 1e-4 {
            return;
        }
        let (cw, ch) = self.canvas_dims();
        let fit = self.fit_scale_for(cw, ch);
        let old = if self.zoom_fit { fit } else { self.zoom };
        let next = crate::look::viewers::zoom::step(old, fit, notches);
        let anchor = self.canvas_local(ev.position);
        if (next - fit).abs() < 1e-5 {
            self.zoom_to_fit(cx);
        } else {
            self.set_zoom_explicit(next, Some(anchor), cx);
        }
    }

    fn zoom_to_fit(&mut self, cx: &mut Context<Self>) {
        self.zoom_fit = true;
        self.zoom = 1.0;
        self.pan = (0.0, 0.0);
        cx.notify();
    }

    fn on_canvas_down(&mut self, pos: Point<Pixels>, button: MouseButton, click_count: usize, cx: &mut Context<Self>) {
        // Any canvas click dismisses toolbar popovers
        self.popover = None;
        if button == MouseButton::Middle
            || (button == MouseButton::Left && (self.space_down || (!self.ocr_open && self.tool == Tool::Pan)))
            || (button == MouseButton::Right && !self.ocr_open)
        {
            self.ocr_ctx_menu = None;
            if button == MouseButton::Left && click_count >= 2 && self.tool == Tool::Pan && !self.ocr_open {
                self.zoom_to_fit(cx);
                return;
            }
            self.drag = Some(DragAction::Pan {
                start_win: (f32::from(pos.x), f32::from(pos.y)),
                start_pan: self.pan,
            });
            cx.notify();
            return;
        }
        if button == MouseButton::Right {
            if self.ocr_open && self.ocr_text.is_some() {
                let (lx, ly) = self.canvas_local(pos);
                // If user right-clicked a word outside existing selection, select that word first
                if let (Some((ix, iy)), Some(ocr)) = (self.canvas_pos_to_img(f32::from(pos.x), f32::from(pos.y)), &self.ocr_text) {
                    if let Some(at) = ocr.word_under(ix, iy, 6.0) {
                        let already_selected = self
                            .ocr_sel
                            .is_some_and(|(a, b)| OcrText::is_between(at, a, b));
                        if !already_selected {
                            self.ocr_sel = Some((at, at));
                        }
                    }
                }
                self.ocr_ctx_menu = Some((lx, ly));
                cx.notify();
            }
            return;
        }
        if button != MouseButton::Left {
            return;
        }
        self.ocr_ctx_menu = None;
        let Some((ix, iy)) = self.canvas_pos_to_img(f32::from(pos.x), f32::from(pos.y)) else { return };

        // Smooth Windows 11 Text Actions selection (zero redaction on plain click!)
        if self.ocr_open {
            if let Some(ref ocr) = self.ocr_text {
                if click_count >= 3 {
                    // Triple-click selects the entire line under the cursor
                    if let Some((line_idx, _)) = ocr.word_under(ix, iy, 10.0) {
                        if let Some(line) = ocr.lines.get(line_idx) {
                            if !line.is_empty() {
                                self.ocr_sel = Some(((line_idx, 0), (line_idx, line.len() - 1)));
                                cx.notify();
                                return;
                            }
                        }
                    }
                }
                if let Some(at) = ocr.word_under(ix, iy, 8.0) {
                    self.ocr_sel = Some((at, at));
                    self.drag = Some(DragAction::OcrSelect { anchor: at });
                    cx.notify();
                    return;
                }
                // Clicking empty space clears selection; dragging from empty space can still sweep into nearby text
                self.ocr_sel = None;
                if let Some(near) = ocr.nearest(ix, iy) {
                    self.drag = Some(DragAction::OcrSelect { anchor: near });
                }
                cx.notify();
            }
            return;
        }

        match self.tool {
            Tool::Pan => {
                self.drag = Some(DragAction::Pan {
                    start_win: (f32::from(pos.x), f32::from(pos.y)),
                    start_pan: self.pan,
                });
                cx.notify();
            }
            Tool::Eyedropper => {
                if let Some(rgb) = sample_pixel_rgb(&self.rendered.bgra, self.rendered.width, self.rendered.height, ix as u32, iy as u32) {
                    let hex = rgb_to_hex(rgb);
                    cx.write_to_clipboard(ClipboardItem::new_string(hex.clone()));
                    self.flash_status(format!("{hex} {}", t!("Panoya kopyalandı")), cx);
                }
            }
            Tool::Text => {
                self.commit_text_entry(cx);
                self.text_entry = Some(TextEntryState::new(ix, iy));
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

    fn on_canvas_move(&mut self, pos: Point<Pixels>, cx: &mut Context<Self>) {
        if let Some(DragAction::Pan { start_win, start_pan }) = self.drag {
            self.pan = (
                start_pan.0 + (f32::from(pos.x) - start_win.0),
                start_pan.1 + (f32::from(pos.y) - start_win.1),
            );
            let sc = self.effective_scale();
            self.clamp_pan(sc);
            cx.notify();
            return;
        }
        let Some((ix, iy)) = self.canvas_pos_to_img(f32::from(pos.x), f32::from(pos.y)) else { return };

        if self.ocr_open {
            if let Some(DragAction::OcrSelect { anchor }) = self.drag {
                if let Some(ref ocr) = self.ocr_text {
                    if let Some(end) = ocr.nearest(ix, iy) {
                        if self.ocr_sel != Some((anchor, end)) {
                            self.ocr_sel = Some((anchor, end));
                            cx.notify();
                        }
                    }
                }
                return;
            }
            let over = self
                .ocr_text
                .as_ref()
                .is_some_and(|ocr| ocr.word_under(ix, iy, 8.0).is_some());
            if over != self.ocr_hover_text {
                self.ocr_hover_text = over;
                cx.notify();
            }
            return;
        }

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
            DragAction::OcrSelect { .. } | DragAction::Pan { .. } => {}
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
            DragAction::Erase | DragAction::OcrSelect { .. } | DragAction::Pan { .. } => {}
            other => {
                if let Some(a) = self.drag_to_annotation(&other) {
                    self.doc.push(a);
                }
                self.rebuild_preview(cx);
            }
        }
    }

    fn toggle_popover(&mut self, p: Popover, cx: &mut Context<Self>) {
        self.ocr_ctx_menu = None;
        self.popover = if self.popover == Some(p) { None } else { Some(p) };
        cx.notify();
    }
}

fn shape_icon(t: Tool) -> L {
    match t {
        Tool::Arrow => L::ArrowUpRight,
        Tool::Line => L::Minus,
        Tool::Rect => L::Square,
        Tool::Ellipse => L::Disc3,
        _ => L::ArrowUpRight,
    }
}

fn capture_mode_icon(m: CaptureMode) -> L {
    match m {
        CaptureMode::Region => L::Square,
        CaptureMode::Freeform => L::PenTool,
        CaptureMode::Window => L::AppWindow,
        CaptureMode::Screen => L::Monitor,
        CaptureMode::Record => L::Video,
    }
}

impl Render for SnipEditorView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let material = crate::theme::cleartype_material(WindowBackgroundAppearance::MicaBackdrop);
        let theme = ThemePalette::for_window(window).on_material(material, window);
        let want_glass = cfg!(windows) && crate::settings::glass_available() && !crate::theme::black_popups();
        self.glass.sync(want_glass, theme.dark, material, window, cx, |v: &mut SnipEditorView| &mut v.glass);
        self.dark = theme.dark;

        let glass_on = theme.liquid;
        let bg: Hsla = if glass_on {
            if self.dark { with_alpha(rgb(0x141418).into(), 0.24) } else { with_alpha(rgb(0xF6F7FA).into(), 0.34) }
        } else if theme.window_bg.a >= 1.0 {
            theme.window_bg.blend(theme.content_bg)
        } else {
            theme.content_bg
        };
        let bar_bg: Hsla = if glass_on {
            if self.dark { with_alpha(rgb(0x1A1A20).into(), 0.36) } else { with_alpha(rgb(0xFFFFFF).into(), 0.44) }
        } else if self.dark {
            with_alpha(rgb(0x2B2B2B).into(), 0.78)
        } else {
            with_alpha(rgb(0xFBFBFB).into(), 0.84)
        };
        let canvas_bg: Hsla = if glass_on {
            if self.dark { with_alpha(gpui::black(), 0.22) } else { with_alpha(gpui::black(), 0.08) }
        } else if self.dark {
            with_alpha(rgb(0x161618).into(), 0.72)
        } else {
            with_alpha(rgb(0xE8E8EC).into(), 0.72)
        };
        let card_bg: Hsla = if glass_on {
            if self.dark { with_alpha(rgb(0x1E1F24).into(), 0.86) } else { with_alpha(rgb(0xFFFFFF).into(), 0.90) }
        } else {
            theme.card_bg
        };
        let border = if self.dark { with_alpha(gpui::white(), 0.13) } else { with_alpha(gpui::black(), 0.12) };
        let hover_bg = if self.dark { with_alpha(gpui::white(), 0.09) } else { with_alpha(gpui::black(), 0.07) };
        let active_bg = if self.dark { with_alpha(gpui::white(), 0.16) } else { with_alpha(gpui::black(), 0.12) };
        let divider = if self.dark { with_alpha(gpui::white(), 0.12) } else { with_alpha(gpui::black(), 0.11) };
        let accent = theme.accent;

        // Compute display geometry of screenshot inside the canvas
        let vp = window.viewport_size();
        let cb = self.canvas_bounds.get();
        let canvas_w = if f32::from(cb.size.width) > 40.0 {
            f32::from(cb.size.width)
        } else {
            f32::from(vp.width).max(320.0)
        };
        let canvas_h = if f32::from(cb.size.height) > 40.0 {
            f32::from(cb.size.height)
        } else {
            (f32::from(vp.height) - 120.0).max(200.0)
        };
        let iw = self.rendered.width.max(1) as f32;
        let ih = self.rendered.height.max(1) as f32;
        let fit_scale = self.fit_scale_for(canvas_w, canvas_h);
        let disp_scale = if self.zoom_fit { fit_scale } else { self.zoom };
        let disp_w = iw * disp_scale;
        let disp_h = ih * disp_scale;
        let ox = (canvas_w - disp_w) * 0.5 + self.pan.0;
        let oy = (canvas_h - disp_h) * 0.5 + self.pan.1;
        self.canvas_fit = (ox, oy, disp_w, disp_h);

        let zoom_pct = (disp_scale * 100.0).round() as u32;
        let is_shape_active = !self.ocr_open && matches!(self.tool, Tool::Arrow | Tool::Line | Tool::Rect | Tool::Ellipse);
        let is_privacy_active = !self.ocr_open && matches!(self.tool, Tool::Blur | Tool::Redact);

        // Live crop rectangle overlay in image coordinates
        let live_crop_box = match &self.drag {
            Some(DragAction::Crop { x0, y0, x1, y1 }) => Some((x0.min(*x1), y0.min(*y1), (x1 - x0).abs(), (y1 - y0).abs())),
            _ => self.pending_crop.map(|c| (c.x as f32, c.y as f32, c.w as f32, c.h as f32)),
        };

        // Precompute OCR selection line rects (if any) for crisp continuous highlight
        let ocr_sel_rects: Vec<(f32, f32, f32, f32)> = if self.ocr_open {
            match (&self.ocr_text, self.ocr_sel) {
                (Some(ocr), Some((a, b))) => ocr_selection_line_rects(ocr, a, b),
                _ => Vec::new(),
            }
        } else {
            Vec::new()
        };

        // Native Windows 11 Title Bar (`Snipping Tool` + Minimize / Maximize / Close)
        let title_bar = theme.title_bar(
            px(32.),
            h_flex()
                .h_full()
                .items_center()
                .gap_2()
                .pl_1()
                .child(Icon::new(L::Scissors).size(px(14.)).text_color(accent))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.text)
                        .child(t!("Ekran Alıntısı Aracı")),
                ),
        );

        // Helper closure-like builder for icon buttons on the single-row Win11 toolbar
        let icon_btn = |id: &'static str, icon: L, active: bool, tip: &'static str| {
            div()
                .id(id)
                .size(px(32.))
                .rounded(px(5.))
                .border_1()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .tooltip(move |_, cx| rf_ui::tooltip::label(tip, cx))
                .when(active, |d| d.bg(active_bg).border_color(with_alpha(accent, 0.70)))
                .when(!active, |d| d.border_color(transparent_black()).hover(|s| s.bg(hover_bg)))
                .child(Icon::new(icon).size(px(15.)).text_color(if active { accent } else { theme.text }))
        };

        // ── Row 1: Single-Row Windows 11 Snipping Tool Command Bar ──
        let command_bar = h_flex()
            .id("snip-win11-bar")
            .h(px(46.))
            .w_full()
            .px_3()
            .bg(bar_bg)
            .border_b_1()
            .border_color(border)
            .justify_between()
            .items_center()
            .gap_2()
            // LEFT CLUSTER: [+ New] [Snip | Record] [Mode ▾] [Delay ▾]
            .child(
                h_flex()
                    .gap_1p5()
                    .items_center()
                    // + New button
                    .child(
                        h_flex()
                            .id("snip-btn-new")
                            .h(px(30.))
                            .px_2p5()
                            .gap_1p5()
                            .rounded(px(5.))
                            .bg(hover_bg)
                            .border_1()
                            .border_color(border)
                            .items_center()
                            .text_xs()
                            .font_weight(FontWeight::MEDIUM)
                            .cursor_pointer()
                            .hover(|s| s.bg(active_bg))
                            .child(Icon::new(L::Plus).size(px(13.)))
                            .child(t!("Yeni"))
                            .on_click(cx.listener(|this, _, _, cx| this.start_new_capture(cx))),
                    )
                    // Snip / Record segmented toggle
                    .child(
                        h_flex()
                            .h(px(30.))
                            .p(px(2.))
                            .rounded(px(5.))
                            .bg(if self.dark { with_alpha(gpui::black(), 0.28) } else { with_alpha(gpui::black(), 0.05) })
                            .border_1()
                            .border_color(border)
                            .items_center()
                            .gap_0p5()
                            .child(
                                div()
                                    .id("snip-seg-photo")
                                    .w(px(28.))
                                    .h(px(24.))
                                    .rounded(px(4.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .tooltip(|_, cx| rf_ui::tooltip::label(t!("Görüntü yakalama"), cx))
                                    .when(!self.capture_record, |d| d.bg(active_bg))
                                    .when(self.capture_record, |d| d.hover(|s| s.bg(hover_bg)))
                                    .child(Icon::new(L::Camera).size(px(14.)).text_color(if !self.capture_record { theme.text } else { theme.text_secondary }))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.capture_record = false;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                div()
                                    .id("snip-seg-video")
                                    .w(px(28.))
                                    .h(px(24.))
                                    .rounded(px(4.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .tooltip(|_, cx| rf_ui::tooltip::label(t!("Video kaydı"), cx))
                                    .when(self.capture_record, |d| d.bg(with_alpha(rgb(0xEF4444).into(), 0.30)))
                                    .when(!self.capture_record, |d| d.hover(|s| s.bg(hover_bg)))
                                    .child(Icon::new(L::Video).size(px(14.)).text_color(if self.capture_record { rgb(0xEF4444).into() } else { theme.text_secondary }))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.capture_record = true;
                                        cx.notify();
                                    })),
                            ),
                    )
                    // Mode dropdown button
                    .child(
                        h_flex()
                            .id("snip-drop-mode")
                            .h(px(30.))
                            .px_1p5()
                            .gap_1()
                            .rounded(px(5.))
                            .items_center()
                            .cursor_pointer()
                            .tooltip(|_, cx| rf_ui::tooltip::label(t!("Yakalama modu"), cx))
                            .when(self.popover == Some(Popover::Mode), |d| d.bg(active_bg))
                            .when(self.popover != Some(Popover::Mode), |d| d.hover(|s| s.bg(hover_bg)))
                            .child(Icon::new(capture_mode_icon(self.capture_mode)).size(px(14.)))
                            .child(Icon::new(L::ChevronDown).size(px(11.)).text_color(theme.text_secondary))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_popover(Popover::Mode, cx))),
                    )
                    // Delay timer dropdown button
                    .child(
                        h_flex()
                            .id("snip-drop-delay")
                            .h(px(30.))
                            .px_1p5()
                            .gap_1()
                            .rounded(px(5.))
                            .items_center()
                            .cursor_pointer()
                            .tooltip(|_, cx| rf_ui::tooltip::label(t!("Gecikme zamanlayıcısı"), cx))
                            .when(self.popover == Some(Popover::Delay) || self.capture_delay > 0, |d| d.bg(active_bg))
                            .when(self.popover != Some(Popover::Delay) && self.capture_delay == 0, |d| d.hover(|s| s.bg(hover_bg)))
                            .child(Icon::new(L::Timer).size(px(14.)).text_color(if self.capture_delay > 0 { accent } else { theme.text }))
                            .when(self.capture_delay > 0, |d| {
                                d.child(div().text_xs().text_color(accent).child(format!("{}s", self.capture_delay)))
                            })
                            .child(Icon::new(L::ChevronDown).size(px(11.)).text_color(theme.text_secondary))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_popover(Popover::Delay, cx))),
                    ),
            )
            // CENTER CLUSTER: Clean Windows 11 Annotation + Text Actions tools
            .child(
                h_flex()
                    .gap_0p5()
                    .items_center()
                    // Pan / Hand tool
                    .child(
                        icon_btn("snip-t-pan", L::Move, !self.ocr_open && self.tool == Tool::Pan, t!("Tuvali kaydır"))
                            .on_click(cx.listener(|this, _, _, cx| this.select_tool(Tool::Pan, cx))),
                    )
                    // Pen
                    .child(
                        icon_btn("snip-t-pen", L::Pencil, !self.ocr_open && self.tool == Tool::Pen, t!("Kalem"))
                            .on_click(cx.listener(|this, _, _, cx| this.select_tool(Tool::Pen, cx))),
                    )
                    // Highlighter
                    .child(
                        icon_btn("snip-t-hi", L::PenTool, !self.ocr_open && self.tool == Tool::Highlighter, t!("Fosforlu kalem"))
                            .on_click(cx.listener(|this, _, _, cx| this.select_tool(Tool::Highlighter, cx))),
                    )
                    // Grouped Shapes & Arrows (click selects active shape, chevron opens picker)
                    .child(
                        h_flex()
                            .id("snip-t-shapes")
                            .h(px(32.))
                            .px_1p5()
                            .gap_0p5()
                            .rounded(px(5.))
                            .border_1()
                            .items_center()
                            .cursor_pointer()
                            .tooltip(|_, cx| rf_ui::tooltip::label(t!("Şekiller ve oklar"), cx))
                            .when(is_shape_active || self.popover == Some(Popover::Shapes), |d| {
                                d.bg(active_bg).border_color(with_alpha(accent, 0.70))
                            })
                            .when(!is_shape_active && self.popover != Some(Popover::Shapes), |d| {
                                d.border_color(transparent_black()).hover(|s| s.bg(hover_bg))
                            })
                            .child(Icon::new(shape_icon(self.last_shape_tool)).size(px(15.)).text_color(if is_shape_active { accent } else { theme.text }))
                            .child(Icon::new(L::ChevronDown).size(px(10.)).text_color(theme.text_secondary))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.popover == Some(Popover::Shapes) {
                                    this.popover = None;
                                    cx.notify();
                                } else {
                                    let shape = this.last_shape_tool;
                                    this.select_tool(shape, cx);
                                    this.popover = Some(Popover::Shapes);
                                    cx.notify();
                                }
                            })),
                    )
                    // Text
                    .child(
                        icon_btn("snip-t-text", L::Type, !self.ocr_open && self.tool == Tool::Text, t!("Metin"))
                            .on_click(cx.listener(|this, _, _, cx| this.select_tool(Tool::Text, cx))),
                    )
                    // Privacy Blur / Redact
                    .child(
                        h_flex()
                            .id("snip-t-privacy")
                            .h(px(32.))
                            .px_1p5()
                            .gap_0p5()
                            .rounded(px(5.))
                            .border_1()
                            .items_center()
                            .cursor_pointer()
                            .tooltip(|_, cx| rf_ui::tooltip::label(t!("Gizlilik araçları"), cx))
                            .when(is_privacy_active || self.popover == Some(Popover::Privacy), |d| {
                                d.bg(active_bg).border_color(with_alpha(accent, 0.70))
                            })
                            .when(!is_privacy_active && self.popover != Some(Popover::Privacy), |d| {
                                d.border_color(transparent_black()).hover(|s| s.bg(hover_bg))
                            })
                            .child(
                                Icon::new(if self.last_privacy_tool == Tool::Redact { L::ShieldAlert } else { L::EyeOff })
                                    .size(px(15.))
                                    .text_color(if is_privacy_active { accent } else { theme.text }),
                            )
                            .child(Icon::new(L::ChevronDown).size(px(10.)).text_color(theme.text_secondary))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.popover == Some(Popover::Privacy) {
                                    this.popover = None;
                                    cx.notify();
                                } else {
                                    let priv_tool = this.last_privacy_tool;
                                    this.select_tool(priv_tool, cx);
                                    this.popover = Some(Popover::Privacy);
                                    cx.notify();
                                }
                            })),
                    )
                    // Eraser
                    .child(
                        icon_btn("snip-t-eraser", L::Eraser, !self.ocr_open && self.tool == Tool::Eraser, t!("Silgi"))
                            .on_click(cx.listener(|this, _, _, cx| this.select_tool(Tool::Eraser, cx))),
                    )
                    // Color & Stroke Thickness swatch button (popover)
                    .child(
                        h_flex()
                            .id("snip-t-style")
                            .h(px(32.))
                            .px_1p5()
                            .gap_1()
                            .rounded(px(5.))
                            .border_1()
                            .items_center()
                            .cursor_pointer()
                            .tooltip(|_, cx| rf_ui::tooltip::label(t!("Renk ve kalınlık"), cx))
                            .when(self.popover == Some(Popover::Style), |d| d.bg(active_bg).border_color(with_alpha(accent, 0.70)))
                            .when(self.popover != Some(Popover::Style), |d| d.border_color(transparent_black()).hover(|s| s.bg(hover_bg)))
                            .child(
                                div()
                                    .size(px(14.))
                                    .rounded_full()
                                    .bg(rgba_to_hsla(self.color))
                                    .border_1()
                                    .border_color(if self.dark { with_alpha(gpui::white(), 0.45) } else { with_alpha(gpui::black(), 0.35) }),
                            )
                            .child(Icon::new(L::ChevronDown).size(px(10.)).text_color(theme.text_secondary))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_popover(Popover::Style, cx))),
                    )
                    .child(div().w(px(1.)).h(px(20.)).mx_1().bg(divider))
                    // Crop
                    .child(
                        icon_btn("snip-t-crop", L::Crop, !self.ocr_open && self.tool == Tool::Crop, t!("Kırp"))
                            .on_click(cx.listener(|this, _, _, cx| this.select_tool(Tool::Crop, cx))),
                    )
                    // Text Actions (OCR) — Windows 11 ScanEye / FileText toggle
                    .child(
                        icon_btn("snip-t-ocr", L::ScanEye, self.ocr_open, t!("Metin işlemleri"))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_ocr(cx))),
                    )
                    // Eyedropper
                    .child(
                        icon_btn("snip-t-eye", L::Palette, !self.ocr_open && self.tool == Tool::Eyedropper, t!("Renk seçici"))
                            .on_click(cx.listener(|this, _, _, cx| this.select_tool(Tool::Eyedropper, cx))),
                    )
                    .child(div().w(px(1.)).h(px(20.)).mx_1().bg(divider))
                    // Undo & Redo
                    .child(
                        div()
                            .id("snip-t-undo")
                            .size(px(30.))
                            .rounded(px(5.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .opacity(if self.doc.can_undo() { 1.0 } else { 0.35 })
                            .tooltip(|_, cx| rf_ui::tooltip::label(t!("Geri al"), cx))
                            .hover(|s| s.bg(hover_bg))
                            .child(Icon::new(L::Undo2).size(px(14.)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.doc.undo() {
                                    this.rebuild_preview(cx);
                                }
                            })),
                    )
                    .child(
                        div()
                            .id("snip-t-redo")
                            .size(px(30.))
                            .rounded(px(5.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .opacity(if self.doc.can_redo() { 1.0 } else { 0.35 })
                            .tooltip(|_, cx| rf_ui::tooltip::label(t!("Yinele"), cx))
                            .hover(|s| s.bg(hover_bg))
                            .child(Icon::new(L::Redo2).size(px(14.)))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.doc.redo() {
                                    this.rebuild_preview(cx);
                                }
                            })),
                    ),
            )
            // RIGHT CLUSTER: [Edit in Paint] [Pin] [Save] [Copy] [⋯]
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        h_flex()
                            .id("snip-btn-paint")
                            .h(px(30.))
                            .px_2()
                            .gap_1p5()
                            .rounded(px(5.))
                            .items_center()
                            .text_xs()
                            .cursor_pointer()
                            .hover(|s| s.bg(hover_bg))
                            .child(Icon::new(L::Paintbrush).size(px(14.)).text_color(accent))
                            .child(t!("Paint'te düzenle"))
                            .on_click(cx.listener(|this, _, _, cx| this.open_in_external(true, cx))),
                    )
                    .child(
                        icon_btn("snip-btn-pin", L::Pin, false, t!("Sabitle"))
                            .on_click(cx.listener(|this, _, _, cx| this.pin_on_screen(cx))),
                    )
                    .child(
                        icon_btn("snip-btn-save", L::Save, false, t!("Kaydet"))
                            .on_click(cx.listener(|this, _, _, cx| this.save_to_disk(cx))),
                    )
                    .child(
                        icon_btn("snip-btn-copy", L::Copy, false, t!("Kopyala"))
                            .on_click(cx.listener(|this, _, _, cx| this.copy_image(this.inline_mode, cx))),
                    )
                    .child(
                        icon_btn("snip-btn-more", L::Ellipsis, self.popover == Some(Popover::More), t!("Diğer seçenekler"))
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_popover(Popover::More, cx))),
                    ),
            );

        // ── Optional Slim Contextual Sub-Bar (Windows 11 Text Actions / Inline Text Entry / Crop Confirm) ──
        let sub_bar: Option<AnyElement> = if self.ocr_open {
            Some(
                h_flex()
                    .id("snip-ocr-subbar")
                    .h(px(40.))
                    .w_full()
                    .px_3()
                    .bg(bg)
                    .border_b_1()
                    .border_color(border)
                    .justify_center()
                    .items_center()
                    .gap_2()
                    .when(self.ocr_loading, |d| {
                        d.child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .text_xs()
                                .text_color(theme.text_secondary)
                                .child(Icon::new(L::LoaderCircle).size(px(14.)).text_color(accent))
                                .child(t!("Metin okunuyor…")),
                        )
                    })
                    .when(!self.ocr_loading && self.ocr_err.is_some(), |d| {
                        d.child(
                            div()
                                .text_xs()
                                .text_color(theme.text_secondary)
                                .child(self.ocr_err.clone().unwrap_or_default()),
                        )
                    })
                    .when(!self.ocr_loading && self.ocr_text.is_some(), |d| {
                        d
                            // Copy all text
                            .child(
                                h_flex()
                                    .id("snip-ocr-copy-all")
                                    .h(px(28.))
                                    .px_2p5()
                                    .gap_1p5()
                                    .rounded(px(5.))
                                    .items_center()
                                    .text_xs()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(hover_bg))
                                    .child(Icon::new(L::Copy).size(px(13.)))
                                    .child(t!("Tüm metni kopyala"))
                                    .on_click(cx.listener(|this, _, _, cx| this.copy_all_ocr(cx))),
                            )
                            // Copy as table
                            .child(
                                h_flex()
                                    .id("snip-ocr-copy-table")
                                    .h(px(28.))
                                    .px_2p5()
                                    .gap_1p5()
                                    .rounded(px(5.))
                                    .items_center()
                                    .text_xs()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(hover_bg))
                                    .child(Icon::new(L::Grid2x2).size(px(13.)))
                                    .child(t!("Tablo olarak kopyala"))
                                    .on_click(cx.listener(|this, _, _, cx| this.copy_ocr_as_table(cx))),
                            )
                            // Quick redact split button + dropdown chevron (exact Win11 look)
                            .child(
                                h_flex()
                                    .h(px(28.))
                                    .rounded(px(5.))
                                    .bg(hover_bg)
                                    .border_1()
                                    .border_color(border)
                                    .items_center()
                                    .overflow_hidden()
                                    .child(
                                        h_flex()
                                            .id("snip-ocr-quick-redact")
                                            .h_full()
                                            .px_2p5()
                                            .gap_1p5()
                                            .items_center()
                                            .text_xs()
                                            .cursor_pointer()
                                            .hover(|s| s.bg(active_bg))
                                            .child(Icon::new(L::ShieldAlert).size(px(13.)))
                                            .child(t!("Hızlı karart"))
                                            .on_click(cx.listener(|this, _, _, cx| this.quick_redact_ocr(cx))),
                                    )
                                    .child(div().w(px(1.)).h(px(16.)).bg(divider))
                                    .child(
                                        div()
                                            .id("snip-ocr-redact-drop")
                                            .w(px(24.))
                                            .h_full()
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .hover(|s| s.bg(active_bg))
                                            .child(Icon::new(L::ChevronDown).size(px(11.)))
                                            .on_click(cx.listener(|this, _, _, cx| this.toggle_popover(Popover::QuickRedact, cx))),
                                    ),
                            )
                            // If text is selected, show quick Copy Selection + Redact Selection pill
                            .when(self.ocr_sel.is_some(), |d| {
                                d.child(div().w(px(1.)).h(px(16.)).mx_1().bg(divider))
                                    .child(
                                        h_flex()
                                            .id("snip-ocr-copy-sel")
                                            .h(px(28.))
                                            .px_2p5()
                                            .gap_1()
                                            .rounded(px(5.))
                                            .bg(with_alpha(accent, 0.22))
                                            .border_1()
                                            .border_color(with_alpha(accent, 0.65))
                                            .items_center()
                                            .text_xs()
                                            .font_weight(FontWeight::MEDIUM)
                                            .cursor_pointer()
                                            .hover(|s| s.bg(with_alpha(accent, 0.34)))
                                            .child(Icon::new(L::ClipboardCopy).size(px(13.)))
                                            .child(t!("Seçili metni kopyala"))
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                this.copy_selected_ocr(cx);
                                            })),
                                    )
                                    .child(
                                        h_flex()
                                            .id("snip-ocr-redact-sel")
                                            .h(px(28.))
                                            .px_2()
                                            .gap_1()
                                            .rounded(px(5.))
                                            .bg(hover_bg)
                                            .items_center()
                                            .text_xs()
                                            .cursor_pointer()
                                            .hover(|s| s.bg(active_bg))
                                            .child(Icon::new(L::ShieldAlert).size(px(13.)))
                                            .child(t!("Seçimi karart"))
                                            .on_click(cx.listener(|this, _, _, cx| this.redact_selected_ocr(false, cx))),
                                    )
                            })
                    })
                    .into_any_element(),
            )
        } else if let Some(ref entry) = self.text_entry {
            let shown = if entry.buf.is_empty() {
                t!("Yazın ve Enter'a basın…").to_string()
            } else {
                format!("{}|", entry.buf)
            };
            Some(
                h_flex()
                    .h(px(38.))
                    .w_full()
                    .px_4()
                    .bg(bg)
                    .border_b_1()
                    .border_color(border)
                    .justify_between()
                    .items_center()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(Icon::new(L::Type).size(px(14.)).text_color(accent))
                            .child(
                                div()
                                    .text_xs()
                                    .px_1()
                                    .rounded(px(3.))
                                    .when(entry.all_selected && !entry.buf.is_empty(), |d| d.bg(with_alpha(accent, 0.35)))
                                    .child(shown),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(
                                div()
                                    .id("snip-text-ok")
                                    .px_2p5()
                                    .py_1()
                                    .rounded(px(5.))
                                    .bg(with_alpha(accent, 0.28))
                                    .border_1()
                                    .border_color(accent)
                                    .text_xs()
                                    .cursor_pointer()
                                    .child(t!("Ekle"))
                                    .on_click(cx.listener(|this, _, _, cx| this.commit_text_entry(cx))),
                            )
                            .child(
                                div()
                                    .id("snip-text-cancel")
                                    .px_2()
                                    .py_1()
                                    .rounded(px(5.))
                                    .bg(hover_bg)
                                    .text_xs()
                                    .cursor_pointer()
                                    .child(t!("İptal"))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.text_entry = None;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .into_any_element(),
            )
        } else if self.pending_crop.is_some() {
            Some(
                h_flex()
                    .h(px(38.))
                    .w_full()
                    .px_4()
                    .bg(bg)
                    .border_b_1()
                    .border_color(border)
                    .justify_center()
                    .items_center()
                    .gap_3()
                    .child(div().text_xs().child(t!("Seçili alanı kırpmak için onaylayın")))
                    .child(
                        div()
                            .id("snip-crop-apply")
                            .px_2p5()
                            .py_1()
                            .rounded(px(5.))
                            .bg(with_alpha(accent, 0.30))
                            .border_1()
                            .border_color(accent)
                            .text_xs()
                            .cursor_pointer()
                            .child(t!("Kırpmayı uygula"))
                            .on_click(cx.listener(|this, _, _, cx| this.apply_pending_crop(cx))),
                    )
                    .child(
                        div()
                            .id("snip-crop-cancel")
                            .px_2()
                            .py_1()
                            .rounded(px(5.))
                            .bg(hover_bg)
                            .text_xs()
                            .cursor_pointer()
                            .child(t!("İptal"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.pending_crop = None;
                                cx.notify();
                            })),
                    )
                    .into_any_element(),
            )
        } else {
            None
        };

        // ── Interactive Screenshot Canvas ──
        let displayed_image = if self.ocr_open {
            self.ocr_backdrop_img.clone().or_else(|| self.preview_img.clone())
        } else {
            self.preview_img.clone()
        };

        let bounds_probe = self.canvas_bounds.clone();
        let wheel_view = cx.entity().downgrade();
        let canvas_cursor = if matches!(self.drag, Some(DragAction::Pan { .. })) {
            CursorStyle::ClosedHand
        } else if self.space_down || (!self.ocr_open && self.tool == Tool::Pan) {
            CursorStyle::OpenHand
        } else if self.ocr_open {
            if self.ocr_hover_text || matches!(self.drag, Some(DragAction::OcrSelect { .. })) {
                CursorStyle::IBeam
            } else {
                CursorStyle::Arrow
            }
        } else if self.tool == Tool::Text {
            CursorStyle::IBeam
        } else {
            CursorStyle::Crosshair
        };

        let mut canvas_el = div()
            .id("snip-editor-canvas")
            .relative()
            .flex_1()
            .w_full()
            .bg(canvas_bg)
            .overflow_hidden()
            .cursor(canvas_cursor)
            .child(
                canvas(
                    move |b, _, _| {
                        bounds_probe.set(b);
                        b
                    },
                    move |bounds, _, window, _| {
                        let view = wheel_view.clone();
                        // Register capture-phase wheel listener directly on the window so scrolling
                        // anywhere over the canvas (even over child img/highlights) zooms reliably!
                        window.on_mouse_event(move |ev: &ScrollEvent, phase, _, cx| {
                            if phase != DispatchPhase::Capture || !bounds.contains(&ev.position) {
                                return;
                            }
                            let handled = view
                                .update(cx, |this, cx| {
                                    if this.popover.is_some() || this.ocr_ctx_menu.is_some() {
                                        return false;
                                    }
                                    this.zoom_wheel(ev, cx);
                                    true
                                })
                                .unwrap_or(false);
                            if handled {
                                cx.stop_propagation();
                            }
                        });
                    },
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .when_some(displayed_image, |d, image| {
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
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    this.on_canvas_down(ev.position, MouseButton::Left, ev.click_count, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    this.on_canvas_down(ev.position, MouseButton::Right, ev.click_count, cx);
                }),
            )
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus, cx);
                    this.on_canvas_down(ev.position, MouseButton::Middle, ev.click_count, cx);
                }),
            )
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| this.on_canvas_move(ev.position, cx)))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| this.on_canvas_up(cx)))
            .on_mouse_up(MouseButton::Middle, cx.listener(|this, _, _, cx| this.on_canvas_up(cx)))
            .on_mouse_up(MouseButton::Right, cx.listener(|this, _, _, cx| this.on_canvas_up(cx)))
            .on_mouse_up_out(MouseButton::Left, cx.listener(|this, _, _, cx| this.on_canvas_up(cx)))
            .on_mouse_up_out(MouseButton::Middle, cx.listener(|this, _, _, cx| this.on_canvas_up(cx)))
            .on_mouse_up_out(MouseButton::Right, cx.listener(|this, _, _, cx| this.on_canvas_up(cx)));

        // Smooth continuous OCR text selection highlight ONLY for the currently selected span
        // (Zero idle word boxes / borders drawn over text!)
        for (sx, sy, sw, sh) in ocr_sel_rects {
            canvas_el = canvas_el.child(
                div()
                    .absolute()
                    .left(px(ox + (sx / iw) * disp_w))
                    .top(px(oy + (sy / ih) * disp_h))
                    .w(px(((sw / iw) * disp_w).max(4.0)))
                    .h(px(((sh / ih) * disp_h).max(4.0)))
                    .rounded(px(3.))
                    .bg(with_alpha(accent, 0.36)),
            );
        }

        // Inline live text-placement caret indicator on the image
        if let Some(ref entry) = self.text_entry {
            let lx = ox + (entry.x / iw) * disp_w;
            let ly = oy + (entry.y / ih) * disp_h;
            let preview_txt = if entry.buf.is_empty() { "|".to_string() } else { format!("{}|", entry.buf) };
            canvas_el = canvas_el.child(
                div()
                    .absolute()
                    .left(px(lx))
                    .top(px(ly))
                    .px_1p5()
                    .py_0p5()
                    .rounded(px(4.))
                    .bg(if entry.all_selected && !entry.buf.is_empty() {
                        with_alpha(accent, 0.42)
                    } else {
                        with_alpha(gpui::black(), 0.55)
                    })
                    .border_1()
                    .border_color(accent)
                    .text_color(rgba_to_hsla(self.color))
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(preview_txt),
            );
        }

        // Pending / active crop outline
        if let Some((cx0, cy0, cw, ch)) = live_crop_box {
            canvas_el = canvas_el.child(
                div()
                    .absolute()
                    .left(px(ox + (cx0 / iw) * disp_w))
                    .top(px(oy + (cy0 / ih) * disp_h))
                    .w(px((cw / iw) * disp_w))
                    .h(px((ch / ih) * disp_h))
                    .border_2()
                    .border_color(accent)
                    .bg(with_alpha(accent, 0.10)),
            );
        }

        // Eyedropper live HUD badge
        if let Some((c_rgb, ex, ey)) = self.eyedrop {
            let hex = rgb_to_hex(c_rgb);
            canvas_el = canvas_el.child(
                h_flex()
                    .absolute()
                    .left(px(14.))
                    .bottom(px(14.))
                    .px_2p5()
                    .py_1()
                    .gap_2()
                    .rounded(px(7.))
                    .bg(with_alpha(gpui::black(), 0.84))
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

        // Right-click OCR Context Menu (Copy selected, Redact selected, Blur selected, Copy all, Select all)
        if let Some((mx, my)) = self.ocr_ctx_menu {
            let menu_w = 210.0f32;
            let menu_x = mx.clamp(8.0, (canvas_w - menu_w - 8.0).max(8.0));
            let menu_y = my.clamp(8.0, (canvas_h - 190.0).max(8.0));
            let has_sel = self.ocr_sel.is_some();
            canvas_el = canvas_el.child(
                div()
                    .id("snip-ocr-ctx-menu")
                    .absolute()
                    .left(px(menu_x))
                    .top(px(menu_y))
                    .w(px(menu_w))
                    .p_1()
                    .rounded(px(8.))
                    .bg(card_bg)
                    .border_1()
                    .border_color(border)
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .when(has_sel, |m| {
                        m.child(
                            h_flex()
                                .id("ctx-copy-sel")
                                .h(px(30.))
                                .px_2()
                                .gap_2()
                                .rounded(px(5.))
                                .items_center()
                                .text_xs()
                                .cursor_pointer()
                                .hover(|s| s.bg(hover_bg))
                                .child(Icon::new(L::Copy).size(px(13.)))
                                .child(t!("Seçili metni kopyala"))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.copy_selected_ocr(cx);
                                })),
                        )
                        .child(
                            h_flex()
                                .id("ctx-redact-sel")
                                .h(px(30.))
                                .px_2()
                                .gap_2()
                                .rounded(px(5.))
                                .items_center()
                                .text_xs()
                                .cursor_pointer()
                                .hover(|s| s.bg(hover_bg))
                                .child(Icon::new(L::ShieldAlert).size(px(13.)))
                                .child(t!("Seçimi karart"))
                                .on_click(cx.listener(|this, _, _, cx| this.redact_selected_ocr(false, cx))),
                        )
                        .child(
                            h_flex()
                                .id("ctx-blur-sel")
                                .h(px(30.))
                                .px_2()
                                .gap_2()
                                .rounded(px(5.))
                                .items_center()
                                .text_xs()
                                .cursor_pointer()
                                .hover(|s| s.bg(hover_bg))
                                .child(Icon::new(L::EyeOff).size(px(13.)))
                                .child(t!("Seçimi bulanıklaştır"))
                                .on_click(cx.listener(|this, _, _, cx| this.redact_selected_ocr(true, cx))),
                        )
                        .child(div().h(px(1.)).my_0p5().bg(divider))
                    })
                    .child(
                        h_flex()
                            .id("ctx-copy-all")
                            .h(px(30.))
                            .px_2()
                            .gap_2()
                            .rounded(px(5.))
                            .items_center()
                            .text_xs()
                            .cursor_pointer()
                            .hover(|s| s.bg(hover_bg))
                            .child(Icon::new(L::ClipboardCopy).size(px(13.)))
                            .child(t!("Tüm metni kopyala"))
                            .on_click(cx.listener(|this, _, _, cx| this.copy_all_ocr(cx))),
                    )
                    .child(
                        h_flex()
                            .id("ctx-select-all")
                            .h(px(30.))
                            .px_2()
                            .gap_2()
                            .rounded(px(5.))
                            .items_center()
                            .text_xs()
                            .cursor_pointer()
                            .hover(|s| s.bg(hover_bg))
                            .child(Icon::new(L::ScanEye).size(px(13.)))
                            .child(t!("Tümünü seç"))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(ref ocr) = this.ocr_text {
                                    this.ocr_sel = ocr.bounds();
                                }
                                this.ocr_ctx_menu = None;
                                cx.notify();
                            })),
                    ),
            );
        }

        // ── Bottom Status & Zoom Bar (Windows 11 Snipping Tool style) ──
        let bottom_bar = h_flex()
            .id("snip-status-bar")
            .h(px(30.))
            .w_full()
            .px_3()
            .bg(bar_bg)
            .border_t_1()
            .border_color(border)
            .justify_between()
            .items_center()
            .text_xs()
            .text_color(theme.text_secondary)
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(format!("{} × {} px", self.rendered.width, self.rendered.height))
                    .when_some(self.status_msg.clone(), |d, msg| {
                        d.child(
                            div()
                                .px_2()
                                .py_0p5()
                                .rounded(px(4.))
                                .bg(with_alpha(accent, 0.22))
                                .text_color(theme.text)
                                .child(msg),
                        )
                    }),
            )
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .child(
                        div()
                            .id("snip-zoom-out")
                            .size(px(22.))
                            .rounded(px(4.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .tooltip(|_, cx| rf_ui::tooltip::label(t!("Uzaklaştır"), cx))
                            .hover(|s| s.bg(hover_bg))
                            .child(Icon::new(L::ZoomOut).size(px(13.)))
                            .on_click(cx.listener(|this, _, _, cx| this.zoom_step(1.0 / 1.18, None, cx))),
                    )
                    .child(
                        div()
                            .id("snip-zoom-100")
                            .px_1p5()
                            .h(px(22.))
                            .rounded(px(4.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(|s| s.bg(hover_bg))
                            .child(format!("{zoom_pct}%"))
                            .on_click(cx.listener(|this, _, _, cx| this.set_zoom_explicit(1.0, None, cx))),
                    )
                    .child(
                        div()
                            .id("snip-zoom-in")
                            .size(px(22.))
                            .rounded(px(4.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .tooltip(|_, cx| rf_ui::tooltip::label(t!("Yakınlaştır"), cx))
                            .hover(|s| s.bg(hover_bg))
                            .child(Icon::new(L::ZoomIn).size(px(13.)))
                            .on_click(cx.listener(|this, _, _, cx| this.zoom_step(1.18, None, cx))),
                    )
                    .child(
                        div()
                            .id("snip-zoom-fit")
                            .px_1p5()
                            .h(px(22.))
                            .rounded(px(4.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .when(self.zoom_fit, |d| d.bg(active_bg).text_color(theme.text))
                            .when(!self.zoom_fit, |d| d.hover(|s| s.bg(hover_bg)))
                            .child(t!("Sığdır"))
                            .on_click(cx.listener(|this, _, _, cx| this.zoom_to_fit(cx))),
                    ),
            );

        // ── Floating Toolbar Popovers (Mode / Delay / Shapes / Privacy / Color+Size / Quick Redact / More) ──
        let popover_el: Option<AnyElement> = self.popover.map(|pop| {
            let menu_row = |id: &'static str, icon: L, label: &'static str, selected: bool| {
                h_flex()
                    .id(id)
                    .h(px(30.))
                    .px_2p5()
                    .gap_2()
                    .rounded(px(5.))
                    .items_center()
                    .justify_between()
                    .text_xs()
                    .cursor_pointer()
                    .when(selected, |d| d.bg(active_bg))
                    .when(!selected, |d| d.hover(|s| s.bg(hover_bg)))
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(Icon::new(icon).size(px(14.)).text_color(if selected { accent } else { theme.text }))
                            .child(label),
                    )
                    .when(selected, |d| d.child(Icon::new(L::Check).size(px(12.)).text_color(accent)))
            };

            let card = |left_px: f32, top_px: f32, w_px: f32| {
                div()
                    .id("snip-popover")
                    .absolute()
                    .left(px(left_px))
                    .top(px(top_px))
                    .w(px(w_px))
                    .p_1p5()
                    .rounded(px(8.))
                    .bg(card_bg)
                    .border_1()
                    .border_color(border)
                    .shadow_lg()
                    .flex()
                    .flex_col()
                    .gap_0p5()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            };

            let vp_w = f32::from(vp.width).max(720.0);
            match pop {
                Popover::Mode => card(134.0, 82.0, 180.0)
                    .child(
                        menu_row("pm-region", L::Square, t!("Bölge"), self.capture_mode == CaptureMode::Region)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.capture_mode = CaptureMode::Region;
                                this.capture_record = false;
                                this.popover = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        menu_row("pm-window", L::AppWindow, t!("Pencere"), self.capture_mode == CaptureMode::Window)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.capture_mode = CaptureMode::Window;
                                this.capture_record = false;
                                this.popover = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        menu_row("pm-screen", L::Monitor, t!("Tam ekran"), self.capture_mode == CaptureMode::Screen)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.capture_mode = CaptureMode::Screen;
                                this.capture_record = false;
                                this.popover = None;
                                cx.notify();
                            })),
                    )
                    .child(
                        menu_row("pm-free", L::PenTool, t!("Serbest biçim"), self.capture_mode == CaptureMode::Freeform)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.capture_mode = CaptureMode::Freeform;
                                this.capture_record = false;
                                this.popover = None;
                                cx.notify();
                            })),
                    )
                    .into_any_element(),

                Popover::Delay => card(182.0, 82.0, 172.0)
                    .child(
                        menu_row("pd-0", L::Timer, t!("Gecikme yok"), self.capture_delay == 0).on_click(cx.listener(|this, _, _, cx| {
                            this.capture_delay = 0;
                            this.popover = None;
                            cx.notify();
                        })),
                    )
                    .child(
                        menu_row("pd-3", L::Timer, t!("3 saniye gecikme"), self.capture_delay == 3).on_click(cx.listener(|this, _, _, cx| {
                            this.capture_delay = 3;
                            this.popover = None;
                            cx.notify();
                        })),
                    )
                    .child(
                        menu_row("pd-5", L::Timer, t!("5 saniye gecikme"), self.capture_delay == 5).on_click(cx.listener(|this, _, _, cx| {
                            this.capture_delay = 5;
                            this.popover = None;
                            cx.notify();
                        })),
                    )
                    .child(
                        menu_row("pd-10", L::Timer, t!("10 saniye gecikme"), self.capture_delay == 10).on_click(cx.listener(|this, _, _, cx| {
                            this.capture_delay = 10;
                            this.popover = None;
                            cx.notify();
                        })),
                    )
                    .into_any_element(),

                Popover::Shapes => card((vp_w * 0.5 - 150.0).max(160.0), 82.0, 170.0)
                    .child(
                        menu_row("ps-arrow", L::ArrowUpRight, t!("Ok"), self.tool == Tool::Arrow)
                            .on_click(cx.listener(|this, _, _, cx| this.select_tool(Tool::Arrow, cx))),
                    )
                    .child(
                        menu_row("ps-line", L::Minus, t!("Çizgi"), self.tool == Tool::Line)
                            .on_click(cx.listener(|this, _, _, cx| this.select_tool(Tool::Line, cx))),
                    )
                    .child(
                        menu_row("ps-rect", L::Square, t!("Dikdörtgen"), self.tool == Tool::Rect)
                            .on_click(cx.listener(|this, _, _, cx| this.select_tool(Tool::Rect, cx))),
                    )
                    .child(
                        menu_row("ps-ellipse", L::Disc3, t!("Daire"), self.tool == Tool::Ellipse)
                            .on_click(cx.listener(|this, _, _, cx| this.select_tool(Tool::Ellipse, cx))),
                    )
                    .into_any_element(),

                Popover::Privacy => card((vp_w * 0.5 - 80.0).max(200.0), 82.0, 180.0)
                    .child(
                        menu_row("pp-blur", L::EyeOff, t!("Bulanıklaştır"), self.tool == Tool::Blur)
                            .on_click(cx.listener(|this, _, _, cx| this.select_tool(Tool::Blur, cx))),
                    )
                    .child(
                        menu_row("pp-redact", L::ShieldAlert, t!("Karart"), self.tool == Tool::Redact)
                            .on_click(cx.listener(|this, _, _, cx| this.select_tool(Tool::Redact, cx))),
                    )
                    .into_any_element(),

                Popover::Style => card((vp_w * 0.5 - 40.0).max(220.0), 82.0, 232.0)
                    .p_2p5()
                    .gap_2()
                    .child(div().text_xs().text_color(theme.text_secondary).child(t!("Renk ve kalınlık")))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .flex_wrap()
                            .children(PALETTE.into_iter().enumerate().map(|(i, c)| {
                                let active = self.color == c;
                                div()
                                    .id(("pop-col", i))
                                    .size(px(22.))
                                    .rounded_full()
                                    .bg(rgba_to_hsla(c))
                                    .border_2()
                                    .border_color(if active { accent } else { border })
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.color = c;
                                        cx.notify();
                                    }))
                            })),
                    )
                    .child(div().h(px(1.)).bg(divider))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .justify_between()
                            .children([(2.0f32, "XS"), (3.5, "S"), (5.0, "M"), (8.0, "L"), (12.0, "XL")].into_iter().enumerate().map(|(i, (sw, lbl))| {
                                let active = (self.stroke_w - sw).abs() < 0.7;
                                div()
                                    .id(("pop-sw", i))
                                    .flex_1()
                                    .h(px(26.))
                                    .rounded(px(5.))
                                    .border_1()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_xs()
                                    .cursor_pointer()
                                    .when(active, |d| d.bg(with_alpha(accent, 0.28)).border_color(accent).font_weight(FontWeight::SEMIBOLD))
                                    .when(!active, |d| d.border_color(border).hover(|s| s.bg(hover_bg)))
                                    .child(lbl)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.stroke_w = sw;
                                        cx.notify();
                                    }))
                            })),
                    )
                    .into_any_element(),

                Popover::QuickRedact => card((vp_w * 0.5 + 30.0).min(vp_w - 220.0), 120.0, 206.0)
                    .child(
                        menu_row("qr-emails", L::AtSign, t!("E-posta adresleri"), self.redact_emails).on_click(cx.listener(|this, _, _, cx| {
                            this.redact_emails = !this.redact_emails;
                            cx.notify();
                        })),
                    )
                    .child(
                        menu_row("qr-phones", L::Hash, t!("Telefon numaraları"), self.redact_phones).on_click(cx.listener(|this, _, _, cx| {
                            this.redact_phones = !this.redact_phones;
                            cx.notify();
                        })),
                    )
                    .child(div().h(px(1.)).my_0p5().bg(divider))
                    .child(
                        menu_row("qr-run", L::ShieldAlert, t!("Hızlı karart"), false)
                            .on_click(cx.listener(|this, _, _, cx| this.quick_redact_ocr(cx))),
                    )
                    .into_any_element(),

                Popover::More => card((vp_w - 216.0).max(16.0), 82.0, 204.0)
                    .child(
                        menu_row("pmore-default", L::ExternalLink, t!("Varsayılan uygulamada aç"), false)
                            .on_click(cx.listener(|this, _, _, cx| this.open_in_external(false, cx))),
                    )
                    .child(
                        menu_row("pmore-paint", L::Paintbrush, t!("Paint'te düzenle"), false)
                            .on_click(cx.listener(|this, _, _, cx| this.open_in_external(true, cx))),
                    )
                    .child(
                        menu_row("pmore-pin", L::Pin, t!("Sabitle"), false)
                            .on_click(cx.listener(|this, _, _, cx| this.pin_on_screen(cx))),
                    )
                    .child(div().h(px(1.)).my_0p5().bg(divider))
                    .child(
                        menu_row("pmore-save", L::Save, t!("Kaydet"), false)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.popover = None;
                                this.save_to_disk(cx);
                            })),
                    )
                    .into_any_element(),
            }
        });

        div()
            .id("snip-editor-root")
            .relative()
            .font_family(super::ui_font(cx))
            .size_full()
            .bg(bg)
            .text_color(theme.text)
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                let ctrl = ev.keystroke.modifiers.control;
                let shift = ev.keystroke.modifiers.shift;
                let alt = ev.keystroke.modifiers.alt;
                let key = ev.keystroke.key.as_str();

                if let Some(ref mut entry) = this.text_entry {
                    match key {
                        "enter" => {
                            this.commit_text_entry(cx);
                            cx.stop_propagation();
                            return;
                        }
                        "escape" => {
                            this.text_entry = None;
                            cx.notify();
                            cx.stop_propagation();
                            return;
                        }
                        "z" if ctrl && shift => {
                            if entry.redo() {
                                cx.notify();
                            }
                            cx.stop_propagation();
                            return;
                        }
                        "z" if ctrl => {
                            if entry.undo() {
                                cx.notify();
                            } else {
                                // Empty/initial text box: cancel it and undo the previous annotation
                                this.text_entry = None;
                                if this.doc.undo() {
                                    this.rebuild_preview(cx);
                                } else {
                                    cx.notify();
                                }
                            }
                            cx.stop_propagation();
                            return;
                        }
                        "y" if ctrl => {
                            if entry.redo() {
                                cx.notify();
                            }
                            cx.stop_propagation();
                            return;
                        }
                        "a" if ctrl => {
                            if !entry.buf.is_empty() {
                                entry.all_selected = true;
                                cx.notify();
                            }
                            cx.stop_propagation();
                            return;
                        }
                        "c" if ctrl => {
                            if !entry.buf.is_empty() {
                                cx.write_to_clipboard(ClipboardItem::new_string(entry.buf.clone()));
                            }
                            cx.stop_propagation();
                            return;
                        }
                        "x" if ctrl => {
                            if !entry.buf.is_empty() {
                                cx.write_to_clipboard(ClipboardItem::new_string(entry.buf.clone()));
                                entry.push_undo();
                                entry.buf.clear();
                                entry.all_selected = false;
                                cx.notify();
                            }
                            cx.stop_propagation();
                            return;
                        }
                        "v" if ctrl => {
                            if let Some(pasted) = cx.read_from_clipboard().and_then(|c| c.text()) {
                                let clean = pasted.replace(['\r', '\n'], " ");
                                entry.insert_str(&clean);
                                cx.notify();
                            }
                            cx.stop_propagation();
                            return;
                        }
                        "backspace" => {
                            entry.backspace(ctrl);
                            cx.notify();
                            cx.stop_propagation();
                            return;
                        }
                        "delete" => {
                            if entry.all_selected && !entry.buf.is_empty() {
                                entry.push_undo();
                                entry.buf.clear();
                                entry.all_selected = false;
                                cx.notify();
                            }
                            cx.stop_propagation();
                            return;
                        }
                        "space" => {
                            entry.insert_str(" ");
                            cx.notify();
                            cx.stop_propagation();
                            return;
                        }
                        _ => {
                            if !ctrl && !alt {
                                if let Some(ref ch) = ev.keystroke.key_char {
                                    entry.insert_str(ch);
                                    cx.notify();
                                    cx.stop_propagation();
                                    return;
                                }
                            }
                        }
                    }
                    return;
                }

                match key {
                    "space" => {
                        this.space_down = true;
                        cx.notify();
                    }
                    "escape" => {
                        if this.popover.is_some() || this.ocr_ctx_menu.is_some() {
                            this.popover = None;
                            this.ocr_ctx_menu = None;
                            cx.notify();
                        } else if this.ocr_sel.is_some() {
                            this.ocr_sel = None;
                            cx.notify();
                        } else if this.pending_crop.is_some() {
                            this.pending_crop = None;
                            cx.notify();
                        } else {
                            cx.defer(close);
                        }
                    }
                    "a" if ctrl && this.ocr_open => {
                        if let Some(ref ocr) = this.ocr_text {
                            this.ocr_sel = ocr.bounds();
                            cx.notify();
                        }
                    }
                    "c" if ctrl => {
                        if this.ocr_open {
                            if !this.copy_selected_ocr(cx) {
                                this.copy_all_ocr(cx);
                            }
                        } else {
                            this.copy_image(this.inline_mode, cx);
                        }
                    }
                    "enter" if this.inline_mode && !this.ocr_open => this.copy_image(true, cx),
                    "s" if ctrl => this.save_to_disk(cx),
                    "n" if ctrl => this.start_new_capture(cx),
                    "z" if ctrl && shift => {
                        if this.doc.redo() {
                            this.rebuild_preview(cx);
                        }
                    }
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
                    "=" | "+" if ctrl => this.zoom_step(1.18, None, cx),
                    "-" if ctrl => this.zoom_step(1.0 / 1.18, None, cx),
                    "0" if ctrl => this.zoom_to_fit(cx),
                    "h" if !ctrl && !alt => this.select_tool(Tool::Pan, cx),
                    _ => {}
                }
            }))
            .on_key_up(cx.listener(|this, ev: &KeyUpEvent, _, cx| {
                if ev.keystroke.key == "space" {
                    this.space_down = false;
                    cx.notify();
                }
            }))
            .flex()
            .flex_col()
            .child(title_bar)
            .child(command_bar)
            .when_some(sub_bar, |d, bar| d.child(bar))
            .child(canvas_el)
            .child(bottom_bar)
            .when_some(popover_el, |d, pop| d.child(pop))
    }
}

#[cfg(test)]
mod tests {
    // Explicit imports: `use super::*` brings in `gpui::test` which shadows `#[test]`.
    use super::{OcrText, TextEntryState, ocr_line_rects, ocr_selection_line_rects};
    use rf_win::ocr::Word;

    fn w(text: &str, x: f32, y: f32, width: f32, h: f32) -> Word {
        Word { text: text.into(), x, y, w: width, h }
    }

    #[test]
    fn ocr_line_and_selection_rects_merge_contiguous_words_cleanly() {
        let ocr = OcrText {
            lines: vec![
                vec![w("Hello", 10.0, 20.0, 40.0, 14.0), w("world", 56.0, 20.0, 44.0, 14.0)],
                vec![w("Second", 10.0, 44.0, 50.0, 14.0), w("line", 66.0, 44.0, 30.0, 14.0)],
            ],
            spaced: true,
        };
        let lines = ocr_line_rects(&ocr);
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], (10.0, 20.0, 90.0, 14.0));
        // Selection spanning from "world" (0,1) to "Second" (1,0) yields 2 merged line rects
        let sel = ocr_selection_line_rects(&ocr, (0, 1), (1, 0));
        assert_eq!(sel.len(), 2);
        assert!(sel[0].0 < 56.0 && sel[0].2 > 44.0);
        assert!(sel[1].0 < 10.0 && sel[1].2 > 50.0);
        // Reversed drag direction gives identical merged rects
        assert_eq!(sel, ocr_selection_line_rects(&ocr, (1, 0), (0, 1)));
    }

    #[test]
    fn text_entry_supports_undo_redo_ctrl_backspace_and_select_all() {
        let mut t = TextEntryState::new(10.0, 20.0);
        t.insert_str("Hello ");
        t.insert_str("world");
        assert_eq!(t.buf, "Hello world");
        // Ctrl+Backspace deletes whole word "world"
        t.backspace(true);
        assert_eq!(t.buf, "Hello ");
        // Ctrl+Z restores "Hello world"
        assert!(t.undo());
        assert_eq!(t.buf, "Hello world");
        // Ctrl+Y reapplies word deletion
        assert!(t.redo());
        assert_eq!(t.buf, "Hello ");
        // Ctrl+A + typing replaces all
        t.all_selected = true;
        t.insert_str("Replaced");
        assert_eq!(t.buf, "Replaced");
        assert!(!t.all_selected);
    }
}
