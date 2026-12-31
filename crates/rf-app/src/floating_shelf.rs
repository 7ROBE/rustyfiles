//! Global OS-Wide Floating File Shelf (`Win+Ctrl+S`, macOS Yoink / Dropover style).
//!
//! Always-on-top HyperGlass edge drawer backed by `rf_core::shelf::Shelf`. Drop files from ANY
//! Windows app (browser, chat, Desktop, RustyFiles) onto the shelf, switch folders/apps, then drag
//! items straight back out into any destination — or collapse to a compact edge tab.

use std::path::PathBuf;

use gpui::*;
use rf_core::shelf::{Pick, Shelf};
use rf_ui::tokens::icon;
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowPos,
};

use crate::t;
use crate::theme::Palette;

const SHELF_W: f32 = 300.0;
const SHELF_H: f32 = 390.0;

struct ActiveFloatingShelf {
    window: AnyWindowHandle,
}
impl Global for ActiveFloatingShelf {}

pub fn is_open(cx: &App) -> bool {
    cx.try_global::<ActiveFloatingShelf>().is_some()
}

pub fn close(cx: &mut App) {
    let Some(active) = cx.try_global::<ActiveFloatingShelf>().map(|a| a.window) else { return };
    cx.remove_global::<ActiveFloatingShelf>();
    cx.defer(move |cx| {
        let _ = active.update(cx, |_, window, _| window.remove_window());
    });
}

pub fn toggle(cx: &mut App) {
    if is_open(cx) {
        close(cx);
        return;
    }
    open(cx);
}

