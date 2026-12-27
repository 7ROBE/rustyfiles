//! Native Fluent / HyperGlass toast notification banner stack for Shell mode (when Explorer is
//! replaced and rustyfiles suppresses Windows' `ShellExperienceHost` grey banners). Renders rich
//! WinRT notifications (with inline/hero preview images, custom app logos, action buttons, and
//! Windows' notification chime) plus legacy System Tray `NIF_INFO` balloons through one stack.
//!
//! ZERO-IDLE OVERHEAD: No window, timer, icon cache, or notification text exists in memory while
//! the queue is empty. The popup window is created lazily on the first banner and destroyed as
//! soon as the last banner expires or is dismissed. Never steals keyboard focus (`WS_EX_NOACTIVATE`
//! + `MA_NOACTIVATE` via `rf_win::snip::place`).

#[cfg(windows)]
mod win {
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use gpui::*;
    use rf_core::desktop::geom::Rect;
    use rf_core::toast_banner::{
        BANNER_WIDTH, BannerAction, BannerActionKind, BannerItem, BannerQueue, BannerSeverity, BannerSource,
        CARD_GAP, EDGE_MARGIN, should_show_banner, stack_origin,
    };
    use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};
    use rf_win::shellhost::ShellMode;
    use rf_win::toasts::activate::ActivationType;
    use rf_win::toasts::db::RichToast;
    use rf_win::tray_wire::notify::BalloonKind;

    use crate::dock::tray_feed::TrayBalloon;
    use crate::t;
    use crate::theme::{self, Palette};

    /// CLI argument (`rustyfiles.exe --toast-preview`) to preview the native toast banner stack.
    pub const LAUNCH_ARG: &str = "--toast-preview";

    const TICK_MS: u64 = 50;
    const OVERFLOW_H: f32 = 30.0;
    const HERO_H: f32 = 136.0;
    const HERO_BLOCK_H: f32 = 144.0;
    const ACTIONS_BLOCK_H: f32 = 38.0;
    const MAX_LOCAL_IMAGE_BYTES: u64 = 8 * 1024 * 1024;

    struct Host {
        window: Option<WindowHandle<ToastStackView>>,
        hwnd: isize,
        preview_standalone: bool,
    }
    impl Global for Host {}

    fn host(cx: &mut App) -> &mut Host {
        if !cx.has_global::<Host>() {
            cx.set_global(Host { window: None, hwnd: 0, preview_standalone: false });
        }
        cx.global_mut::<Host>()
    }

    /// Estimates the deterministic logical height of one banner card so the transparent host
    /// window fits snugly around the stack with zero clipping or dead hit space.
    fn card_height(item: &BannerItem) -> f32 {
        let base = if item.body.trim().is_empty() {
            74.0
        } else {
            let explicit_lines = item.body.lines().filter(|l| !l.trim().is_empty()).count();
            let approx_wrapped: usize = item
                .body
                .lines()
                .filter(|l| !l.trim().is_empty())
                .map(|l| l.chars().count().div_ceil(42).max(1))
                .sum();
            let lines = explicit_lines.max(approx_wrapped).clamp(1, 3);
            match lines {
                1 => 92.0,
                2 => 108.0,
                _ => 124.0,
            }
        };
        let hero = if item.has_hero_image { HERO_BLOCK_H } else { 0.0 };
        let actions = if !item.actions.is_empty() { ACTIONS_BLOCK_H } else { 0.0 };
        base + hero + actions
    }

    fn stack_height(queue: &BannerQueue) -> f32 {
        let items = queue.items();
        if items.is_empty() {
            return 0.0;
        }
        let mut h: f32 = items.iter().map(card_height).sum();
        h += CARD_GAP * (items.len().saturating_sub(1) as f32);
        if queue.overflow() > 0 {
            h += CARD_GAP + OVERFLOW_H;
        }
        h.ceil()
    }

    fn primary_monitor_geometry(height_logical: f32, rtl: bool) -> (Rect, f32, Option<rf_win::desktop::monitors::MonitorInfo>) {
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
        let (lx, ly) = stack_origin(work_logical, BANNER_WIDTH, height_logical, EDGE_MARGIN, rtl);
        let phys = Rect::new(
            (lx * scale).round() as i32,
            (ly * scale).round() as i32,
            ((lx + BANNER_WIDTH) * scale).round() as i32,
            ((ly + height_logical) * scale).round() as i32,
        );
        (phys, scale, mon)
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
        let bgra = crate::dock::icons::load_bgra(&srcs, 48)?;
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

    #[derive(Default)]
    struct MediaAssets {
        icon: Option<Arc<RenderImage>>,
        hero: Option<Arc<RenderImage>>,
    }

    /// Pushes newly arrived rich WinRT notifications onto the native banner stack (Shell mode only,
    /// respecting rustyfiles Do Not Disturb, open Notification panel, and fullscreen games).
    pub fn push_winrt(toasts: Vec<RichToast>, cx: &mut App) {
        if toasts.is_empty() || !in_shell_mode() || crate::dock::notif_state::is_panel_open(cx) {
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
                    push_item(item, MediaAssets::default(), logo_path, hero_path, cx);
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

    /// Pushes a legacy System Tray `NIF_INFO` balloon onto the native banner stack (Shell mode only).
    pub fn push_tray_balloon(balloon: TrayBalloon, cx: &mut App) {
        if !in_shell_mode() || crate::dock::notif_state::is_panel_open(cx) {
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
                push_item(item, MediaAssets { icon, hero: None }, None, None, cx);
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

    /// Opens a standalone visual QA preview (`rustyfiles.exe --toast-preview`) with sample
    /// rich Fluent + Tray Balloon banners so users/agents can inspect the native banner stack directly.
    pub fn open_preview(cx: &mut App) {
        host(cx).preview_standalone = true;
        push_item(
            BannerItem::new(
                "preview:1",
                "rustyfiles",
                "Native Fluent Toast Banners Active",
                "Windows notifications and legacy tray balloons now replace Windows' old grey banners natively.",
                BannerSeverity::Normal,
                BannerSource::Preview,
                false,
            )
            .with_actions(vec![
                BannerAction { label: "Open".into(), arguments: String::new(), kind: BannerActionKind::Foreground },
                BannerAction { label: "Settings".into(), arguments: String::new(), kind: BannerActionKind::Foreground },
            ]),
            MediaAssets::default(),
            None,
            None,
            cx,
        );
        push_item(
            BannerItem::new(
                "preview:2",
                "System Monitor",
                "Low Disk Space Warning",
                "Drive D: has less than 10% free space remaining. Click to open storage cleanup.",
                BannerSeverity::Warning,
                BannerSource::Preview,
                false,
            ),
            MediaAssets::default(),
            None,
            None,
            cx,
        );
    }

    /// Immediately dismisses all visible banners and tears down the popup window.
    pub fn dismiss_all(cx: &mut App) {
        if !cx.has_global::<Host>() {
            return;
        }
        let standalone = host(cx).preview_standalone;
        let window = host(cx).window.take();
        host(cx).hwnd = 0;
        if let Some(w) = window {
            let _ = w.update(cx, |_, window, _| window.remove_window());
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

    fn push_item(
        item: BannerItem,
        media: MediaAssets,
        logo_path: Option<PathBuf>,
        hero_path: Option<PathBuf>,
        cx: &mut App,
    ) {
        if let Some(w) = host(cx).window {
            let ok = w.update(cx, |view, window, cx| {
                view.push(item.clone(), media.icon.clone(), media.hero.clone(), logo_path.clone(), hero_path.clone(), window, cx);
            });
            if ok.is_ok() {
                return;
            }
            host(cx).window = None;
            host(cx).hwnd = 0;
        }

        let mut initial_queue = BannerQueue::new();
        initial_queue.push(item.clone());
        let init_h = stack_height(&initial_queue).max(74.0);
        let rtl = crate::i18n::active().is_rtl();
        let (phys, scale, mon) = primary_monitor_geometry(init_h, rtl);
        let (lx, ly, lw, lh) = crate::shell::cover::logical_bounds(phys, scale);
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

        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(point(px(lx), px(ly)), size(px(lw), px(lh))))),
            display_id,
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

        let first_item = item;
        let first_icon = media.icon;
        let first_hero = media.hero;
        let opened = cx.open_window_sync(opts, move |window, cx| {
            let hwnd = crate::look::window::hwnd_of(window);
            cx.new(|cx| ToastStackView::new(hwnd, first_item, first_icon, first_hero, logo_path, hero_path, cx))
        });

        match opened {
            Ok(w) => {
                let hwnd = w.read_with(cx, |v, _| v.hwnd).unwrap_or(0);
                let _ = w.update(cx, |_, window, cx| {
                    window.on_window_should_close(cx, |_, cx| {
                        cx.defer(dismiss_all);
                        false
                    });
                });
                let h = host(cx);
                h.window = Some(w);
                h.hwnd = hwnd;
                cx.spawn(async move |_| {
                    rf_win::snip::place::prepare_small(hwnd);
                    rf_win::snip::place::place_small(hwnd, phys);
                })
                .detach();
            }
            Err(e) => log::warn!("toast_banners: could not open window: {e:#}"),
        }
    }

    struct ToastStackView {
        hwnd: isize,
        queue: BannerQueue,
        icons: HashMap<String, Arc<RenderImage>>,
        heroes: HashMap<String, Arc<RenderImage>>,
        hovered: bool,
        last_tick: Instant,
        _tick_task: Task<()>,
    }

    impl ToastStackView {
        fn new(
            hwnd: isize,
            first: BannerItem,
            icon: Option<Arc<RenderImage>>,
            hero: Option<Arc<RenderImage>>,
            logo_path: Option<PathBuf>,
            hero_path: Option<PathBuf>,
            cx: &mut Context<Self>,
        ) -> Self {
            let mut queue = BannerQueue::new();
            let mut icons = HashMap::new();
            let mut heroes = HashMap::new();
            let key = first.key.clone();
            if let Some(img) = icon {
                icons.insert(key.clone(), img);
            }
            if let Some(img) = hero {
                heroes.insert(key.clone(), img);
            }
            let app_id_for_icon = match &first.source {
                BannerSource::WinRt { app_id, .. } if !app_id.is_empty() => Some(app_id.clone()),
                _ => None,
            };
            let need_icon = !icons.contains_key(&key);
            let need_hero = !heroes.contains_key(&key) && hero_path.is_some();
            queue.push(first);

            let tick_task = cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(Duration::from_millis(TICK_MS)).await;
                    let keep = this
                        .update(cx, |v, cx| {
                            let now = Instant::now();
                            let dt = now.duration_since(v.last_tick).as_millis() as u64;
                            v.last_tick = now;
                            let expired = v.queue.tick(dt, v.hovered);
                            if !expired.is_empty() {
                                for k in &expired {
                                    v.icons.remove(k);
                                    v.heroes.remove(k);
                                }
                                if v.queue.is_empty() {
                                    cx.defer(dismiss_all);
                                    return false;
                                }
                                v.relayout(cx);
                            }
                            cx.notify();
                            true
                        })
                        .unwrap_or(false);
                    if !keep {
                        break;
                    }
                }
            });

            let this = Self {
                hwnd,
                queue,
                icons,
                heroes,
                hovered: false,
                last_tick: Instant::now(),
                _tick_task: tick_task,
            };
            if need_icon {
                if let Some(lp) = logo_path {
                    this.fetch_local_logo(key.clone(), lp, app_id_for_icon, cx);
                } else if let Some(aid) = app_id_for_icon {
                    this.fetch_app_icon(key.clone(), aid, cx);
                }
            }
            if need_hero && let Some(hp) = hero_path {
                this.fetch_hero_image(key, hp, cx);
            }
            this
        }

        fn fetch_app_icon(&self, key: String, app_id: String, cx: &mut Context<Self>) {
            cx.spawn(async move |this, cx| {
                let loaded = cx.background_executor().spawn(async move { load_winrt_app_icon(&app_id) }).await;
                if let Some(img) = loaded {
                    let _ = this.update(cx, |v, cx| {
                        if v.queue.items().iter().any(|i| i.key == key) {
                            v.icons.insert(key, img);
                            cx.notify();
                        }
                    });
                }
            })
            .detach();
        }

        fn fetch_local_logo(&self, key: String, path: PathBuf, fallback_app_id: Option<String>, cx: &mut Context<Self>) {
            cx.spawn(async move |this, cx| {
                let loaded = cx
                    .background_executor()
                    .spawn(async move {
                        load_local_image(&path, 96, 96)
                            .or_else(|| fallback_app_id.as_deref().and_then(load_winrt_app_icon))
                    })
                    .await;
                if let Some(img) = loaded {
                    let _ = this.update(cx, |v, cx| {
                        if v.queue.items().iter().any(|i| i.key == key) {
                            v.icons.insert(key, img);
                            cx.notify();
                        }
                    });
                }
            })
            .detach();
        }

        fn fetch_hero_image(&self, key: String, path: PathBuf, cx: &mut Context<Self>) {
            cx.spawn(async move |this, cx| {
                let loaded = cx.background_executor().spawn(async move { load_local_image(&path, 680, 320) }).await;
                if let Some(img) = loaded {
                    let _ = this.update(cx, |v, cx| {
                        if v.queue.items().iter().any(|i| i.key == key) {
                            v.heroes.insert(key, img);
                            cx.notify();
                        }
                    });
                }
            })
            .detach();
        }

        #[allow(clippy::too_many_arguments)]
        fn push(
            &mut self,
            item: BannerItem,
            icon: Option<Arc<RenderImage>>,
            hero: Option<Arc<RenderImage>>,
            logo_path: Option<PathBuf>,
            hero_path: Option<PathBuf>,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) {
            let key = item.key.clone();
            let app_id = match &item.source {
                BannerSource::WinRt { app_id, .. } if !app_id.is_empty() => Some(app_id.clone()),
                _ => None,
            };
            if !self.queue.push(item) {
                return;
            }
            if let Some(img) = icon {
                self.icons.insert(key.clone(), img);
            } else if let Some(lp) = logo_path {
                self.fetch_local_logo(key.clone(), lp, app_id, cx);
            } else if let Some(aid) = app_id {
                self.fetch_app_icon(key.clone(), aid, cx);
            }
            if let Some(img) = hero {
                self.heroes.insert(key.clone(), img);
            } else if let Some(hp) = hero_path {
                self.fetch_hero_image(key, hp, cx);
            }
            // Drop cached images for banners evicted by the 3-card cap.
            self.icons.retain(|k, _| self.queue.items().iter().any(|i| i.key == *k));
            self.heroes.retain(|k, _| self.queue.items().iter().any(|i| i.key == *k));
            let h = stack_height(&self.queue).max(74.0);
            window.resize(size(px(BANNER_WIDTH), px(h)));
            self.relayout(cx);
            cx.notify();
        }

        fn dismiss_one(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
            self.queue.dismiss(key);
            self.icons.remove(key);
            self.heroes.remove(key);
            if self.queue.is_empty() {
                cx.defer(dismiss_all);
                return;
            }
            let h = stack_height(&self.queue).max(74.0);
            window.resize(size(px(BANNER_WIDTH), px(h)));
            self.relayout(cx);
            cx.notify();
        }

        fn activate_item(&mut self, key: &str, source: BannerSource, window: &mut Window, cx: &mut Context<Self>) {
            match source {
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
            self.dismiss_one(key, window, cx);
        }

        fn invoke_action(
            &mut self,
            key: &str,
            source: BannerSource,
            action: BannerAction,
            window: &mut Window,
            cx: &mut Context<Self>,
        ) {
            if let BannerSource::WinRt { toast_id, app_id } = source {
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
            self.dismiss_one(key, window, cx);
        }

        fn relayout(&self, cx: &mut Context<Self>) {
            let h = stack_height(&self.queue).max(74.0);
            let rtl = crate::i18n::active().is_rtl();
            let (phys, _, _) = primary_monitor_geometry(h, rtl);
            let hwnd = self.hwnd;
            cx.spawn(async move |_, _| {
                rf_win::snip::place::place_small(hwnd, phys);
            })
            .detach();
        }
    }

    fn severity_style(sev: BannerSeverity, p: &Palette) -> (Hsla, L) {
        match sev {
            BannerSeverity::Normal => (p.accent, L::Bell),
            BannerSeverity::Info => (p.accent, L::Info),
            BannerSeverity::Warning => (hsla(0.10, 0.92, 0.56, 1.0), L::TriangleAlert),
            BannerSeverity::Error => (p.danger, L::CircleAlert),
        }
    }

    impl Render for ToastStackView {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let p = Palette::for_window(window);
            let dark = p.dark;
            let black = theme::black_popups();

            let card_bg = if black {
                hsla(0.0, 0.0, 0.06, 0.98)
            } else if dark {
                hsla(0.0, 0.0, 0.11, 0.94)
            } else {
                hsla(0.0, 0.0, 0.98, 0.95)
            };
            let card_border = if dark { hsla(0.0, 0.0, 1.0, 0.15) } else { hsla(0.0, 0.0, 0.0, 0.12) };
            let card_hover = if dark { hsla(0.0, 0.0, 0.15, 0.96) } else { hsla(0.0, 0.0, 1.0, 0.98) };
            let icon_well = if dark { hsla(0.0, 0.0, 1.0, 0.08) } else { hsla(0.0, 0.0, 0.0, 0.06) };
            let hero_well = if dark { hsla(0.0, 0.0, 0.05, 0.90) } else { hsla(0.0, 0.0, 0.0, 0.06) };
            let close_hover = if dark { hsla(0.0, 0.0, 1.0, 0.12) } else { hsla(0.0, 0.0, 0.0, 0.08) };
            let action_bg = if dark { hsla(0.0, 0.0, 1.0, 0.09) } else { hsla(0.0, 0.0, 0.0, 0.06) };
            let action_hover = if dark { hsla(0.0, 0.0, 1.0, 0.16) } else { hsla(0.0, 0.0, 0.0, 0.11) };
            let track_bg = if dark { hsla(0.0, 0.0, 1.0, 0.08) } else { hsla(0.0, 0.0, 0.0, 0.07) };

            let overflow = self.queue.overflow();
            let hovered = self.hovered;

            let cards = self.queue.items().iter().enumerate().map(|(ix, item)| {
                let (accent, fallback_icon) = severity_style(item.severity, &p);
                let h = card_height(item);
                let progress = item.progress();
                let key_click = item.key.clone();
                let key_close = item.key.clone();
                let key_rclick = item.key.clone();
                let source = item.source.clone();
                let source_for_actions = item.source.clone();
                let icon_img = self.icons.get(&item.key).cloned();
                let hero_img = self.heroes.get(&item.key).cloned();
                let has_body = !item.body.trim().is_empty();
                let has_hero = item.has_hero_image;
                let has_actions = !item.actions.is_empty();
                let actions_list = item.actions.clone();
                let key_for_actions = item.key.clone();
                let bar_color = if hovered { Hsla { a: 0.45, ..accent } } else { Hsla { a: 0.85, ..accent } };

                let icon_el: AnyElement = match icon_img {
                    Some(im) => img(im).size(px(24.0)).rounded(px(5.0)).object_fit(ObjectFit::Contain).into_any_element(),
                    None => Icon::new(fallback_icon).size(px(16.0)).text_color(accent).into_any_element(),
                };

                v_flex()
                    .id(("toast-card", ix))
                    .w_full()
                    .h(px(h))
                    .rounded(px(12.0))
                    .border_1()
                    .border_color(card_border)
                    .bg(card_bg)
                    .overflow_hidden()
                    .cursor_pointer()
                    .hover(move |s| s.bg(card_hover))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.activate_item(&key_click, source.clone(), window, cx);
                    }))
                    .on_mouse_down(MouseButton::Right, cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.dismiss_one(&key_rclick, window, cx);
                    }))
                    // Top content row (accent pill + app icon + header/title/body)
                    .child(
                        h_flex()
                            .flex_1()
                            .min_h_0()
                            .w_full()
                            .pl(px(8.0))
                            .items_center()
                            .child(div().w(px(3.0)).h(px(38.0)).rounded(px(2.0)).bg(accent))
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .h_full()
                                    .pl(px(10.0))
                                    .pr(px(11.0))
                                    .py(px(9.0))
                                    .gap(px(10.0))
                                    .items_start()
                                    .child(
                                        div()
                                            .size(px(34.0))
                                            .mt(px(2.0))
                                            .flex_shrink_0()
                                            .rounded(px(8.0))
                                            .bg(icon_well)
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .child(icon_el),
                                    )
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .gap(px(2.0))
                                            .child(
                                                h_flex()
                                                    .w_full()
                                                    .items_center()
                                                    .justify_between()
                                                    .gap(px(6.0))
                                                    .child(
                                                        h_flex()
                                                            .min_w_0()
                                                            .gap(px(6.0))
                                                            .items_center()
                                                            .child(
                                                                div()
                                                                    .text_size(px(11.5))
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .text_color(p.text_secondary)
                                                                    .truncate()
                                                                    .child(item.app.clone()),
                                                            )
                                                            .child(
                                                                div()
                                                                    .text_size(px(10.5))
                                                                    .text_color(Hsla { a: 0.65, ..p.text_secondary })
                                                                    .child(format!("· {}", t!("şimdi"))),
                                                            ),
                                                    )
                                                    .child(
                                                        div()
                                                            .id(("toast-close", ix))
                                                            .size(px(22.0))
                                                            .flex_shrink_0()
                                                            .rounded(px(5.0))
                                                            .flex()
                                                            .items_center()
                                                            .justify_center()
                                                            .cursor_pointer()
                                                            .hover(move |s| s.bg(close_hover))
                                                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                                cx.stop_propagation();
                                                                this.dismiss_one(&key_close, window, cx);
                                                            }))
                                                            .child(Icon::new(L::X).size(px(12.0)).text_color(p.text_secondary)),
                                                    ),
                                            )
                                            .child(
                                                div()
                                                    .w_full()
                                                    .text_size(px(13.0))
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(p.text)
                                                    .truncate()
                                                    .child(item.title.clone()),
                                            )
                                            .when(has_body, |d| {
                                                d.child(
                                                    div()
                                                        .w_full()
                                                        .text_size(px(12.0))
                                                        .line_height(px(16.0))
                                                        .text_color(p.text_secondary)
                                                        .overflow_hidden()
                                                        .child(item.body.clone()),
                                                )
                                            }),
                                    ),
                            ),
                    )
                    // Optional hero / inline preview image (e.g. HyperSnip screenshot preview)
                    .when(has_hero, |d| {
                        d.child(
                            div()
                                .w_full()
                                .px(px(11.0))
                                .pb(px(8.0))
                                .child(
                                    div()
                                        .w_full()
                                        .h(px(HERO_H))
                                        .rounded(px(8.0))
                                        .overflow_hidden()
                                        .border_1()
                                        .border_color(card_border)
                                        .bg(hero_well)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .when_some(hero_img, |slot, im| {
                                            slot.child(img(im).size_full().object_fit(ObjectFit::Contain))
                                        }),
                                ),
                        )
                    })
                    // Optional inline action buttons row (up to 2 crisp Fluent pills)
                    .when(has_actions, |d| {
                        d.child(
                            h_flex()
                                .w_full()
                                .px(px(11.0))
                                .pb(px(8.0))
                                .gap(px(8.0))
                                .children(actions_list.into_iter().enumerate().map(|(ai, act)| {
                                    let label = act.label.clone();
                                    let k = key_for_actions.clone();
                                    let src = source_for_actions.clone();
                                    div()
                                        .id(("toast-action", ix * 4 + ai))
                                        .flex_1()
                                        .h(px(28.0))
                                        .px(px(10.0))
                                        .rounded(px(6.0))
                                        .border_1()
                                        .border_color(card_border)
                                        .bg(action_bg)
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_size(px(12.0))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(p.text)
                                        .cursor_pointer()
                                        .hover(move |s| s.bg(action_hover))
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            cx.stop_propagation();
                                            this.invoke_action(&k, src.clone(), act.clone(), window, cx);
                                        }))
                                        .child(div().truncate().child(label))
                                })),
                        )
                    })
                    // Thin inset auto-dismiss progress pill along the bottom edge
                    .child(
                        div()
                            .w_full()
                            .px(px(10.0))
                            .pb(px(5.0))
                            .child(
                                div()
                                    .w_full()
                                    .h(px(2.5))
                                    .rounded(px(2.0))
                                    .overflow_hidden()
                                    .bg(track_bg)
                                    .child(div().h_full().w(relative(progress)).rounded(px(2.0)).bg(bar_color)),
                            ),
                    )
            });

            v_flex()
                .id("toast-banner-stack")
                .size_full()
                .justify_end()
                .gap(px(CARD_GAP))
                .on_hover(cx.listener(|this, is_hovered: &bool, _, cx| {
                    this.hovered = *is_hovered;
                    this.last_tick = Instant::now();
                    cx.notify();
                }))
                .when(overflow > 0, |d| {
                    let label = t!("+{n} bildirim daha").replace("{n}", &overflow.to_string());
                    d.child(
                        h_flex()
                            .id("toast-overflow-pill")
                            .w_full()
                            .h(px(OVERFLOW_H))
                            .px(px(12.0))
                            .rounded(px(9.0))
                            .border_1()
                            .border_color(card_border)
                            .bg(card_bg)
                            .items_center()
                            .justify_between()
                            .cursor_pointer()
                            .hover(move |s| s.bg(card_hover))
                            .on_click(|_, _, cx| {
                                let _ = crate::dock::toggle_notifications(cx);
                                cx.defer(dismiss_all);
                            })
                            .child(
                                h_flex()
                                    .gap(px(6.0))
                                    .items_center()
                                    .child(Icon::new(L::Bell).size(px(13.0)).text_color(p.accent))
                                    .child(
                                        div()
                                            .text_size(px(11.5))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(p.text)
                                            .child(label),
                                    ),
                            )
                            .child(Icon::new(L::ChevronRight).size(px(13.0)).text_color(p.text_secondary)),
                    )
                })
                .children(cards)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::{
            ACTIONS_BLOCK_H, BannerAction, BannerActionKind, BannerItem, BannerQueue, BannerSeverity, BannerSource,
            CARD_GAP, HERO_BLOCK_H, card_height, stack_height,
        };

        #[test]
        fn card_and_stack_heights_grow_deterministically_with_content_hero_and_actions() {
            let mut q = BannerQueue::new();
            let short = BannerItem::new("1", "App", "Hi", "", BannerSeverity::Normal, BannerSource::Preview, true);
            assert_eq!(card_height(&short), 74.0);
            q.push(short);
            assert_eq!(stack_height(&q), 74.0);

            let rich = BannerItem::new(
                "2",
                "HyperSnip",
                "Copied",
                "1920x1080\nClick to edit",
                BannerSeverity::Normal,
                BannerSource::Preview,
                true,
            )
            .with_hero_image(true)
            .with_actions(vec![BannerAction {
                label: "Edit".into(),
                arguments: "edit".into(),
                kind: BannerActionKind::Foreground,
            }]);
            assert_eq!(card_height(&rich), 108.0 + HERO_BLOCK_H + ACTIONS_BLOCK_H);
            q.push(rich);
            assert_eq!(stack_height(&q), 74.0 + CARD_GAP + 108.0 + HERO_BLOCK_H + ACTIONS_BLOCK_H);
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
