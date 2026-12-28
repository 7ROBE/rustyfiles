//! HyperGlass Window Tiling UI (`rf-app`):
//! - `Win+Z` Snap Layouts Flyout (6 built-in presets + Custom Zones + live Tiling Mode switcher)
//! - HyperGlass Snap Assist picker (appears on the opposite open half after `Win+Left/Right` or half-snap)
//! - Shift-Drag visual drop-zone overlay (transparent, click-through, created on demand, destroyed immediately on drop)
//! - Interactive Visual Zone & Layout Editor (pick template, split vertical/horizontal, delete zone, save to Settings)

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gpui::*;
use rf_core::tiling::{
    SnapPreset, TileRect, TilingMode, ZoneRect, default_custom_zones, delete_zone, serialize_zones,
    snap_assist_remaining_rect, split_zone_horizontal, split_zone_vertical,
};
use rf_ui::{FluentBuilder as _, Icon, IconName as L};
use rf_win::dock::icons::icon_bgra_chain;
use rf_win::dock::panel as geo;
use rf_win::switcher::thumbs::{Dwm, Picture, ThumbSet};
use rf_win::tiling::{DragOverlayState, SnapFlyoutRequest};

use crate::glass_watch::{self, PopupGlass};
use crate::t;
use crate::theme::Palette as ThemePalette;

const RIM_CAP: f32 = 1.0;

fn bgra_to_render_image(b: rf_win::thumbs::Bgra) -> Option<Arc<RenderImage>> {
    let buf = image::RgbaImage::from_raw(b.width, b.height, b.data)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buf)])))
}

fn with_alpha(mut c: Hsla, a: f32) -> Hsla {
    c.a = a;
    c
}

fn to_dock_rect(r: TileRect) -> rf_win::dock::Rect {
    rf_win::dock::Rect::new(r.left, r.top, r.right, r.bottom)
}

fn active_monitor_for(hwnd: isize) -> Option<(isize, TileRect, f32)> {
    let hmon = if hwnd != 0 {
        rf_win::switcher::monitor_handle_of_window(hwnd)
    } else {
        0
    };
    let screens = rf_win::dock::winmove::screens();
    let s = screens
        .iter()
        .copied()
        .find(|s| s.handle == hmon)
        .or_else(|| screens.into_iter().find(|s| s.primary))?;
    let scale = rf_win::dock::monitors::displays()
        .into_iter()
        .find(|d| d.info.handle == s.handle)
        .map_or(1.0, |d| (d.info.dpi as f32 / 96.0).max(1.0));
    Some((s.handle, TileRect::new(s.work.left, s.work.top, s.work.right, s.work.bottom), scale))
}

fn mode_label(mode: TilingMode) -> &'static str {
    match mode {
        TilingMode::Floating => t!("Serbest"),
        TilingMode::Bsp => t!("İkili bölme (BSP)"),
        TilingMode::MasterStack => t!("Ana + Yığın"),
        TilingMode::Columns => t!("Sütunlar"),
        TilingMode::Monocle => t!("Odak (Monocle)"),
    }
}

// ================================================================================================
// 1. Win+Z HyperGlass Snap Layouts Flyout
// ================================================================================================

struct ActiveSnapLayouts {
    handle: WindowHandle<SnapLayoutsView>,
}
impl Global for ActiveSnapLayouts {}

pub fn is_snap_layouts_open(cx: &App) -> bool {
    cx.try_global::<ActiveSnapLayouts>().is_some()
}

pub fn close_snap_layouts(cx: &mut App) {
    let Some(active) = cx.try_global::<ActiveSnapLayouts>().map(|a| a.handle) else { return };
    cx.remove_global::<ActiveSnapLayouts>();
    let _ = active.update(cx, |v, window, _| {
        v.popup = None;
        window.remove_window();
    });
}

/// Toggles the `Win+Z` HyperGlass Snap Layouts flyout targeting the current foreground window.
pub fn toggle_snap_layouts(cx: &mut App) {
    if is_snap_layouts_open(cx) {
        close_snap_layouts(cx);
        return;
    }
    let target_hwnd = rf_win::dock::foreground_root();
    let target_hwnd = if target_hwnd != 0 && !rf_win::switcher::is_shell_window(target_hwnd) {
        target_hwnd
    } else {
        0
    };
    let Some((mon_handle, work, scale)) = active_monitor_for(target_hwnd) else { return };
    open_snap_layouts_inner(target_hwnd, mon_handle, work, scale, None, false, cx);
}

/// Opens the HyperGlass Snap Layouts flyout anchored beneath a hovered Maximize button (`HTMAXBUTTON`).
pub fn open_snap_layouts_at(req: SnapFlyoutRequest, cx: &mut App) {
    if is_snap_layouts_open(cx) {
        return;
    }
    let Some((mon_handle, work, scale)) = active_monitor_for(req.target_hwnd) else { return };
    open_snap_layouts_inner(req.target_hwnd, mon_handle, work, scale, Some((req.anchor_x, req.anchor_y)), req.from_hover, cx);
}

fn open_snap_layouts_inner(
    target_hwnd: isize,
    mon_handle: isize,
    work: TileRect,
    scale: f32,
    anchor: Option<(i32, i32)>,
    from_hover: bool,
    cx: &mut App,
) {
    let dark = rf_win::accent::system_is_dark();
    let custom = rf_win::tiling::custom_zones();
    let cur_mode = rf_win::tiling::mode_for_monitor(mon_handle);
    let snap_assist_on = cx.try_global::<crate::settings::Settings>().is_none_or(|s| s.shell_snap_assist);

    let panel_w: f32 = 564.0;
    let panel_h: f32 = 344.0;
    let w_px = (panel_w * scale).round() as i32;
    let h_px = (panel_h * scale).round() as i32;
    let (left, top) = if let Some((ax, ay)) = anchor {
        let l = (ax - w_px + (44.0 * scale).round() as i32).clamp(work.left + 8, (work.right - w_px - 8).max(work.left + 8));
        let t = ay.clamp(work.top + 8, (work.bottom - h_px - 8).max(work.top + 8));
        (l, t)
    } else {
        (work.left + (work.width() - w_px) / 2, work.top + (work.height() - h_px) / 3)
    };
    let win_rect = rf_win::dock::Rect::new(left, top, left + w_px, top + h_px);

    let display = DisplayId::new(mon_handle as u64);
    let bounds = Bounds::centered(Some(display), size(px(panel_w), px(panel_h)), cx);
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        display_id: Some(display),
        titlebar: None,
        focus: true,
        show: false,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };

    let Ok(handle) = cx.open_window_sync(opts, move |window, cx| {
        cx.new(|cx| SnapLayoutsView::new(target_hwnd, mon_handle, cur_mode, custom, dark, snap_assist_on, from_hover, win_rect, window, cx))
    }) else {
        return;
    };
    let Ok(hwnd) = handle.update(cx, |v, _, _| v.hwnd) else { return };
    cx.set_global(ActiveSnapLayouts { handle });

    cx.spawn(async move |cx| {
        rf_win::window::set_dark_mode(hwnd, dark);
        rf_win::switcher::mark_shell_window(hwnd);
        geo::show_at(hwnd, win_rect);
        geo::show_at(hwnd, win_rect);
        rf_win::window::bring_to_front_quietly(hwnd);
        let _ = cx.update(|cx| {
            let _ = handle.update(cx, |v, window, cx| {
                v.on_shown(window, cx);
            });
        });
    })
    .detach();
}