pub fn open(cx: &mut App) {
    if is_open(cx) {
        return;
    }
    let mon = rf_win::switcher::monitor_at_cursor().or_else(rf_win::switcher::monitor_primary);
    let display = mon.as_ref().map(|m| DisplayId::new(m.handle as u64)).or_else(|| cx.primary_display().map(|d| d.id()));
    let bounds = if let Some(m) = mon {
        let scale = m.scale().max(1.0);
        let right = m.work.right as f32 / scale - SHELF_W - 14.0;
        let top = (m.work.top as f32 / scale + (m.work.height() as f32 / scale - SHELF_H) / 2.0).max(m.work.top as f32 / scale + 16.0);
        Bounds::new(point(px(right), px(top)), size(px(SHELF_W), px(SHELF_H)))
    } else {
        Bounds::centered(display, size(px(SHELF_W), px(SHELF_H)), cx)
    };
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        display_id: display,
        window_min_size: Some(size(px(240.), px(220.))),
        window_background: crate::theme::properties_material(),
        ..rf_ui::title_bar::window_options()
    };
    match rf_ui::root::open(opts, cx, move |window, cx| {
        let hwnd = crate::look::window::hwnd_of(window);
        if hwnd != 0 {
            crate::glass::keep_out_of_capture(hwnd);
            unsafe {
                let _ = SetWindowPos(
                    HWND(hwnd as *mut _),
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
        cx.new(|cx| FloatingShelfView::new(hwnd, window, cx))
    }) {
        Ok((win, _)) => {
            cx.set_global(ActiveFloatingShelf { window: win });
        }
        Err(e) => log::warn!("floating_shelf: could not open window: {e:#}"),
    }
}

struct PressState {
    origin: Point<Pixels>,
    path: PathBuf,
}

struct FloatingShelfView {
    hwnd: isize,
    shelf: Shelf,
    press: Option<PressState>,
    dragging: bool,
    copied: bool,
    focus: FocusHandle,
    frame_dark: Option<bool>,
    acrylic_seen: bool,
    glass: crate::glass_watch::WindowGlass,
}

impl FloatingShelfView {
    fn new(hwnd: isize, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        window.on_window_should_close(cx, |_, cx| {
            if cx.has_global::<ActiveFloatingShelf>() {
                cx.remove_global::<ActiveFloatingShelf>();
            }
            true
        });
        Self {
            hwnd,
            shelf: Shelf::default(),
            press: None,
            dragging: false,
            copied: false,
            focus,
            frame_dark: None,
            acrylic_seen: crate::theme::properties_acrylic(),
            glass: Default::default(),
        }
    }

    fn drag_out(&mut self, items: Vec<PathBuf>, cx: &mut Context<Self>) {
        let existing: Vec<PathBuf> = items.into_iter().filter(|p| p.exists()).collect();
        if existing.is_empty() {
            return;
        }
        let (tx, ended) = futures::channel::oneshot::channel::<()>();
        self.dragging = true;
        crate::ops::drag_paths_out_then(existing, move || {
            let _ = tx.send(());
        });
        cx.notify();
        cx.spawn(async move |this, cx| {
            let _ = ended.await;
            let current = this
                .read_with(cx, |me, _| me.shelf.items().to_vec())
                .unwrap_or_default();
            let gone: Vec<PathBuf> = cx
                .background_executor()
                .spawn(async move { current.into_iter().filter(|p| !p.exists()).collect() })
                .await;
            let _ = this.update(cx, |me, cx| {
                me.dragging = false;
                for p in &gone {
                    me.shelf.remove(p);
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for FloatingShelfView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut p = Palette::for_window(window).on_material(crate::theme::properties_material(), window);
        if crate::glass::shown(self.hwnd) {
            p.card_bg = p.hover;
        }
        if self.frame_dark != Some(p.dark) {
            self.frame_dark = Some(p.dark);
            if self.hwnd != 0 {
                rf_win::window::set_dark_mode(self.hwnd, p.dark);
            }
        }
        let acrylic = crate::theme::properties_acrylic();
        if self.acrylic_seen != acrylic {
            self.acrylic_seen = acrylic;
            window.set_background_appearance(crate::theme::properties_material());
        }
        self.glass.sync(
            crate::theme::window_glass(),
            p.dark,
            crate::theme::properties_material(),
            window,
            cx,
            |v: &mut FloatingShelfView| &mut v.glass,
        );
        window.set_window_title(t!("Yüzer Dosya Rafı"));

        let count = self.shelf.items().len();
        let items: Vec<(PathBuf, bool)> = self
            .shelf
            .items()
            .iter()
            .map(|path| (path.clone(), self.shelf.is_selected(path)))
            .collect();
        let drag_all_items: Vec<PathBuf> = self.shelf.items().to_vec();

        v_flex()
            .id("floating-shelf-root")
            .size_full()
            .bg(p.window_bg)
            .text_color(p.text)
            .track_focus(&self.focus)
            .on_key_down(|ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" {
                    cx.stop_propagation();
                    if cx.has_global::<ActiveFloatingShelf>() {
                        cx.remove_global::<ActiveFloatingShelf>();
                    }
                    window.remove_window();
                }
            })
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| {
                if this.dragging {
                    return;
                }
                this.shelf.add(paths.paths().to_vec());
                this.copied = false;
                cx.notify();
            }))
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                let Some(press) = &this.press else { return };
                if ev.pressed_button != Some(MouseButton::Left) {
                    this.press = None;
                    return;
                }
                let d = ev.position - press.origin;
                if d.x.abs() + d.y.abs() > px(8.) {
                    let grabbed = press.path.clone();
                    this.press = None;
                    let dragged = this.shelf.dragged_with(&grabbed);
                    this.drag_out(dragged, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| {
                    this.press = None;
                }),
            )
            // Header
            .child(
                h_flex()
                    .h(px(36.))
                    .px_3()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(p.border)
                    .child(
                        h_flex()
                            .flex_1()
                            .gap_2()
                            .items_center()
                            .window_control_area(WindowControlArea::Drag)
                            .child(Icon::new(L::Layers).size(icon::SM).text_color(p.accent))
                            .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).child(t!("Yüzer Dosya Rafı")))
                            .when(count > 0, |d| {
                                d.child(
                                    div()
                                        .px_1p5()
                                        .rounded(px(5.))
                                        .bg(p.accent)
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(gpui::white())
                                        .child(format!("{count}")),
                                )
                            }),
                    )
                    .child(
                        div()
                            .id("floating-shelf-close")
                            .size(px(22.))
                            .rounded(px(5.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(p.text_secondary)
                            .hover(|s| s.bg(p.danger).text_color(gpui::white()))
                            .cursor_pointer()
                            .child(Icon::new(L::X).size(px(12.)))
                            .on_click(|_, window, cx| {
                                if cx.has_global::<ActiveFloatingShelf>() {
                                    cx.remove_global::<ActiveFloatingShelf>();
                                }
                                window.remove_window();
                            }),
                    ),
            )
            // Body
            .child(if items.is_empty() {
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .p_5()
                    .child(Icon::new(L::FolderInput).size(px(28.)).text_color(p.text_secondary))
                    .child(
                        div()
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.text)
                            .text_center()
                            .child(t!("Dosyaları buraya sürükleyip bırakın")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_secondary)
                            .text_center()
                            .child(t!("Herhangi bir uygulamadan toplayın, sonra hedef klasöre sürükleyin.")),
                    )
                    .into_any_element()
            } else {
                div()
                    .id("floating-shelf-list")
                    .flex_1()
                    .overflow_y_scroll()
                    .p_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .children(items.into_iter().enumerate().map(|(i, (path, sel))| {
                        let name = path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| path.display().to_string());
                        let is_dir = path.is_dir();
                        let p_down = path.clone();
                        let p_rm = path.clone();
                        h_flex()
                            .id(("fshelf-row", i))
                            .px_2()
                            .py_1p5()
                            .rounded(px(7.))
                            .border_1()
                            .border_color(if sel { p.accent } else { p.border })
                            .bg(if sel { p.tile_hover } else { p.tile_bg })
                            .items_center()
                            .gap_2()
                            .cursor_grab()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                                    let pick = if ev.modifiers.control {
                                        Pick::Toggle
                                    } else if ev.modifiers.shift {
                                        Pick::Range
                                    } else {
                                        Pick::Only
                                    };
                                    if !this.shelf.is_selected(&p_down) || ev.modifiers.control || ev.modifiers.shift {
                                        this.shelf.select(&p_down, pick);
                                    }
                                    this.press = Some(PressState { origin: ev.position, path: p_down.clone() });
                                    cx.notify();
                                }),
                            )
                            .child(
                                Icon::new(if is_dir { L::Folder } else { L::File })
                                    .size(icon::SM)
                                    .text_color(if is_dir { p.accent } else { p.text_secondary }),
                            )
                            .child(div().flex_1().min_w_0().truncate().text_xs().child(name))
                            .child(
                                div()
                                    .id(("fshelf-rm", i))
                                    .size(px(18.))
                                    .rounded(px(4.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_color(p.text_secondary)
                                    .hover(|s| s.bg(p.danger).text_color(gpui::white()))
                                    .cursor_pointer()
                                    .child(Icon::new(L::X).size(px(10.)))
                                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.shelf.remove(&p_rm);
                                        cx.notify();
                                    })),
                            )
                    }))
                    .into_any_element()
            })
            // Footer actions
            .when(count > 0, |d| {
                let copy_paths = drag_all_items.clone();
                let drag_all = drag_all_items;
                d.child(
                    h_flex()
                        .px_2p5()
                        .py_2()
                        .gap_1p5()
                        .border_t_1()
                        .border_color(p.border)
                        .justify_between()
                        .child(
                            div()
                                .id("fshelf-drag-all")
                                .px_2()
                                .py_1()
                                .rounded(px(6.))
                                .bg(p.accent)
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(gpui::white())
                                .cursor_grab()
                                .child(t!("Tümünü sürükle"))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _, _, cx| {
                                        this.drag_out(drag_all.clone(), cx);
                                    }),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_1()
                                .child(
                                    div()
                                        .id("fshelf-copy-paths")
                                        .px_2()
                                        .py_1()
                                        .rounded(px(6.))
                                        .border_1()
                                        .border_color(p.border)
                                        .bg(p.tile_bg)
                                        .text_xs()
                                        .text_color(p.text)
                                        .cursor_pointer()
                                        .child(if self.copied { t!("Kopyalandı") } else { t!("Yolları kopyala") })
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            let txt = copy_paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\r\n");
                                            cx.write_to_clipboard(ClipboardItem::new_string(txt));
                                            this.copied = true;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    div()
                                        .id("fshelf-clear")
                                        .px_2()
                                        .py_1()
                                        .rounded(px(6.))
                                        .border_1()
                                        .border_color(p.border)
                                        .bg(p.tile_bg)
                                        .text_xs()
                                        .text_color(p.text_secondary)
                                        .hover(|s| s.text_color(p.danger))
                                        .cursor_pointer()
                                        .child(t!("Temizle"))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.shelf.clear();
                                            this.copied = false;
                                            cx.notify();
                                        })),
                                ),
                        ),
                )
            })
    }
}
