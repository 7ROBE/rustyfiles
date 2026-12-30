//! Native Windows 11 + HyperGlass toast notification banners for Shell mode (when Explorer is
//! replaced and rustyfiles suppresses Windows' `ShellExperienceHost` grey banners). Renders rich
//! WinRT notifications (inline/hero preview images, custom app logos, action buttons, quick `···`
//! options, and Windows' notification chime) plus legacy System Tray `NIF_INFO` balloons.
//!
//! PER-CARD HYPERGLASS: Each visible toast card (at most `MAX_VISIBLE = 3`) lives in its own
//! lightweight borderless popup window (`rf_win::dock::island::make_popup` +
//! `PopupGlass::start_dock_panel_thin_rim`), so every card gets real live frosted blur & thin-rim
//! refraction with genuine empty desktop space between stacked cards.
//!
//! ZERO-IDLE OVERHEAD: No window, glass attachment, timer, or image texture exists while the
//! queue is empty. Every window and GPU texture (`cx.drop_image`) is torn down immediately when
//! its card expires or is dismissed. Never steals keyboard focus (`WS_EX_NOACTIVATE` + `MA_NOACTIVATE`).

#[cfg(windows)]
mod win {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use gpui::*;
    use rf_core::toast_banner::{
        BANNER_WIDTH, BannerAction, BannerActionKind, BannerItem, BannerQueue, BannerSeverity, BannerSource,
        CARD_GAP, EDGE_MARGIN, should_show_banner,
    };
    use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};
    use rf_win::dock::layout::Rect as DockRect;
    use rf_win::shellhost::ShellMode;
    use rf_win::toasts::activate::ActivationType;
    use rf_win::toasts::db::RichToast;
    use rf_win::tray_wire::notify::BalloonKind;

    use crate::dock::tray_feed::TrayBalloon;
    use crate::glass_watch::{self, PopupGlass};
    use crate::t;
    use crate::theme::Palette;

    /// CLI argument (`rustyfiles.exe --toast-preview`) to preview the native HyperGlass toast banners.
    pub const LAUNCH_ARG: &str = "--toast-preview";

    const TICK_MS: u64 = 50;
    const OVERFLOW_H: f32 = 34.0;
    const HERO_H: f32 = 142.0;
    const HERO_BLOCK_H: f32 = 152.0;
    const ACTIONS_BLOCK_H: f32 = 44.0;
    const OPTIONS_BLOCK_H: f32 = 40.0;
    const RIM_CAP: f32 = 8.0;
    const ENTER_MS: f32 = 170.0;
    const MAX_LOCAL_IMAGE_BYTES: u64 = 8 * 1024 * 1024;

    struct CardSlot {
        window: WindowHandle<ToastCardView>,
        hwnd: isize,
        height: f32,
        placed: bool,
    }

    struct OverflowSlot {
        window: WindowHandle<OverflowPillView>,
        hwnd: isize,
    }

    struct Host {
        queue: BannerQueue,
        cards: HashMap<String, CardSlot>,
        overflow: Option<OverflowSlot>,
        hovered_keys: Vec<String>,
        last_tick: Instant,
        tick_task: Option<Task<()>>,
        preview_standalone: bool,
    }
    impl Global for Host {}

    fn host(cx: &mut App) -> &mut Host {
        if !cx.has_global::<Host>() {
            cx.set_global(Host {
                queue: BannerQueue::new(),
                cards: HashMap::new(),
                overflow: None,
                hovered_keys: Vec::new(),
                last_tick: Instant::now(),
                tick_task: None,
                preview_standalone: false,
            });
        }
        cx.global_mut::<Host>()
    }

    /// Computes deterministic logical height for one Windows 11 HyperGlass toast card so the
    /// DWM-rounded HyperGlass frame fits content cleanly with zero clipping.
    fn card_height(item: &BannerItem, options_open: bool) -> f32 {
        // Header (24) + top/bottom padding (12 + 14) + header->title gap (8) + breathing (2) = 60
        let header_pad = 60.0;
        let title_lines = item.title.chars().count().div_ceil(34).clamp(1, 2);
        let title_h = (title_lines as f32) * 20.0;
        let body_h = if item.body.trim().is_empty() {
            0.0
        } else {
            let explicit = item.body.lines().filter(|l| !l.trim().is_empty()).count();
            let wrapped: usize = item
                .body
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(|l| l.chars().count().div_ceil(42).max(1))
                .sum();
            let lines = explicit.max(wrapped).clamp(1, 3);
            4.0 + (lines as f32) * 18.5
        };
        let hero_h = if item.has_hero_image { HERO_BLOCK_H } else { 0.0 };
        let actions_h = if !item.actions.is_empty() { ACTIONS_BLOCK_H } else { 0.0 };
        let options_h = if options_open { OPTIONS_BLOCK_H } else { 0.0 };
        (header_pad + title_h + body_h + hero_h + actions_h + options_h).ceil()
    }

    struct MonitorBasis {
        work_logical: [f32; 4],
        scale: f32,
        display_id: Option<DisplayId>,
    }

    fn primary_monitor_basis(cx: &App) -> MonitorBasis {
        let infos = rf_win::desktop::monitors::list();
        let mon = infos.iter().find(|m| m.primary).or_else(|| infos.first()).cloned();
        let scale = mon.as_ref().map_or(1.0, |m| (m.scale_percent as f32 / 100.0).max(0.5));
        let work_logical = match &mon {
            Some(m) => [
                m.work.left as f32 / scale,
                m.work.top as f32 / scale,
                m.work.width().max(320) as f32 / scale,
                m.work.height().max(240) as f32 / scale,
            ],
            None => rf_win::look::win::work_area_at_cursor(),
        };
        let display_id = mon.and_then(|info| {
            cx.displays()
                .into_iter()
                .find(|d| {
                    let b = d.bounds();
                    crate::shell::cover::is_same_display(
                        (f32::from(b.origin.x), f32::from(b.origin.y), f32::from(b.size.width), f32::from(b.size.height)),
                        &info,
                    )
                })
                .map(|d| d.id())
        });
        MonitorBasis { work_logical, scale, display_id }
    }

    /// Computes bottom-up physical `DockRect` placements for each visible card (`items` oldest -> newest,
    /// newest anchored closest to bottom-right / bottom-left in RTL) plus an optional overflow pill above the top card.
    fn compute_card_rects(
        work_logical: [f32; 4],
        scale: f32,
        heights: &[f32],
        has_overflow: bool,
        rtl: bool,
    ) -> (Vec<(DockRect, f32, f32)>, Option<(DockRect, f32, f32)>) {
        let [wx, wy, ww, wh] = work_logical;
        let lx = if rtl {
            wx + EDGE_MARGIN
        } else {
            (wx + ww - BANNER_WIDTH - EDGE_MARGIN).max(wx + EDGE_MARGIN)
        }
        .round();
        let to_phys = |x: f32, y: f32, w: f32, h: f32| {
            DockRect::new(
                (x * scale).round() as i32,
                (y * scale).round() as i32,
                ((x + w) * scale).round() as i32,
                ((y + h) * scale).round() as i32,
            )
        };
        // Lay out from bottom (newest = last index) upward to top (oldest = index 0).
        let mut out = vec![(DockRect::default(), 0.0f32, 0.0f32); heights.len()];
        let mut cursor_bottom = (wy + wh - EDGE_MARGIN).round();
        for i in (0..heights.len()).rev() {
            let h = heights[i].ceil();
            let ly = (cursor_bottom - h).max(wy + EDGE_MARGIN).round();
            out[i] = (to_phys(lx, ly, BANNER_WIDTH, h), lx, ly);
            cursor_bottom = ly - CARD_GAP;
        }
        let overflow_rect = has_overflow.then(|| {
            let ly = (cursor_bottom - OVERFLOW_H).max(wy + EDGE_MARGIN).round();
            (to_phys(lx, ly, BANNER_WIDTH, OVERFLOW_H), lx, ly)
        });
        (out, overflow_rect)
    }

    /// Converts straight RGBA bytes into a GPUI `RenderImage` (which expects BGRA byte order on Windows).
    fn rgba_to_render_image(width: u32, height: u32, mut rgba: Vec<u8>) -> Option<Arc<RenderImage>> {
        for px in rgba.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        let img = image::RgbaImage::from_raw(width, height, rgba)?;
        Some(Arc::new(RenderImage::new(vec![image::Frame::new(img)])))
    }

    /// Decodes a local toast image file (hero screenshot preview or `appLogoOverride`) off the UI thread,
    /// downscaling cleanly within `(max_w, max_h)` and converting RGBA -> BGRA for GPUI.
    fn load_local_image(path: &Path, max_w: u32, max_h: u32) -> Option<Arc<RenderImage>> {
        let meta = std::fs::metadata(path).ok()?;
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_LOCAL_IMAGE_BYTES {
            return None;
        }
        let bytes = std::fs::read(path).ok()?;
        let decoded = image::load_from_memory(&bytes).ok()?;
        let resized = if decoded.width() > max_w || decoded.height() > max_h {
            decoded.resize(max_w, max_h, image::imageops::FilterType::Triangle)
        } else {
            decoded
        };
        let rgba = resized.to_rgba8();
        let (w, h) = rgba.dimensions();
        rgba_to_render_image(w, h, rgba.into_raw())
    }

    fn load_winrt_app_icon(app_id: &str) -> Option<Arc<RenderImage>> {
        if app_id.trim().is_empty() {
            return None;
        }
        let srcs = [rf_win::dock::IconSource::Packaged(app_id.to_string())];
        let bgra = crate::dock::icons::load_bgra(&srcs, 32)?;
        crate::dock::icons::to_image(bgra)
    }

    fn to_banner_action_kind(kind: ActivationType) -> BannerActionKind {
        match kind {
            ActivationType::Foreground => BannerActionKind::Foreground,
            ActivationType::Protocol => BannerActionKind::Protocol,
            ActivationType::Background => BannerActionKind::Background,
            ActivationType::System => BannerActionKind::System,
            ActivationType::Other => BannerActionKind::Other,
        }
    }

    fn from_banner_action_kind(kind: BannerActionKind) -> ActivationType {
        match kind {
            BannerActionKind::Foreground => ActivationType::Foreground,
            BannerActionKind::Protocol => ActivationType::Protocol,
            BannerActionKind::Background => ActivationType::Background,
            BannerActionKind::System => ActivationType::System,
            BannerActionKind::Other => ActivationType::Other,
        }
    }

    fn in_shell_mode() -> bool {
        crate::shell::live::current() == Some(ShellMode::Shell)
    }

    /// Pushes newly arrived rich WinRT notifications onto the native HyperGlass banner stack (Shell mode only,
    /// respecting rustyfiles Do Not Disturb, open Notification panel, and fullscreen games).
    pub fn push_winrt(toasts: Vec<RichToast>, cx: &mut App) {
        if toasts.is_empty() || !in_shell_mode() || rf_win::game_mode::is_dnd_active() || crate::dock::notif_state::is_panel_open(cx) {
            return;
        }
        cx.spawn(async move |cx| {
            let (banners_on, fullscreen, checked) = cx
                .background_executor()
                .spawn(async move {
                    let banners_on = rf_win::toasts::mute::effective_banners_enabled();
                    let fullscreen = rf_win::dock::fullscreen::foreground_is_fullscreen();
                    // Check local image file existence off the UI thread (AGENTS.md: no disk I/O on UI thread).
                    let checked: Vec<(RichToast, Option<PathBuf>, Option<PathBuf>)> = toasts
                        .into_iter()
                        .map(|mut t| {
                            let hero = t.hero_image.take().filter(|p| p.is_file());
                            let logo = t.app_logo.take().filter(|p| p.is_file());
                            (t, logo, hero)
                        })
                        .collect();
                    (banners_on, fullscreen, checked)
                })
                .await;
            let play_sound = checked.iter().any(|(t, _, _)| !t.silent);
            let mut prepared: Vec<(BannerItem, Option<PathBuf>, Option<PathBuf>)> = Vec::with_capacity(checked.len());
            let mut shown_any = false;
            let _ = cx.update(|cx| {
                let panel_open = crate::dock::notif_state::is_panel_open(cx);
                if !should_show_banner(in_shell_mode(), banners_on, panel_open, fullscreen, true) {
                    return;
                }
                for (toast, logo_path, hero_path) in checked {
                    let body = rf_win::toasts::clamp_text(&toast.body, 3, 220);
                    let actions: Vec<BannerAction> = toast
                        .actions
                        .into_iter()
                        .map(|a| BannerAction {
                            label: a.content,
                            arguments: a.arguments,
                            kind: to_banner_action_kind(a.activation_type),
                        })
                        .collect();
                    let item = BannerItem::new(
                        format!("rt:{}", toast.id),
                        if toast.app.trim().is_empty() { t!("Bildirimler").to_string() } else { toast.app },
                        toast.title,
                        body,
                        BannerSeverity::Normal,
                        BannerSource::WinRt { toast_id: toast.id, app_id: toast.app_id },
                        true,
                    )
                    .with_hero_image(hero_path.is_some())
                    .with_actions(actions)
                    .with_long_duration(toast.long_duration);
                    prepared.push((item, logo_path, hero_path));
                }
                for (item, logo_path, hero_path) in prepared {
                    push_item(item, None, logo_path, hero_path, cx);
                    shown_any = true;
                }
            });
            if shown_any && play_sound {
                cx.background_executor()
                    .spawn(async {
                        rf_win::toasts::mute::play_notification_sound();
                    })
                    .detach();
            }
        })
        .detach();
    }

    /// Pushes a legacy System Tray `NIF_INFO` balloon onto the native HyperGlass banner stack (Shell mode only).
    pub fn push_tray_balloon(balloon: TrayBalloon, cx: &mut App) {
        if !in_shell_mode() || rf_win::game_mode::is_dnd_active() || crate::dock::notif_state::is_panel_open(cx) {
            return;
        }
        let respect_quiet = balloon.respect_quiet_time;
        let play_sound = !balloon.no_sound;
        cx.spawn(async move |cx| {
            let (banners_on, fullscreen) = cx
                .background_executor()
                .spawn(async {
                    (
                        rf_win::toasts::mute::effective_banners_enabled(),
                        rf_win::dock::fullscreen::foreground_is_fullscreen(),
                    )
                })
                .await;
            let mut shown = false;
            let _ = cx.update(|cx| {
                let panel_open = crate::dock::notif_state::is_panel_open(cx);
                if !should_show_banner(in_shell_mode(), banners_on, panel_open, fullscreen, respect_quiet) {
                    return;
                }
                let severity = match balloon.kind {
                    BalloonKind::Warning => BannerSeverity::Warning,
                    BalloonKind::Error => BannerSeverity::Error,
                    BalloonKind::Info => BannerSeverity::Info,
                    BalloonKind::None | BalloonKind::User | BalloonKind::Other(_) => BannerSeverity::Normal,
                };
                let (title, body) = if balloon.title.trim().is_empty() {
                    (rf_win::toasts::clamp_text(&balloon.text, 1, 120), String::new())
                } else {
                    (balloon.title, rf_win::toasts::clamp_text(&balloon.text, 3, 220))
                };
                let app = if balloon.app.trim().is_empty() {
                    t!("Bildirimler").to_string()
                } else {
                    balloon.app
                };
                let icon = balloon.icon_rgba.and_then(|(w, h, rgba)| rgba_to_render_image(w, h, rgba));
                let item = BannerItem::new(
                    format!("tb:{}", balloon.seq),
                    app,
                    title,
                    body,
                    severity,
                    BannerSource::TrayBalloon { owner_hwnd: balloon.owner_hwnd, icon_id: balloon.icon_id },
                    respect_quiet,
                );
                push_item(item, icon, None, None, cx);
                shown = true;
            });
            if shown && play_sound {
                cx.background_executor()
                    .spawn(async {
                        rf_win::toasts::mute::play_notification_sound();
                    })
                    .detach();
            }
        })
        .detach();
    }

    /// Opens a standalone visual QA preview (`rustyfiles.exe --toast-preview`) showcasing two
    /// stacked Windows 11 HyperGlass toast cards with genuine desktop gap between them.
    pub fn open_preview(cx: &mut App) {
        host(cx).preview_standalone = true;
        push_item(
            BannerItem::new(
                "preview:1",
                "Notifications Visualizer",
                "Adaptive Tiles Meeting",
                "Conf Room 2001 / Building 135\n10:00 AM - 10:30 AM",
                BannerSeverity::Error,
                BannerSource::Preview,
                false,
            )
            .with_long_duration(true),
            None,
            None,
            None,
            cx,
        );
        push_item(
            BannerItem::new(
                "preview:2",
                "Important Notification Request",
                "Allow important notifications from Notifications Visualizer ?",
                "You will get important notifications from Notifications Visualizer when do not disturb is on. To change this later, select this app in notification settings.",
                BannerSeverity::Error,
                BannerSource::Preview,
                false,
            )
            .with_actions(vec![
                BannerAction { label: "Allow".into(), arguments: String::new(), kind: BannerActionKind::Foreground },
                BannerAction { label: "Not Now".into(), arguments: String::new(), kind: BannerActionKind::Foreground },
            ])
            .with_long_duration(true),
            None,
            None,
            None,
            cx,
        );
    }

    /// Immediately dismisses all visible banners and tears down all popup windows and glass attachments.
    pub fn dismiss_all(cx: &mut App) {
        if !cx.has_global::<Host>() {
            return;
        }
        let (windows, overflow_win, standalone) = {
            let h = host(cx);
            h.queue.clear();
            h.hovered_keys.clear();
            h.tick_task = None;
            let wins: Vec<_> = h.cards.drain().map(|(_, s)| s.window).collect();
            let ov = h.overflow.take().map(|o| o.window);
            (wins, ov, h.preview_standalone)
        };
        for w in windows {
            let _ = w.update(cx, |v, window, cx| {
                v.cleanup(cx);
                window.remove_window();
            });
        }
        if let Some(ov) = overflow_win {
            let _ = ov.update(cx, |v, window, _| {
                v.glass = None;
                window.remove_window();
            });
        }
        if standalone {
            cx.quit();
        }
    }

    pub fn shutdown(cx: &mut App) {
        if !cx.has_global::<Host>() {
            return;
        }
        host(cx).preview_standalone = false;
        dismiss_all(cx);
    }

    fn ensure_tick_task(cx: &mut App) {
        if host(cx).tick_task.is_some() {
            return;
        }
        host(cx).last_tick = Instant::now();
        let task = cx.spawn(async move |cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(TICK_MS)).await;
                let keep = cx
                    .update(|cx| {
                        if !cx.has_global::<Host>() {
                            return false;
                        }
                        let (expired, progresses) = {
                            let h = host(cx);
                            if h.queue.is_empty() {
                                h.tick_task = None;
                                return false;
                            }
                            let now = Instant::now();
                            let dt = now.duration_since(h.last_tick).as_millis() as u64;
                            h.last_tick = now;
                            let hovered = !h.hovered_keys.is_empty();
                            let expired = h.queue.tick(dt, hovered);
                            let progresses: Vec<(String, f32, bool)> = h
                                .queue
                                .items()
                                .iter()
                                .map(|i| (i.key.clone(), i.progress(), hovered))
                                .collect();
                            (expired, progresses)
                        };
                        if !expired.is_empty() {
                            remove_card_windows(&expired, cx);
                            if host(cx).queue.is_empty() {
                                cx.defer(dismiss_all);
                                return false;
                            }
                            relayout_all(cx);
                        }
                        for (key, progress, hovered) in progresses {
                            if let Some(win) = host(cx).cards.get(&key).map(|s| s.window) {
                                let _ = win.update(cx, |v, _, cx| v.set_progress(progress, hovered, cx));
                            }
                        }
                        true
                    });
                if !keep {
                    break;
                }
            }
        });
        host(cx).tick_task = Some(task);
    }

    fn push_item(
        item: BannerItem,
        icon: Option<Arc<RenderImage>>,
        logo_path: Option<PathBuf>,
        hero_path: Option<PathBuf>,
        cx: &mut App,
    ) {
        let key = item.key.clone();
        let added = host(cx).queue.push(item.clone());
        if !added {
            return;
        }

        // Tear down any card window evicted by MAX_VISIBLE = 3.
        let evicted: Vec<String> = {
            let h = host(cx);
            h.cards
                .keys()
                .filter(|k| !h.queue.items().iter().any(|i| &i.key == *k))
                .cloned()
                .collect()
        };
        if !evicted.is_empty() {
            remove_card_windows(&evicted, cx);
        }

        let init_h = card_height(&item, false);
        let basis = primary_monitor_basis(cx);
        let standalone = host(cx).preview_standalone;
        let rtl = crate::i18n::active().is_rtl();
        let (heights, has_overflow) = {
            let h = host(cx);
            let heights: Vec<f32> = h
                .queue
                .items()
                .iter()
                .map(|i| h.cards.get(&i.key).map_or_else(|| card_height(i, false), |s| s.height))
                .collect();
            (heights, h.queue.overflow() > 0)
        };
        let (rects, _) = compute_card_rects(basis.work_logical, basis.scale, &heights, has_overflow, rtl);
        let (_, init_lx, init_ly) = rects.last().copied().unwrap_or((DockRect::default(), 0.0, 0.0));

        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                point(px(init_lx), px(init_ly)),
                size(px(BANNER_WIDTH), px(init_h)),
            ))),
            display_id: basis.display_id,
            titlebar: None,
            focus: false,
            show: false,
            kind: WindowKind::PopUp,
            is_movable: false,
            is_resizable: false,
            is_minimizable: false,
            window_background: WindowBackgroundAppearance::Transparent,
            inactive_frame_interval: None,
            ..Default::default()
        };

        let key_close = key.clone();
        let opened = cx.open_window_sync(opts, move |window, cx| {
            let dark = Palette::for_window(window).dark;
            let hwnd = crate::look::window::hwnd_of(window);
            rf_win::window::set_dark_mode(hwnd, dark);
            cx.new(|cx| ToastCardView::new(hwnd, item, icon, logo_path, hero_path, standalone, dark, cx))
        });

        match opened {
            Ok(w) => {
                let hwnd = w.read_with(cx, |v, _| v.hwnd).unwrap_or(0);
                let _ = w.update(cx, |_, window, cx| {
                    let kc = key_close.clone();
                    window.on_window_should_close(cx, move |_, cx| {
                        let k = kc.clone();
                        cx.defer(move |cx| dismiss_key(&k, cx));
                        false
                    });
                });
                host(cx).cards.insert(key, CardSlot { window: w, hwnd, height: init_h, placed: false });
                relayout_all(cx);
                ensure_tick_task(cx);
            }
            Err(e) => {
                log::warn!("toast_banners: could not open card window: {e:#}");
                host(cx).queue.dismiss(&key);
            }
        }
    }

    fn remove_card_windows(keys: &[String], cx: &mut App) {
        let mut removed = Vec::new();
        {
            let h = host(cx);
            h.hovered_keys.retain(|k| !keys.contains(k));
            for k in keys {
                if let Some(slot) = h.cards.remove(k) {
                    removed.push(slot.window);
                }
            }
        }
        for w in removed {
            let _ = w.update(cx, |v, window, cx| {
                v.cleanup(cx);
                window.remove_window();
            });
        }
    }

    fn dismiss_key(key: &str, cx: &mut App) {
        if !cx.has_global::<Host>() {
            return;
        }
        host(cx).queue.dismiss(key);
        remove_card_windows(&[key.to_string()], cx);
        if host(cx).queue.is_empty() {
            cx.defer(dismiss_all);
            return;
        }
        relayout_all(cx);
    }

    fn set_card_hovered(key: &str, hovered: bool, cx: &mut App) {
        if !cx.has_global::<Host>() {
            return;
        }
        let h = host(cx);
        if hovered {
            if !h.hovered_keys.iter().any(|k| k == key) {
                h.hovered_keys.push(key.to_string());
            }
        } else {
            h.hovered_keys.retain(|k| k != key);
        }
        h.last_tick = Instant::now();
    }

    fn update_card_height(key: &str, height: f32, cx: &mut App) {
        if !cx.has_global::<Host>() {
            return;
        }
        if let Some(slot) = host(cx).cards.get_mut(key) {
            if (slot.height - height).abs() > 0.5 {
                slot.height = height;
                relayout_all(cx);
            }
        }
    }

    fn relayout_all(cx: &mut App) {
        if !cx.has_global::<Host>() {
            return;
        }
        let basis = primary_monitor_basis(cx);
        let rtl = crate::i18n::active().is_rtl();
        let (keys_and_heights, overflow_count, standalone) = {
            let h = host(cx);
            let list: Vec<(String, f32)> = h
                .queue
                .items()
                .iter()
                .map(|i| (i.key.clone(), h.cards.get(&i.key).map_or_else(|| card_height(i, false), |s| s.height)))
                .collect();
            (list, h.queue.overflow(), h.preview_standalone)
        };
        let heights: Vec<f32> = keys_and_heights.iter().map(|(_, h)| *h).collect();
        let (rects, overflow_rect) = compute_card_rects(basis.work_logical, basis.scale, &heights, overflow_count > 0, rtl);

        // Place or smoothly reposition every visible card window.
        let mut jobs: Vec<(isize, DockRect, bool, WindowHandle<ToastCardView>)> = Vec::new();
        for ((key, _), (phys, _, _)) in keys_and_heights.into_iter().zip(rects.into_iter()) {
            if let Some(slot) = host(cx).cards.get_mut(&key) {
                let first_show = !slot.placed;
                slot.placed = true;
                jobs.push((slot.hwnd, phys, first_show, slot.window));
            }
        }
        for (hwnd, phys, first_show, win) in jobs {
            cx.spawn(async move |cx| {
                if first_show {
                    let _ = rf_win::dock::island::make_popup(hwnd);
                    rf_win::dock::panel::show_at(hwnd, phys);
                    let _ = cx.update(|cx| {
                        let _ = win.update(cx, |v, window, cx| v.on_shown(window, cx));
                    });
                } else {
                    rf_win::dock::panel::reposition(hwnd, phys);
                }
            })
            .detach();
        }

        // Manage the optional overflow pill window (`+N more`) above the top card.
        if let Some((ov_phys, ov_lx, ov_ly)) = overflow_rect {
            if let Some(ov) = host(cx).overflow.as_mut() {
                let win = ov.window;
                let hwnd = ov.hwnd;
                let _ = win.update(cx, |v, _, cx| v.set_count(overflow_count, cx));
                cx.spawn(async move |_| {
                    rf_win::dock::panel::reposition(hwnd, ov_phys);
                })
                .detach();
            } else {
                let opts = WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                        point(px(ov_lx), px(ov_ly)),
                        size(px(BANNER_WIDTH), px(OVERFLOW_H)),
                    ))),
                    display_id: basis.display_id,
                    titlebar: None,
                    focus: false,
                    show: false,
                    kind: WindowKind::PopUp,
                    is_movable: false,
                    is_resizable: false,
                    is_minimizable: false,
                    window_background: WindowBackgroundAppearance::Transparent,
                    inactive_frame_interval: None,
                    ..Default::default()
                };
                if let Ok(w) = cx.open_window_sync(opts, move |window, cx| {
                    let dark = Palette::for_window(window).dark;
                    let hwnd = crate::look::window::hwnd_of(window);
                    rf_win::window::set_dark_mode(hwnd, dark);
                    cx.new(|_| OverflowPillView {
                        hwnd,
                        count: overflow_count,
                        standalone,
                        glass: None,
                        _watch: None,
                    })
                }) {
                    let hwnd = w.read_with(cx, |v, _| v.hwnd).unwrap_or(0);
                    host(cx).overflow = Some(OverflowSlot { window: w, hwnd });
                    cx.spawn(async move |cx| {
                        let _ = rf_win::dock::island::make_popup(hwnd);
                        rf_win::dock::panel::show_at(hwnd, ov_phys);
                        let _ = cx.update(|cx| {
                            let _ = w.update(cx, |v, window, cx| v.on_shown(window, cx));
                        });
                    })
                    .detach();
                }
            }
        } else if let Some(old_ov) = host(cx).overflow.take() {
            let _ = old_ov.window.update(cx, |v, window, _| {
                v.glass = None;
                window.remove_window();
            });
        }
    }

    // ------------------------------------------------------------------ Per-Card HyperGlass View

    struct ToastCardView {
        hwnd: isize,
        item: BannerItem,
        icon: Option<Arc<RenderImage>>,
        hero: Option<Arc<RenderImage>>,
        standalone: bool,
        dark: bool,
        glass: Option<PopupGlass>,
        _watch: Option<Task<()>>,
        progress: f32,
        paused: bool,
        options_open: bool,
        opened_at: Instant,
    }

    impl ToastCardView {
        #[allow(clippy::too_many_arguments)]
        fn new(
            hwnd: isize,
            item: BannerItem,
            icon: Option<Arc<RenderImage>>,
            logo_path: Option<PathBuf>,
            hero_path: Option<PathBuf>,
            standalone: bool,
            dark: bool,
            cx: &mut Context<Self>,
        ) -> Self {
            let app_id = match &item.source {
                BannerSource::WinRt { app_id, .. } if !app_id.is_empty() => Some(app_id.clone()),
                _ => None,
            };
            let need_icon = icon.is_none();
            let this = Self {
                hwnd,
                item,
                icon,
                hero: None,
                standalone,
                dark,
                glass: None,
                _watch: None,
                progress: 1.0,
                paused: false,
                options_open: false,
                opened_at: Instant::now(),
            };
            if need_icon {
                if let Some(lp) = logo_path {
                    this.fetch_local_logo(lp, app_id, cx);
                } else if let Some(aid) = app_id {
                    this.fetch_app_icon(aid, cx);
                }
            }
            if let Some(hp) = hero_path {
                this.fetch_hero_image(hp, cx);
            }
            this
        }

        fn on_shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
            self.opened_at = Instant::now();
            self.dark = Palette::for_window(window).dark;
            if self.glass.is_none() && self.hwnd != 0 {
                let g = if self.standalone {
                    PopupGlass::start_panel_thin_rim(self.hwnd, self.dark, RIM_CAP)
                } else {
                    PopupGlass::start_dock_panel_thin_rim(self.hwnd, self.dark, RIM_CAP)
                };
                self.glass = Some(g);
                self._watch = Some(glass_watch::watch(cx, |v: &mut Self| v.glass.as_mut()));
            }
            cx.notify();
        }

        fn cleanup(&mut self, cx: &mut Context<Self>) {
            self.glass = None;
            self._watch = None;
            let imgs: Vec<Arc<RenderImage>> = [self.icon.take(), self.hero.take()].into_iter().flatten().collect();
            if !imgs.is_empty() {
                cx.defer(move |cx| {
                    for im in imgs {
                        cx.drop_image(im, None);
                    }
                });
            }
        }

        fn set_progress(&mut self, progress: f32, paused: bool, cx: &mut Context<Self>) {
            if (self.progress - progress).abs() > 0.004 || self.paused != paused {
                self.progress = progress;
                self.paused = paused;
                cx.notify();
            }
        }

        fn fetch_app_icon(&self, app_id: String, cx: &mut Context<Self>) {
            cx.spawn(async move |this, cx| {
                let loaded = cx.background_executor().spawn(async move { load_winrt_app_icon(&app_id) }).await;
                if let Some(img) = loaded {
                    let _ = this.update(cx, |v, cx| {
                        v.icon = Some(img);
                        cx.notify();
                    });
                }
            })
            .detach();
        }

        fn fetch_local_logo(&self, path: PathBuf, fallback_app_id: Option<String>, cx: &mut Context<Self>) {
            cx.spawn(async move |this, cx| {
                let loaded = cx
                    .background_executor()
                    .spawn(async move {
                        load_local_image(&path, 64, 64)
                            .or_else(|| fallback_app_id.as_deref().and_then(load_winrt_app_icon))
                    })
                    .await;
                if let Some(img) = loaded {
                    let _ = this.update(cx, |v, cx| {
                        v.icon = Some(img);
                        cx.notify();
                    });
                }
            })
            .detach();
        }

        fn fetch_hero_image(&self, path: PathBuf, cx: &mut Context<Self>) {
            cx.spawn(async move |this, cx| {
                let loaded = cx.background_executor().spawn(async move { load_local_image(&path, 680, 320) }).await;
                if let Some(img) = loaded {
                    let _ = this.update(cx, |v, cx| {
                        v.hero = Some(img);
                        cx.notify();
                    });
                }
            })
            .detach();
        }

        fn toggle_options(&mut self, cx: &mut Context<Self>) {
            self.options_open = !self.options_open;
            let key = self.item.key.clone();
            let h = card_height(&self.item, self.options_open);
            cx.defer(move |cx| update_card_height(&key, h, cx));
            cx.notify();
        }

        fn enable_dnd(&mut self, cx: &mut Context<Self>) {
            cx.background_executor()
                .spawn(async {
                    let _ = rf_win::toasts::mute::set_effective_muted(true);
                })
                .detach();
            cx.defer(dismiss_all);
        }

        fn open_settings(&mut self, cx: &mut Context<Self>) {
            let key = self.item.key.clone();
            crate::dock::panel_parts::open_uri("ms-settings:notifications");
            cx.defer(move |cx| dismiss_key(&key, cx));
        }

        fn dismiss_self(&self, cx: &mut Context<Self>) {
            let key = self.item.key.clone();
            cx.defer(move |cx| dismiss_key(&key, cx));
        }

        fn activate_self(&self, cx: &mut Context<Self>) {
            match self.item.source.clone() {
                BannerSource::WinRt { toast_id, app_id } => {
                    cx.background_executor()
                        .spawn(async move {
                            let ran = rf_win::toasts::activate::activate_toast(toast_id, &app_id);
                            if !ran && !app_id.is_empty() {
                                let app = rf_win::apps::App { name: String::new(), id: app_id };
                                let _ = rf_win::dock::startapps::launch(&app);
                            }
                            rf_win::toasts::listener::remove_one(toast_id);
                        })
                        .detach();
                }
                BannerSource::TrayBalloon { owner_hwnd, .. } => {
                    if owner_hwnd != 0 {
                        cx.background_executor()
                            .spawn(async move {
                                rf_win::window::bring_to_front(owner_hwnd);
                            })
                            .detach();
                    }
                }
                BannerSource::Preview => {}
            }
            self.dismiss_self(cx);
        }

        fn invoke_action(&self, action: BannerAction, cx: &mut Context<Self>) {
            if let BannerSource::WinRt { toast_id, app_id } = self.item.source.clone() {
                let act_type = from_banner_action_kind(action.kind);
                let args = action.arguments;
                cx.background_executor()
                    .spawn(async move {
                        let ran = rf_win::toasts::activate::activate_toast_action(&app_id, &args, act_type);
                        if !ran {
                            let _ = rf_win::toasts::activate::activate_toast(toast_id, &app_id);
                        }
                        rf_win::toasts::listener::remove_one(toast_id);
                    })
                    .detach();
            }
            self.dismiss_self(cx);
        }
    }

    fn severity_badge_color(sev: BannerSeverity) -> Option<Hsla> {
        match sev {
            BannerSeverity::Warning => Some(hsla(0.11, 0.92, 0.58, 1.0)),
            BannerSeverity::Error => Some(hsla(0.98, 0.86, 0.68, 1.0)),
            BannerSeverity::Normal | BannerSeverity::Info => None,
        }
    }

    impl Render for ToastCardView {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let p = Palette::for_window(window);
            let dark = p.dark;
            let fallback = self.glass.as_ref().is_none_or(|g| g.fallback());
            let fill = if self.standalone {
                glass_watch::panel_fill(dark, fallback)
            } else {
                glass_watch::dock_panel_fill(dark, fallback)
            };

            // Smooth Windows 11 entrance ease (170 ms fade + slight slide).
            let (enter_alpha, enter_shift) = if crate::settings::animations() {
                let t = (self.opened_at.elapsed().as_secs_f32() * 1000.0 / ENTER_MS).clamp(0.0, 1.0);
                if t < 1.0 {
                    window.request_animation_frame();
                }
                let eased = 1.0 - (1.0 - t).powi(3);
                (eased, (1.0 - eased) * 10.0)
            } else {
                (1.0, 0.0)
            };

            // Authentic Windows 11 Fluent surface borders & glass controls.
            let card_border = if dark { hsla(0.0, 0.0, 1.0, 0.12) } else { hsla(0.0, 0.0, 0.0, 0.10) };
            let app_text = if dark { hsla(0.0, 0.0, 1.0, 0.88) } else { hsla(0.0, 0.0, 0.0, 0.82) };
            let body_text = if dark { hsla(0.0, 0.0, 1.0, 0.72) } else { hsla(0.0, 0.0, 0.0, 0.68) };
            let icon_btn_hover = if dark { hsla(0.0, 0.0, 1.0, 0.09) } else { hsla(0.0, 0.0, 0.0, 0.06) };
            let icon_btn_active = if dark { hsla(0.0, 0.0, 1.0, 0.14) } else { hsla(0.0, 0.0, 0.0, 0.10) };
            let action_bg = if dark { hsla(0.0, 0.0, 1.0, 0.075) } else { hsla(0.0, 0.0, 0.0, 0.05) };
            let action_hover = if dark { hsla(0.0, 0.0, 1.0, 0.13) } else { hsla(0.0, 0.0, 0.0, 0.09) };
            let action_border = if dark { hsla(0.0, 0.0, 1.0, 0.10) } else { hsla(0.0, 0.0, 0.0, 0.09) };
            let hero_well = if dark { hsla(0.0, 0.0, 0.0, 0.28) } else { hsla(0.0, 0.0, 0.0, 0.05) };
            let whisper_bar = Hsla { a: if self.paused { 0.18 } else { 0.42 }, ..p.accent };

            let key_hover = self.item.key.clone();
            let has_body = !self.item.body.trim().is_empty();
            let has_hero = self.item.has_hero_image;
            let has_actions = !self.item.actions.is_empty();
            let actions_list = self.item.actions.clone();
            let options_open = self.options_open;
            let badge_color = severity_badge_color(self.item.severity);

            let app_icon: AnyElement = match self.icon.clone() {
                Some(im) => img(im).size(px(16.0)).rounded(px(3.0)).object_fit(ObjectFit::Contain).into_any_element(),
                None => Icon::new(L::Bell).size(px(15.0)).text_color(app_text).into_any_element(),
            };

            v_flex()
                .id("toast-card-root")
                .size_full()
                .bg(fill)
                .rounded(px(8.0))
                .border_1()
                .border_color(card_border)
                .overflow_hidden()
                .cursor_pointer()
                .on_hover(move |hovered: &bool, _, cx| {
                    set_card_hovered(&key_hover, *hovered, cx);
                })
                .on_click(cx.listener(|this, _, _, cx| this.activate_self(cx)))
                .on_mouse_down(MouseButton::Right, cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.dismiss_self(cx);
                }))
                .child(
                    v_flex()
                        .flex_1()
                        .w_full()
                        .relative()
                        .left(px(enter_shift))
                        .opacity(enter_alpha)
                        .px(px(16.0))
                        .pt(px(11.0))
                        .pb(px(13.0))
                        // Windows 11 Header Row: [optional !] [16px icon] [App Name] ... [···] [×]
                        .child(
                            h_flex()
                                .w_full()
                                .h(px(24.0))
                                .items_center()
                                .justify_between()
                                .gap(px(8.0))
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .items_center()
                                        .gap(px(8.0))
                                        .when_some(badge_color, |d, col| {
                                            d.child(
                                                div()
                                                    .text_size(px(14.0))
                                                    .font_weight(FontWeight::BOLD)
                                                    .text_color(col)
                                                    .child("!"),
                                            )
                                        })
                                        .child(div().size(px(16.0)).flex_shrink_0().flex().items_center().justify_center().child(app_icon))
                                        .child(
                                            div()
                                                .flex_1()
                                                .min_w_0()
                                                .text_size(px(12.5))
                                                .font_weight(FontWeight::NORMAL)
                                                .text_color(app_text)
                                                .truncate()
                                                .child(self.item.app.clone()),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .flex_shrink_0()
                                        .items_center()
                                        .gap(px(2.0))
                                        .child(
                                            div()
                                                .id("toast-more")
                                                .size(px(26.0))
                                                .rounded(px(5.0))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .cursor_pointer()
                                                .when(options_open, |d| d.bg(icon_btn_hover))
                                                .hover(move |s| s.bg(icon_btn_hover))
                                                .active(move |s| s.bg(icon_btn_active))
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.toggle_options(cx);
                                                }))
                                                .child(Icon::new(L::Ellipsis).size(px(14.0)).text_color(body_text)),
                                        )
                                        .child(
                                            div()
                                                .id("toast-close")
                                                .size(px(26.0))
                                                .rounded(px(5.0))
                                                .flex()
                                                .items_center()
                                                .justify_center()
                                                .cursor_pointer()
                                                .hover(move |s| s.bg(icon_btn_hover))
                                                .active(move |s| s.bg(icon_btn_active))
                                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                .on_click(cx.listener(|this, _, _, cx| {
                                                    cx.stop_propagation();
                                                    this.dismiss_self(cx);
                                                }))
                                                .child(Icon::new(L::X).size(px(13.0)).text_color(body_text)),
                                        ),
                                ),
                        )
                        // Optional inline quick-options row when `···` is clicked (zero focus steal)
                        .when(options_open, |d| {
                            d.child(
                                h_flex()
                                    .w_full()
                                    .mt(px(8.0))
                                    .gap(px(8.0))
                                    .child(
                                        h_flex()
                                            .id("toast-opt-dnd")
                                            .flex_1()
                                            .h(px(30.0))
                                            .px(px(10.0))
                                            .gap(px(6.0))
                                            .rounded(px(5.0))
                                            .border_1()
                                            .border_color(action_border)
                                            .bg(action_bg)
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(action_hover))
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.enable_dnd(cx);
                                            }))
                                            .child(Icon::new(L::BellOff).size(px(13.0)).text_color(app_text))
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(p.text)
                                                    .truncate()
                                                    .child(t!("Rahatsız etmeyin")),
                                            ),
                                    )
                                    .child(
                                        h_flex()
                                            .id("toast-opt-settings")
                                            .flex_1()
                                            .h(px(30.0))
                                            .px(px(10.0))
                                            .gap(px(6.0))
                                            .rounded(px(5.0))
                                            .border_1()
                                            .border_color(action_border)
                                            .bg(action_bg)
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(action_hover))
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                            .on_click(cx.listener(|this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.open_settings(cx);
                                            }))
                                            .child(Icon::new(L::Settings).size(px(13.0)).text_color(app_text))
                                            .child(
                                                div()
                                                    .text_size(px(12.0))
                                                    .font_weight(FontWeight::MEDIUM)
                                                    .text_color(p.text)
                                                    .truncate()
                                                    .child(t!("Bildirim ayarlarını aç")),
                                            ),
                                    ),
                            )
                        })
                        // Title (crisp Windows 11 14.5px SemiBold, wraps cleanly up to 2 lines)
                        .child(
                            div()
                                .w_full()
                                .mt(px(8.0))
                                .text_size(px(14.5))
                                .line_height(px(20.0))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.text)
                                .line_clamp(2)
                                .text_ellipsis()
                                .child(self.item.title.clone()),
                        )
                        // Body (13px Regular, wraps cleanly up to 3 lines)
                        .when(has_body, |d| {
                            d.child(
                                div()
                                    .w_full()
                                    .mt(px(3.0))
                                    .text_size(px(13.0))
                                    .line_height(px(18.5))
                                    .text_color(body_text)
                                    .line_clamp(3)
                                    .text_ellipsis()
                                    .child(self.item.body.clone()),
                            )
                        })
                        // Optional hero / inline preview image (rounded on both box and image!)
                        .when(has_hero, |d| {
                            d.child(
                                div()
                                    .w_full()
                                    .mt(px(10.0))
                                    .h(px(HERO_H))
                                    .rounded(px(6.0))
                                    .overflow_hidden()
                                    .border_1()
                                    .border_color(action_border)
                                    .bg(hero_well)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when_some(self.hero.clone(), |slot, im| {
                                        slot.child(img(im).size_full().rounded(px(5.0)).object_fit(ObjectFit::Contain))
                                    }),
                            )
                        })
                        // Optional Windows 11 split action buttons row
                        .when(has_actions, |d| {
                            d.child(
                                h_flex()
                                    .w_full()
                                    .mt(px(12.0))
                                    .gap(px(8.0))
                                    .children(actions_list.into_iter().enumerate().map(|(ai, act)| {
                                        let label = act.label.clone();
                                        div()
                                            .id(("toast-action", ai))
                                            .flex_1()
                                            .h(px(32.0))
                                            .px(px(12.0))
                                            .rounded(px(5.0))
                                            .border_1()
                                            .border_color(action_border)
                                            .bg(action_bg)
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .text_size(px(13.0))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text)
                                            .cursor_pointer()
                                            .hover(move |s| s.bg(action_hover))
                                            .active(move |s| s.bg(icon_btn_active))
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.stop_propagation();
                                                this.invoke_action(act.clone(), cx);
                                            }))
                                            .child(div().truncate().child(label))
                                    })),
                            )
                        }),
                )
                // Whisper-thin inset bottom expiry hairline (preserves crisp 8px rounded corners)
                .child(
                    div()
                        .w_full()
                        .px(px(12.0))
                        .pb(px(3.0))
                        .child(
                            div()
                                .w_full()
                                .h(px(1.5))
                                .rounded(px(1.0))
                                .overflow_hidden()
                                .child(div().h_full().w(relative(self.progress)).rounded(px(1.0)).bg(whisper_bar)),
                        ),
                )
        }
    }

    // ------------------------------------------------------------------ Overflow Pill HyperGlass View

    struct OverflowPillView {
        hwnd: isize,
        count: usize,
        standalone: bool,
        glass: Option<PopupGlass>,
        _watch: Option<Task<()>>,
    }

    impl OverflowPillView {
        fn on_shown(&mut self, window: &mut Window, cx: &mut Context<Self>) {
            let dark = Palette::for_window(window).dark;
            if self.glass.is_none() && self.hwnd != 0 {
                let g = if self.standalone {
                    PopupGlass::start_panel_thin_rim(self.hwnd, dark, RIM_CAP)
                } else {
                    PopupGlass::start_dock_panel_thin_rim(self.hwnd, dark, RIM_CAP)
                };
                self.glass = Some(g);
                self._watch = Some(glass_watch::watch(cx, |v: &mut Self| v.glass.as_mut()));
            }
            cx.notify();
        }

        fn set_count(&mut self, count: usize, cx: &mut Context<Self>) {
            if self.count != count {
                self.count = count;
                cx.notify();
            }
        }
    }

    impl Render for OverflowPillView {
        fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            let p = Palette::for_window(window);
            let dark = p.dark;
            let fallback = self.glass.as_ref().is_none_or(|g| g.fallback());
            let fill = if self.standalone {
                glass_watch::panel_fill(dark, fallback)
            } else {
                glass_watch::dock_panel_fill(dark, fallback)
            };
            let border = if dark { hsla(0.0, 0.0, 1.0, 0.12) } else { hsla(0.0, 0.0, 0.0, 0.10) };
            let label = t!("+{n} bildirim daha").replace("{n}", &self.count.to_string());

            h_flex()
                .id("toast-overflow-pill")
                .size_full()
                .px(px(14.0))
                .rounded(px(8.0))
                .border_1()
                .border_color(border)
                .bg(fill)
                .items_center()
                .justify_between()
                .cursor_pointer()
                .on_click(|_, _, cx| {
                    let _ = crate::dock::toggle_notifications(cx);
                    cx.defer(dismiss_all);
                })
                .child(
                    h_flex()
                        .gap(px(8.0))
                        .items_center()
                        .child(Icon::new(L::Bell).size(px(13.0)).text_color(p.accent))
                        .child(
                            div()
                                .text_size(px(12.0))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.text)
                                .child(label),
                        ),
                )
                .child(Icon::new(L::ChevronRight).size(px(13.0)).text_color(p.text_secondary))
        }
    }

    #[cfg(test)]
    mod tests {
        use super::{
            ACTIONS_BLOCK_H, BannerAction, BannerActionKind, BannerItem, BannerSeverity, BannerSource,
            CARD_GAP, HERO_BLOCK_H, OPTIONS_BLOCK_H, card_height, compute_card_rects,
        };

        #[test]
        fn card_heights_and_per_card_stack_rects_leave_clean_transparent_gaps() {
            let simple = BannerItem::new(
                "1",
                "Notifications Visualizer",
                "Adaptive Tiles Meeting",
                "Conf Room 2001 / Building 135\n10:00 AM - 10:30 AM",
                BannerSeverity::Error,
                BannerSource::Preview,
                true,
            );
            let rich = BannerItem::new(
                "2",
                "Important Notification Request",
                "Allow important notifications from Notifications Visualizer ?",
                "Line 1\nLine 2\nLine 3",
                BannerSeverity::Error,
                BannerSource::Preview,
                true,
            )
            .with_hero_image(true)
            .with_actions(vec![BannerAction {
                label: "Allow".into(),
                arguments: String::new(),
                kind: BannerActionKind::Foreground,
            }]);

            let h1 = card_height(&simple, false);
            let h2 = card_height(&rich, false);
            assert!(h1 >= 115.0 && h1 <= 130.0, "compact card height {h1}");
            assert_eq!(card_height(&simple, true), h1 + OPTIONS_BLOCK_H);
            assert!(h2 >= h1 + HERO_BLOCK_H + ACTIONS_BLOCK_H, "rich card {h2} > simple {h1}");

            let (rects, ov) = compute_card_rects([0.0, 0.0, 1920.0, 1040.0], 1.0, &[h1, h2], true, false);
            assert_eq!(rects.len(), 2);
            // Bottom card (index 1, newest) sits closest to work bottom; top card sits CARD_GAP above it.
            assert_eq!(rects[1].0.bottom, 1040 - 14);
            assert_eq!(rects[1].0.top - rects[0].0.bottom, CARD_GAP as i32);
            assert!(ov.is_some());
            assert_eq!(rects[0].0.top - ov.unwrap().0.bottom, CARD_GAP as i32);
        }
    }
}

#[cfg(windows)]
pub use win::{LAUNCH_ARG, dismiss_all, open_preview, push_tray_balloon, push_winrt, shutdown};

#[cfg(not(windows))]
pub const LAUNCH_ARG: &str = "--toast-preview";
#[cfg(not(windows))]
pub fn open_preview(_cx: &mut gpui::App) {}
#[cfg(not(windows))]
pub fn dismiss_all(_cx: &mut gpui::App) {}
#[cfg(not(windows))]
pub fn shutdown(_cx: &mut gpui::App) {}