struct SnapLayoutsView {
    hwnd: isize,
    target_hwnd: isize,
    target_title: String,
    target_icon: Option<Arc<RenderImage>>,
    mon_handle: isize,
    cur_mode: TilingMode,
    custom_zones: Vec<ZoneRect>,
    dark: bool,
    snap_assist_on: bool,
    from_hover: bool,
    win_rect: rf_win::dock::Rect,
    focus: FocusHandle,
    popup: Option<PopupGlass>,
    _watch: Option<Task<()>>,
    _hover_guard: Option<Task<()>>,
    _icon_task: Option<Task<()>>,
    _subs: Vec<Subscription>,
    been_active: bool,
}

impl SnapLayoutsView {
    #[allow(clippy::too_many_arguments)]
    fn new(
        target_hwnd: isize,
        mon_handle: isize,
        cur_mode: TilingMode,
        custom_zones: Vec<ZoneRect>,
        dark: bool,
        snap_assist_on: bool,
        from_hover: bool,
        win_rect: rf_win::dock::Rect,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let sub = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.been_active = true;
            } else if this.been_active {
                cx.defer(|cx| close_snap_layouts(cx));
            }
        });
        window.on_window_should_close(cx, |_, cx| {
            cx.defer(|cx| close_snap_layouts(cx));
            false
        });
        let icon_task = (target_hwnd != 0).then(|| {
            cx.spawn(async move |this, cx| {
                let found = cx
                    .background_executor()
                    .spawn(async move {
                        let listing = rf_win::switcher::list(rf_win::switcher::ComRoute::OwnThread, rf_win::switcher::Options::default());
                        let item = listing.items.into_iter().find(|it| it.hwnd == target_hwnd)?;
                        let title = item.title.clone();
                        let img = icon_bgra_chain(&item.icon_chain(), 24).ok().and_then(bgra_to_render_image);
                        Some((title, img))
                    })
                    .await;
                if let Some((title, img)) = found {
                    let _ = this.update(cx, |this, cx| {
                        this.target_title = title;
                        this.target_icon = img;
                        cx.notify();
                    });
                }
            })
        });
        Self {
            hwnd: crate::look::window::hwnd_of(window),
            target_hwnd,
            target_title: String::new(),
            target_icon: None,
            mon_handle,
            cur_mode,
            custom_zones,
            dark,
            snap_assist_on,
            from_hover,
            win_rect,
            focus: cx.focus_handle(),
            popup: None,
            _watch: None,
            _hover_guard: None,
            _icon_task: icon_task,
            _subs: vec![sub],
            been_active: false,
        }
    }

    fn on_shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.popup = Some(PopupGlass::start_dock_panel_thin_rim(self.hwnd, self.dark, RIM_CAP));
        self._watch = Some(glass_watch::watch(cx, |this: &mut Self| this.popup.as_mut()));
        window.focus(&self.focus, cx);
        if self.from_hover {
            // Auto-dismiss cleanly when the cursor leaves both the flyout and the Maximize button strip above it.
            let r = self.win_rect;
            self._hover_guard = Some(cx.spawn(async move |_, cx| {
                let mut away_ticks = 0u32;
                loop {
                    cx.background_executor().timer(Duration::from_millis(90)).await;
                    let Some((x, y)) = geo::cursor() else { continue };
                    let inside = x >= r.left - 24 && x <= r.right + 24 && y >= r.top - 56 && y <= r.bottom + 24;
                    if inside {
                        away_ticks = 0;
                    } else {
                        away_ticks += 1;
                        if away_ticks >= 5 {
                            let _ = cx.update(|cx| close_snap_layouts(cx));
                            break;
                        }
                    }
                }
            }));
        }
        cx.notify();
    }

    fn pick_zone(&mut self, zone: ZoneRect, cx: &mut Context<Self>) {
        let target = self.target_hwnd;
        let assist = self.snap_assist_on;
        let mon = self.mon_handle;
        cx.defer(move |cx| {
            close_snap_layouts(cx);
            cx.spawn(async move |cx| {
                let res = cx.background_executor().spawn(async move { rf_win::tiling::snap_to_zone(target, zone) }).await;
                if let Some((snapped_hwnd, snapped_rect, work)) = res {
                    if assist {
                        if let Some(rem) = snap_assist_remaining_rect(snapped_rect, work) {
                            let _ = cx.update(|cx| open_snap_assist(snapped_hwnd, rem, mon, cx));
                        }
                    }
                }
            })
            .detach();
        });
    }

    fn pick_mode(&mut self, mode: TilingMode, cx: &mut Context<Self>) {
        self.cur_mode = mode;
        let mon = self.mon_handle;
        cx.spawn(async move |_, cx| {
            cx.background_executor().spawn(async move { rf_win::tiling::set_mode_for_monitor(mon, mode) }).await;
            let _ = cx.update(|cx| cx.refresh_windows());
        })
        .detach();
        cx.notify();
    }

    fn render_preset_card(
        &self,
        id: &'static str,
        label: &'static str,
        zones: Vec<ZoneRect>,
        theme: &ThemePalette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let border = if self.dark { with_alpha(gpui::white(), 0.14) } else { with_alpha(gpui::black(), 0.14) };
        let tile_bg = if self.dark { with_alpha(gpui::white(), 0.10) } else { with_alpha(gpui::black(), 0.08) };
        let preview_w: f32 = 148.0;
        let preview_h: f32 = 74.0;
        let pad: f32 = 3.0;

        div()
            .id(id)
            .w(px(preview_w + 14.0))
            .p_1p5()
            .rounded(px(10.))
            .border_1()
            .border_color(border)
            .bg(if self.dark { with_alpha(gpui::white(), 0.04) } else { with_alpha(gpui::black(), 0.03) })
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .relative()
                    .w(px(preview_w))
                    .h(px(preview_h))
                    .children(zones.into_iter().enumerate().map(|(zi, z)| {
                        let x = z.x * preview_w + pad * 0.5;
                        let y = z.y * preview_h + pad * 0.5;
                        let w = (z.w * preview_w - pad).max(12.0);
                        let h = (z.h * preview_h - pad).max(12.0);
                        let accent = theme.accent;
                        div()
                            .id((id, zi))
                            .absolute()
                            .left(px(x))
                            .top(px(y))
                            .w(px(w))
                            .h(px(h))
                            .rounded(px(5.))
                            .bg(tile_bg)
                            .border_1()
                            .border_color(border)
                            .cursor_pointer()
                            .hover(move |s| s.bg(with_alpha(accent, 0.42)).border_color(accent))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.pick_zone(z, cx);
                            }))
                    })),
            )
            .child(div().text_xs().text_color(theme.text_secondary).text_center().child(label))
            .into_any_element()
    }
}

impl Render for SnapLayoutsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = if self.dark { ThemePalette::dark() } else { ThemePalette::light() };
        let fill = glass_watch::dock_panel_fill(self.dark, self.popup.as_ref().is_none_or(|g| g.fallback()));
        let border = if self.dark { with_alpha(gpui::white(), 0.14) } else { with_alpha(gpui::black(), 0.14) };
        let wash = if self.dark { with_alpha(gpui::white(), 0.07) } else { with_alpha(gpui::black(), 0.06) };

        let preset_cards: Vec<(&'static str, &'static str, Vec<ZoneRect>)> = vec![
            ("snap-halves", "50 / 50", SnapPreset::Halves.zones()),
            ("snap-wide", "68 / 32", SnapPreset::WideLeft.zones()),
            ("snap-lstack", "50 / 25+25", SnapPreset::LeftAndStack.zones()),
            ("snap-3col", "33 / 33 / 33", SnapPreset::ThreeColumns.zones()),
            ("snap-2x2", "2 × 2", SnapPreset::Quarters.zones()),
            ("snap-custom", t!("Özel bölgeler"), self.custom_zones.clone()),
        ];

        let mut card_els: Vec<AnyElement> = Vec::with_capacity(preset_cards.len());
        for (id, lbl, z) in preset_cards {
            card_els.push(self.render_preset_card(id, lbl, z, &theme, cx));
        }

        div()
            .id("snap-layouts-root")
            .size_full()
            .rounded(px(14.))
            .bg(fill)
            .border_1()
            .border_color(border)
            .text_color(theme.text)
            .track_focus(&self.focus)
            .on_key_down(|ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" {
                    cx.defer(|cx| close_snap_layouts(cx));
                }
            })
            .p_3()
            .flex()
            .flex_col()
            .gap_2p5()
            // Top header: title + Customize Zones button
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .when_some(self.target_icon.clone(), |d, ic| {
                                d.child(img(ic).size(px(16.)).rounded(px(3.)))
                            })
                            .when(self.target_icon.is_none(), |d| {
                                d.child(Icon::new(L::LayoutGrid).size(px(15.)).text_color(theme.accent))
                            })
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(t!("Yerleşim ve Döşeme")))
                            .when(!self.target_title.is_empty(), |d| {
                                d.child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.text_secondary)
                                        .max_w(px(210.))
                                        .truncate()
                                        .child(format!("· {}", self.target_title)),
                                )
                            }),
                    )
                    .child(
                        div()
                            .id("open-zone-editor-btn")
                            .px_2p5()
                            .py_1()
                            .rounded(px(7.))
                            .bg(wash)
                            .border_1()
                            .border_color(border)
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .text_xs()
                            .text_color(theme.text_secondary)
                            .cursor_pointer()
                            .hover(|s| s.text_color(theme.text).border_color(theme.accent))
                            .child(Icon::new(L::Pencil).size(px(12.)))
                            .child(t!("Bölgeleri düzenle"))
                            .on_click(|_, _, cx| {
                                cx.defer(|cx| {
                                    close_snap_layouts(cx);
                                    open_zone_editor(cx);
                                });
                            }),
                    ),
            )
            // Mode pills row (instant per-monitor tiling mode switcher)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1p5()
                    .children(TilingMode::ALL.into_iter().map(|mode| {
                        let active = mode == self.cur_mode;
                        div()
                            .id(("tile-mode-pill", mode as usize))
                            .px_2p5()
                            .py_1()
                            .rounded(px(7.))
                            .border_1()
                            .text_xs()
                            .cursor_pointer()
                            .when(active, |d| {
                                d.bg(with_alpha(theme.accent, 0.24))
                                    .border_color(theme.accent)
                                    .text_color(theme.text)
                                    .font_weight(FontWeight::SEMIBOLD)
                            })
                            .when(!active, |d| {
                                d.bg(wash)
                                    .border_color(border)
                                    .text_color(theme.text_secondary)
                                    .hover(|s| s.text_color(theme.text).border_color(theme.accent))
                            })
                            .child(mode_label(mode))
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.pick_mode(mode, cx);
                            }))
                    })),
            )
            // 3x2 grid of interactive snap layout presets
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .justify_between()
                    .gap_2()
                    .children(card_els),
            )
    }
}

// ================================================================================================
// 2. HyperGlass Snap Assist Picker (opposite half after Win+Left/Right or half-snap)
// ================================================================================================

struct ActiveSnapAssist {
    handle: WindowHandle<SnapAssistView>,
}
impl Global for ActiveSnapAssist {}

pub fn close_snap_assist(cx: &mut App) {
    let Some(active) = cx.try_global::<ActiveSnapAssist>().map(|a| a.handle) else { return };
    cx.remove_global::<ActiveSnapAssist>();
    let _ = active.update(cx, |v, window, _| {
        v.thumbs = None;
        v.popup = None;
        window.remove_window();
    });
}

/// Checks if a freshly snapped foreground window leaves an open opposite half and opens Snap Assist.
pub fn maybe_open_snap_assist_after_hotkey(snapped_hwnd: isize, cx: &mut App) {
    if !cx.try_global::<crate::settings::Settings>().is_none_or(|s| s.shell_snap_assist && s.shell_tiling_enabled) {
        return;
    }
    if snapped_hwnd == 0 {
        return;
    }
    cx.spawn(async move |cx| {
        cx.background_executor().timer(Duration::from_millis(65)).await;
        let info = cx
            .background_executor()
            .spawn(async move {
                let (mon, work, _) = active_monitor_for(snapped_hwnd)?;
                let mut r = windows::Win32::Foundation::RECT::default();
                let h = windows::Win32::Foundation::HWND(snapped_hwnd as *mut _);
                if unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowRect(h, &mut r) }.is_err() {
                    return None;
                }
                let snapped = TileRect::new(r.left, r.top, r.right, r.bottom);
                let rem = snap_assist_remaining_rect(snapped, work)?;
                Some((mon, rem))
            })
            .await;
        if let Some((mon, rem)) = info {
            let _ = cx.update(|cx| open_snap_assist(snapped_hwnd, rem, mon, cx));
        }
    })
    .detach();
}

const ASSIST_PAD: f32 = 14.0;
const ASSIST_HEADER_H: f32 = 30.0;
const ASSIST_GAP: f32 = 10.0;
const ASSIST_CARD_W: f32 = 210.0;
const ASSIST_CARD_H: f32 = 152.0;
const ASSIST_CARD_PAD: f32 = 8.0;
const ASSIST_PREVIEW_H: f32 = 108.0;

pub fn open_snap_assist(exclude_hwnd: isize, remaining: TileRect, mon_handle: isize, cx: &mut App) {
    close_snap_assist(cx);
    let listing = rf_win::switcher::list(rf_win::switcher::ComRoute::OwnThread, rf_win::switcher::Options::default());
    let items: Vec<rf_win::switcher::SwitchItem> = listing
        .items
        .into_iter()
        .filter(|it| it.hwnd != exclude_hwnd && it.monitor == mon_handle && !it.title.trim().is_empty())
        .take(9)
        .collect();
    if items.is_empty() {
        return;
    }
    let scale = rf_win::dock::monitors::displays()
        .into_iter()
        .find(|d| d.info.handle == mon_handle)
        .map_or(1.0, |d| (d.info.dpi as f32 / 96.0).max(1.0));
    let dark = rf_win::accent::system_is_dark();

    let avail_w = (remaining.width() as f32 / scale) - 36.0;
    let avail_h = (remaining.height() as f32 / scale) - 36.0;
    let max_cols = (((avail_w - ASSIST_PAD * 2.0 + ASSIST_GAP) / (ASSIST_CARD_W + ASSIST_GAP)).floor() as usize).clamp(1, 3);
    let cols = items.len().min(max_cols).max(1);
    let max_rows = (((avail_h - ASSIST_PAD * 2.0 - ASSIST_HEADER_H + ASSIST_GAP) / (ASSIST_CARD_H + ASSIST_GAP)).floor() as usize).clamp(1, 3);
    let shown_items: Vec<rf_win::switcher::SwitchItem> = items.into_iter().take(cols * max_rows).collect();
    let rows = (shown_items.len() + cols - 1) / cols;

    let panel_w = (ASSIST_PAD * 2.0 + (cols as f32) * ASSIST_CARD_W + ((cols - 1) as f32) * ASSIST_GAP).max(260.0);
    let panel_h = ASSIST_PAD * 2.0 + ASSIST_HEADER_H + (rows as f32) * ASSIST_CARD_H + ((rows.saturating_sub(1)) as f32) * ASSIST_GAP;
    let w_px = (panel_w * scale).round() as i32;
    let h_px = (panel_h * scale).round() as i32;
    let left = remaining.left + (remaining.width() - w_px) / 2;
    let top = remaining.top + (remaining.height() - h_px) / 2;
    let win_rect = rf_win::dock::Rect::new(left, top, left + w_px, top + h_px);

    let display = DisplayId::new(mon_handle as u64);
    let bounds = Bounds::centered(Some(display), size(px(panel_w), px(panel_h)), cx);
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        display_id: Some(display),
        titlebar: None,
        focus: true,
        show: false,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };

    let Ok(handle) = cx.open_window_sync(opts, move |window, cx| {
        cx.new(|cx| SnapAssistView::new(shown_items, cols, scale, remaining, dark, window, cx))
    }) else {
        return;
    };
    let Ok(hwnd) = handle.update(cx, |v, _, _| v.hwnd) else { return };
    cx.set_global(ActiveSnapAssist { handle });

    cx.spawn(async move |cx| {
        rf_win::window::set_dark_mode(hwnd, dark);
        rf_win::switcher::mark_shell_window(hwnd);
        geo::show_at(hwnd, win_rect);
        geo::show_at(hwnd, win_rect);
        rf_win::window::bring_to_front_quietly(hwnd);
        let _ = cx.update(|cx| {
            let _ = handle.update(cx, |v, window, cx| v.on_shown(window, cx));
        });
    })
    .detach();
}

struct SnapAssistView {
    hwnd: isize,
    items: Vec<rf_win::switcher::SwitchItem>,
    cols: usize,
    scale: f32,
    selected: usize,
    target_rect: TileRect,
    dark: bool,
    focus: FocusHandle,
    popup: Option<PopupGlass>,
    thumbs: Option<ThumbSet<Dwm>>,
    pictures: Vec<Option<Picture>>,
    icons: HashMap<isize, Arc<RenderImage>>,
    _icon_tasks: Vec<Task<()>>,
    _watch: Option<Task<()>>,
    _subs: Vec<Subscription>,
    been_active: bool,
}

impl SnapAssistView {
    fn new(
        items: Vec<rf_win::switcher::SwitchItem>,
        cols: usize,
        scale: f32,
        target_rect: TileRect,
        dark: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let sub = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.been_active = true;
            } else if this.been_active {
                cx.defer(|cx| close_snap_assist(cx));
            }
        });
        window.on_window_should_close(cx, |_, cx| {
            cx.defer(|cx| close_snap_assist(cx));
            false
        });
        let count = items.len();
        Self {
            hwnd: crate::look::window::hwnd_of(window),
            items,
            cols: cols.max(1),
            scale: scale.max(1.0),
            selected: 0,
            target_rect,
            dark,
            focus: cx.focus_handle(),
            popup: None,
            thumbs: None,
            pictures: vec![None; count],
            icons: HashMap::new(),
            _icon_tasks: Vec::new(),
            _watch: None,
            _subs: vec![sub],
            been_active: false,
        }
    }

    fn card_preview_rect_px(&self, i: usize) -> rf_win::dock::Rect {
        let col = i % self.cols;
        let row = i / self.cols;
        let cx_lg = ASSIST_PAD + (col as f32) * (ASSIST_CARD_W + ASSIST_GAP) + ASSIST_CARD_PAD;
        let cy_lg = ASSIST_PAD + ASSIST_HEADER_H + (row as f32) * (ASSIST_CARD_H + ASSIST_GAP) + ASSIST_CARD_PAD;
        let cw_lg = ASSIST_CARD_W - ASSIST_CARD_PAD * 2.0;
        let ch_lg = ASSIST_PREVIEW_H;
        let l = (cx_lg * self.scale).round() as i32;
        let t = (cy_lg * self.scale).round() as i32;
        let r = ((cx_lg + cw_lg) * self.scale).round() as i32;
        let b = ((cy_lg + ch_lg) * self.scale).round() as i32;
        rf_win::dock::Rect::new(l, t, r, b)
    }

    fn on_shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.popup = Some(PopupGlass::start_dock_panel_thin_rim(self.hwnd, self.dark, RIM_CAP));
        self._watch = Some(glass_watch::watch(cx, |this: &mut Self| this.popup.as_mut()));
        // Register live DWM thumbnails directly into each card's preview rectangle.
        let cards: Vec<(isize, bool, rf_win::dock::Rect)> = self
            .items
            .iter()
            .enumerate()
            .map(|(i, it)| (it.hwnd, it.no_live_picture(), self.card_preview_rect_px(i)))
            .collect();
        let mut set = ThumbSet::new(Dwm, self.hwnd);
        self.pictures = set.show(&cards).into_iter().map(Some).collect();
        self.thumbs = Some(set);
        // Load crisp app icons asynchronously off the UI thread.
        let side = (32.0 * self.scale).round().clamp(24.0, 64.0) as u32;
        for it in &self.items {
            let hwnd = it.hwnd;
            let chain = it.icon_chain();
            let task = cx.spawn(async move |this, cx| {
                let img = cx
                    .background_executor()
                    .spawn(async move { icon_bgra_chain(&chain, side).ok().and_then(bgra_to_render_image) })
                    .await;
                if let Some(img) = img {
                    let _ = this.update(cx, |this, cx| {
                        this.icons.insert(hwnd, img);
                        cx.notify();
                    });
                }
            });
            self._icon_tasks.push(task);
        }
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn choose(&self, idx: usize, cx: &mut Context<Self>) {
        let Some(item) = self.items.get(idx) else { return };
        let win_h = item.hwnd;
        let gap = cx.try_global::<crate::settings::Settings>().map_or(8, |s| s.shell_tiling_gap as i32);
        let target = self.target_rect.inset(gap);
        cx.defer(move |cx| {
            close_snap_assist(cx);
            cx.background_executor()
                .spawn(async move {
                    rf_win::tiling::snap_window_to_rect(win_h, target);
                    rf_win::window::bring_to_front_quietly(win_h);
                })
                .detach();
        });
    }
}

impl Render for SnapAssistView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = if self.dark { ThemePalette::dark() } else { ThemePalette::light() };
        let fill = glass_watch::dock_panel_fill(self.dark, self.popup.as_ref().is_none_or(|g| g.fallback()));
        let border = if self.dark { with_alpha(gpui::white(), 0.14) } else { with_alpha(gpui::black(), 0.14) };
        let wash = if self.dark { with_alpha(gpui::white(), 0.06) } else { with_alpha(gpui::black(), 0.05) };
        let thumb_bg = if self.dark { with_alpha(gpui::black(), 0.24) } else { with_alpha(gpui::black(), 0.06) };

        let count = self.items.len();
        let cols = self.cols;
        let mut cards = Vec::with_capacity(count);
        for (i, it) in self.items.iter().enumerate() {
            let col = i % cols;
            let row = i / cols;
            let x = ASSIST_PAD + (col as f32) * (ASSIST_CARD_W + ASSIST_GAP);
            let y = ASSIST_PAD + ASSIST_HEADER_H + (row as f32) * (ASSIST_CARD_H + ASSIST_GAP);
            let selected = i == self.selected;
            let icon = self.icons.get(&it.hwnd).cloned();
            let has_live = matches!(self.pictures.get(i).copied().flatten(), Some(Picture::Live(_)));
            let title = it.title.clone();

            cards.push(
                div()
                    .id(("snap-assist-card", i))
                    .absolute()
                    .left(px(x))
                    .top(px(y))
                    .w(px(ASSIST_CARD_W))
                    .h(px(ASSIST_CARD_H))
                    .p(px(ASSIST_CARD_PAD))
                    .rounded(px(10.))
                    .border_1()
                    .cursor_pointer()
                    .when(selected, |d| {
                        d.bg(with_alpha(theme.accent, 0.22)).border_color(theme.accent)
                    })
                    .when(!selected, |d| {
                        d.bg(wash).border_color(border).hover(|s| {
                            s.bg(with_alpha(theme.accent, 0.16)).border_color(with_alpha(theme.accent, 0.75))
                        })
                    })
                    .flex()
                    .flex_col()
                    .justify_between()
                    .child(
                        // Preview box (DWM paints live window thumbnail right over this rect)
                        div()
                            .w_full()
                            .h(px(ASSIST_PREVIEW_H))
                            .rounded(px(6.))
                            .bg(thumb_bg)
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(!has_live, |d| {
                                d.when_some(icon.clone(), |d, ic| d.child(img(ic).size(px(40.)).rounded(px(6.))))
                                    .when(icon.is_none(), |d| {
                                        d.child(Icon::new(L::AppWindow).size(px(32.)).text_color(theme.text_secondary))
                                    })
                            }),
                    )
                    .child(
                        // Bottom app icon + window title row
                        div()
                            .h(px(22.))
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .min_w_0()
                            .when_some(icon, |d, ic| d.child(img(ic).size(px(16.)).rounded(px(3.)).flex_shrink_0()))
                            .when(self.icons.get(&it.hwnd).is_none(), |d| {
                                d.child(div().flex_shrink_0().child(Icon::new(L::AppWindow).size(px(14.)).text_color(theme.text_secondary)))
                            })
                            .child(div().text_xs().truncate().child(title)),
                    )
                    .on_hover(cx.listener(move |this, on: &bool, _, cx| {
                        if *on && this.selected != i {
                            this.selected = i;
                            cx.notify();
                        }
                    }))
                    .on_click(cx.listener(move |this, _, _, cx| this.choose(i, cx))),
            );
        }

        div()
            .id("snap-assist-root")
            .relative()
            .size_full()
            .rounded(px(14.))
            .bg(fill)
            .border_1()
            .border_color(border)
            .text_color(theme.text)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(move |this, ev: &KeyDownEvent, _, cx| {
                match ev.keystroke.key.as_str() {
                    "escape" => cx.defer(|cx| close_snap_assist(cx)),
                    "enter" => this.choose(this.selected, cx),
                    "right" | "tab" if count > 0 => {
                        this.selected = (this.selected + 1) % count;
                        cx.notify();
                    }
                    "left" if count > 0 => {
                        this.selected = (this.selected + count - 1) % count;
                        cx.notify();
                    }
                    "down" if count > 0 => {
                        this.selected = (this.selected + cols).min(count - 1);
                        cx.notify();
                    }
                    "up" if count > 0 => {
                        this.selected = this.selected.saturating_sub(cols);
                        cx.notify();
                    }
                    _ => {}
                }
            }))
            .child(
                div()
                    .absolute()
                    .left(px(ASSIST_PAD))
                    .top(px(ASSIST_PAD))
                    .h(px(ASSIST_HEADER_H - 6.0))
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(Icon::new(L::Columns2).size(px(14.)).text_color(theme.accent))
                    .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).child(t!("Diğer yarıyı doldur"))),
            )
            .children(cards)
    }
}

// ================================================================================================
// 3. Shift-Drag Drop-Zone & Windows 11-Style Compact HyperGlass Top Snap Bar Overlay
// ================================================================================================

struct ActiveDragOverlay {
    handle: WindowHandle<DragOverlayView>,
    monitor: isize,
}
impl Global for ActiveDragOverlay {}

struct DragOverlayView {
    state: DragOverlayState,
    dark: bool,
}

impl Render for DragOverlayView {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let theme = if self.dark { ThemePalette::dark() } else { ThemePalette::light() };
        let scale = self.state.scale.max(1.0);
        let work = self.state.work;
        let gap = self.state.gap;
        let show_numbers = self.state.top_bar.is_none() && self.state.zones.len() > 1;
        let bg_dim = if self.state.top_bar.is_some() {
            transparent_black()
        } else {
            with_alpha(gpui::black(), 0.14)
        };

        let mut root = div()
            .id("tiling-drag-overlay")
            .relative()
            .size_full()
            .bg(bg_dim)
            .children(self.state.zones.iter().enumerate().map(|(i, z)| {
                let px_r = z.to_pixel_rect(work, gap, gap);
                let l = (px_r.left - work.left) as f32 / scale;
                let t = (px_r.top - work.top) as f32 / scale;
                let w = px_r.width() as f32 / scale;
                let h = px_r.height() as f32 / scale;
                let active = self.state.hovered == Some(i);
                div()
                    .absolute()
                    .left(px(l))
                    .top(px(t))
                    .w(px(w))
                    .h(px(h))
                    .rounded(px(14.))
                    .border_2()
                    .when(active, |d| {
                        d.bg(with_alpha(theme.accent, 0.28)).border_color(theme.accent)
                    })
                    .when(!active, |d| {
                        d.bg(if self.dark { with_alpha(gpui::white(), 0.08) } else { with_alpha(gpui::black(), 0.08) })
                            .border_color(if self.dark { with_alpha(gpui::white(), 0.28) } else { with_alpha(gpui::black(), 0.25) })
                    })
                    .when(show_numbers, |d| {
                        d.flex().items_center().justify_center().child(
                            div()
                                .size(px(40.))
                                .rounded_full()
                                .bg(if active { theme.accent } else { with_alpha(gpui::black(), 0.48) })
                                .text_color(gpui::white())
                                .font_weight(FontWeight::BOLD)
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(format!("{}", i + 1)),
                        )
                    })
            }));

        // Compact Windows 11-style HyperGlass Top Snap Bar pill centered along the top edge
        if let Some(ref bar) = self.state.top_bar {
            let bl = (bar.bar_rect.left - work.left) as f32 / scale;
            let bt = (bar.bar_rect.top - work.top) as f32 / scale;
            let bw = bar.bar_rect.width() as f32 / scale;
            let bh = bar.bar_rect.height() as f32 / scale;
            let bar_bg = if self.dark { with_alpha(rgb(0x16181D).into(), 0.88) } else { with_alpha(rgb(0xF5F7FA).into(), 0.90) };
            let bar_border = if self.dark { with_alpha(gpui::white(), 0.20) } else { with_alpha(gpui::black(), 0.16) };
            let tile_idle = if self.dark { with_alpha(gpui::white(), 0.13) } else { with_alpha(gpui::black(), 0.10) };
            let tile_border = if self.dark { with_alpha(gpui::white(), 0.22) } else { with_alpha(gpui::black(), 0.18) };
            let card_w: f32 = 88.0;
            let card_h: f32 = 52.0;
            let pad: f32 = 3.0;

            root = root.child(
                div()
                    .id("hyperglass-top-snap-bar")
                    .absolute()
                    .left(px(bl))
                    .top(px(bt))
                    .w(px(bw))
                    .h(px(bh))
                    .px(px(14.))
                    .py(px(11.))
                    .rounded(px(14.))
                    .bg(bar_bg)
                    .border_1()
                    .border_color(bar_border)
                    .shadow_lg()
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .children(bar.presets.iter().enumerate().map(|(pi, zones)| {
                        div()
                            .relative()
                            .w(px(card_w))
                            .h(px(card_h))
                            .flex_shrink_0()
                            .children(zones.iter().enumerate().map(|(zi, z)| {
                                let x = z.x * card_w + pad * 0.5;
                                let y = z.y * card_h + pad * 0.5;
                                let w = (z.w * card_w - pad).max(8.0);
                                let h = (z.h * card_h - pad).max(8.0);
                                let active = bar.hovered_tile == Some((pi, zi));
                                div()
                                    .absolute()
                                    .left(px(x))
                                    .top(px(y))
                                    .w(px(w))
                                    .h(px(h))
                                    .rounded(px(5.))
                                    .border_1()
                                    .when(active, |d| {
                                        d.bg(with_alpha(theme.accent, 0.72)).border_color(gpui::white())
                                    })
                                    .when(!active, |d| d.bg(tile_idle).border_color(tile_border))
                            }))
                    })),
            );
        }

        root
    }
}

fn sync_drag_overlay(cx: &mut App) {
    let next = rf_win::tiling::drag_overlay_state();
    match next {
        None => {
            if let Some(active) = cx.try_global::<ActiveDragOverlay>().map(|a| a.handle) {
                cx.remove_global::<ActiveDragOverlay>();
                let _ = active.update(cx, |_, window, _| window.remove_window());
            }
        }
        Some(st) => {
            let same_mon = cx.try_global::<ActiveDragOverlay>().is_some_and(|a| a.monitor == st.monitor);
            if same_mon {
                if let Some(h) = cx.try_global::<ActiveDragOverlay>().map(|a| a.handle) {
                    let _ = h.update(cx, |v, _, cx| {
                        v.state = st;
                        cx.notify();
                    });
                    return;
                }
            }
            if let Some(old) = cx.try_global::<ActiveDragOverlay>().map(|a| a.handle) {
                cx.remove_global::<ActiveDragOverlay>();
                let _ = old.update(cx, |_, window, _| window.remove_window());
            }
            let dark = rf_win::accent::system_is_dark();
            let display = DisplayId::new(st.monitor as u64);
            let w_lg = st.work.width() as f32 / st.scale.max(1.0);
            let h_lg = st.work.height() as f32 / st.scale.max(1.0);
            let work_rect = to_dock_rect(st.work);
            let mon = st.monitor;
            let opts = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(Some(display), size(px(w_lg), px(h_lg)), cx))),
                display_id: Some(display),
                titlebar: None,
                focus: false,
                show: false,
                kind: WindowKind::PopUp,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                window_background: WindowBackgroundAppearance::Transparent,
                ..Default::default()
            };
            let Ok(handle) = cx.open_window_sync(opts, move |_, cx| cx.new(|_| DragOverlayView { state: st, dark })) else {
                return;
            };
            let Ok(hwnd) = handle.update(cx, |_, window, _| crate::look::window::hwnd_of(window)) else { return };
            rf_win::window::set_click_through(hwnd);
            rf_win::window::answer_no_activate(hwnd);
            rf_win::switcher::mark_shell_window(hwnd);
            cx.set_global(ActiveDragOverlay { handle, monitor: mon });
            cx.spawn(async move |_| {
                geo::show_at(hwnd, work_rect);
                geo::show_at(hwnd, work_rect);
            })
            .detach();
        }
    }
}

static DRAG_WATCHER_INIT: AtomicBool = AtomicBool::new(false);

/// Starts the event-driven Shift-drag overlay & Maximize-hover Snap Layouts watchers once in the Dock process.
pub fn init_drag_overlay_watcher(cx: &mut App) {
    if DRAG_WATCHER_INIT.swap(true, Ordering::SeqCst) {
        return;
    }
    let (tx, mut rx) = futures::channel::mpsc::unbounded::<()>();
    rf_win::tiling::set_drag_listener(Arc::new(move || {
        let _ = tx.unbounded_send(());
    }));
    cx.spawn(async move |cx| {
        use futures::StreamExt as _;
        while rx.next().await.is_some() {
            while rx.try_recv().is_ok() {}
            let _ = cx.update(|cx| sync_drag_overlay(cx));
        }
    })
    .detach();

    let (ftx, mut frx) = futures::channel::mpsc::unbounded::<()>();
    rf_win::tiling::set_flyout_listener(Arc::new(move || {
        let _ = ftx.unbounded_send(());
    }));
    cx.spawn(async move |cx| {
        use futures::StreamExt as _;
        while frx.next().await.is_some() {
            while frx.try_recv().is_ok() {}
            if let Some(req) = rf_win::tiling::take_flyout_request() {
                let _ = cx.update(|cx| open_snap_layouts_at(req, cx));
            }
        }
    })
    .detach();

    let (atx, mut arx) = futures::channel::mpsc::unbounded::<()>();
    rf_win::tiling::set_assist_listener(Arc::new(move || {
        let _ = atx.unbounded_send(());
    }));
    cx.spawn(async move |cx| {
        use futures::StreamExt as _;
        while arx.next().await.is_some() {
            while arx.try_recv().is_ok() {}
            if let Some(req) = rf_win::tiling::take_assist_request() {
                let _ = cx.update(|cx| {
                    if cx.try_global::<crate::settings::Settings>().is_none_or(|s| s.shell_snap_assist && s.shell_tiling_enabled) {
                        open_snap_assist(req.exclude_hwnd, req.remaining, req.monitor, cx);
                    }
                });
            }
        }
    })
    .detach();
}

// ================================================================================================
// 4. Interactive Visual Zone & Layout Editor
// ================================================================================================

struct ActiveZoneEditor {
    handle: WindowHandle<ZoneEditorView>,
}
impl Global for ActiveZoneEditor {}

pub fn close_zone_editor(cx: &mut App) {
    let Some(active) = cx.try_global::<ActiveZoneEditor>().map(|a| a.handle) else { return };
    cx.remove_global::<ActiveZoneEditor>();
    let _ = active.update(cx, |_, window, _| window.remove_window());
}

/// Opens the interactive full-screen HyperGlass Visual Zone & Layout Editor on the primary monitor.
pub fn open_zone_editor(cx: &mut App) {
    if cx.try_global::<ActiveZoneEditor>().is_some() {
        close_zone_editor(cx);
        return;
    }
    let Some((mon_handle, work, scale)) = active_monitor_for(0) else { return };
    let dark = rf_win::accent::system_is_dark();
    let zones = rf_win::tiling::custom_zones();
    let gap = cx.try_global::<crate::settings::Settings>().map_or(8, |s| s.shell_tiling_gap as i32);
    let work_rect = to_dock_rect(work);

    let display = DisplayId::new(mon_handle as u64);
    let w_lg = work.width() as f32 / scale;
    let h_lg = work.height() as f32 / scale;
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(Some(display), size(px(w_lg), px(h_lg)), cx))),
        display_id: Some(display),
        titlebar: None,
        focus: true,
        show: false,
        kind: WindowKind::PopUp,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };

    let Ok(handle) = cx.open_window_sync(opts, move |window, cx| {
        cx.new(|cx| ZoneEditorView::new(zones, work, scale, gap, dark, window, cx))
    }) else {
        return;
    };
    let Ok(hwnd) = handle.update(cx, |v, _, _| v.hwnd) else { return };
    cx.set_global(ActiveZoneEditor { handle });

    cx.spawn(async move |cx| {
        rf_win::window::set_dark_mode(hwnd, dark);
        rf_win::switcher::mark_shell_window(hwnd);
        geo::show_at(hwnd, work_rect);
        geo::show_at(hwnd, work_rect);
        rf_win::window::bring_to_front_quietly(hwnd);
        let _ = cx.update(|cx| {
            let _ = handle.update(cx, |v, window, cx| {
                window.focus(&v.focus, cx);
            });
        });
    })
    .detach();
}

struct ZoneEditorView {
    hwnd: isize,
    zones: Vec<ZoneRect>,
    selected: usize,
    work: TileRect,
    scale: f32,
    gap: i32,
    dark: bool,
    focus: FocusHandle,
}

impl ZoneEditorView {
    fn new(zones: Vec<ZoneRect>, work: TileRect, scale: f32, gap: i32, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        window.on_window_should_close(cx, |_, cx| {
            cx.defer(|cx| close_zone_editor(cx));
            false
        });
        Self {
            hwnd: crate::look::window::hwnd_of(window),
            zones,
            selected: 0,
            work,
            scale,
            gap,
            dark,
            focus: cx.focus_handle(),
        }
    }

    fn save_and_close(&mut self, cx: &mut Context<Self>) {
        let zones = self.zones.clone();
        let encoded = serialize_zones(&zones);
        rf_win::tiling::set_custom_zones(zones);
        if cx.has_global::<crate::settings::Settings>() {
            let s = cx.global_mut::<crate::settings::Settings>();
            s.tiling_custom_zones = encoded;
            let _ = s.save();
        }
        cx.defer(|cx| close_zone_editor(cx));
    }
}

impl Render for ZoneEditorView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = if self.dark { ThemePalette::dark() } else { ThemePalette::light() };
        let border = if self.dark { with_alpha(gpui::white(), 0.22) } else { with_alpha(gpui::black(), 0.20) };
        let wash = if self.dark { with_alpha(gpui::white(), 0.08) } else { with_alpha(gpui::black(), 0.07) };
        let toolbar_bg = if self.dark { with_alpha(rgb(0x161618).into(), 0.92) } else { with_alpha(rgb(0xF5F5F7).into(), 0.94) };
        let work = self.work;
        let scale = self.scale.max(1.0);
        let gap = self.gap;

        let tool_btn = |id: &'static str, icon: L, label: &'static str| {
            div()
                .id(id)
                .px_2p5()
                .py_1p5()
                .rounded(px(8.))
                .bg(wash)
                .border_1()
                .border_color(border)
                .flex()
                .items_center()
                .gap_1p5()
                .text_xs()
                .text_color(theme.text)
                .cursor_pointer()
                .hover(|s| s.border_color(theme.accent).bg(with_alpha(theme.accent, 0.20)))
                .child(Icon::new(icon).size(px(13.)))
                .child(label)
        };

        div()
            .id("zone-editor-root")
            .relative()
            .size_full()
            .bg(with_alpha(gpui::black(), 0.42))
            .text_color(theme.text)
            .track_focus(&self.focus)
            .on_key_down(|ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" {
                    cx.defer(|cx| close_zone_editor(cx));
                }
            })
            // Interactive zone canvas
            .children(self.zones.iter().enumerate().map(|(i, z)| {
                let px_r = z.to_pixel_rect(work, gap, gap);
                let l = (px_r.left - work.left) as f32 / scale;
                let t = (px_r.top - work.top) as f32 / scale;
                let w = px_r.width() as f32 / scale;
                let h = px_r.height() as f32 / scale;
                let sel = self.selected == i;
                div()
                    .id(("zone-edit-cell", i))
                    .absolute()
                    .left(px(l))
                    .top(px(t))
                    .w(px(w))
                    .h(px(h))
                    .rounded(px(14.))
                    .border_2()
                    .cursor_pointer()
                    .when(sel, |d| d.bg(with_alpha(theme.accent, 0.28)).border_color(theme.accent))
                    .when(!sel, |d| d.bg(with_alpha(gpui::white(), 0.08)).border_color(border))
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap_1()
                    .child(
                        div()
                            .size(px(44.))
                            .rounded_full()
                            .bg(if sel { theme.accent } else { with_alpha(gpui::black(), 0.5) })
                            .text_color(gpui::white())
                            .font_weight(FontWeight::BOLD)
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(format!("{}", i + 1)),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(gpui::white())
                            .opacity(0.85)
                            .child(format!("{}% × {}%", (z.w * 100.0).round() as i32, (z.h * 100.0).round() as i32)),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected = i;
                        cx.notify();
                    }))
            }))
            // Floating HyperGlass Editor Toolbar at top-center
            .child(
                div()
                    .absolute()
                    .top(px(20.))
                    .left_0()
                    .right_0()
                    .flex()
                    .justify_center()
                    .child(
                        div()
                            .px_3p5()
                            .py_2()
                            .rounded(px(14.))
                            .bg(toolbar_bg)
                            .border_1()
                            .border_color(border)
                            .shadow_lg()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(
                                tool_btn("ze-split-v", L::Columns2, t!("Dikey böl")).on_click(cx.listener(|this, _, _, cx| {
                                    if split_zone_vertical(&mut this.zones, this.selected) {
                                        cx.notify();
                                    }
                                })),
                            )
                            .child(
                                tool_btn("ze-split-h", L::Rows2, t!("Yatay böl")).on_click(cx.listener(|this, _, _, cx| {
                                    if split_zone_horizontal(&mut this.zones, this.selected) {
                                        cx.notify();
                                    }
                                })),
                            )
                            .child(
                                tool_btn("ze-del", L::Trash, t!("Sil")).on_click(cx.listener(|this, _, _, cx| {
                                    if delete_zone(&mut this.zones, this.selected) {
                                        this.selected = this.selected.min(this.zones.len().saturating_sub(1));
                                        cx.notify();
                                    }
                                })),
                            )
                            .child(
                                tool_btn("ze-reset", L::RotateCcw, t!("Sıfırla")).on_click(cx.listener(|this, _, _, cx| {
                                    this.zones = default_custom_zones();
                                    this.selected = 0;
                                    cx.notify();
                                })),
                            )
                            .child(
                                div()
                                    .id("ze-save")
                                    .px_3()
                                    .py_1p5()
                                    .rounded(px(8.))
                                    .bg(theme.accent)
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(gpui::white())
                                    .cursor_pointer()
                                    .child(t!("Kaydet"))
                                    .on_click(cx.listener(|this, _, _, cx| this.save_and_close(cx))),
                            )
                            .child(
                                tool_btn("ze-cancel", L::X, t!("İptal")).on_click(|_, _, cx| {
                                    cx.defer(|cx| close_zone_editor(cx));
                                }),
                            ),
                    ),
            )
    }
}
