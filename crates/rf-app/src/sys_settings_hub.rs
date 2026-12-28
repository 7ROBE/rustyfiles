//! Native HyperGlass Windows System Settings Hub (`rf-app`, Milestone 9 — Drop 9A).
//!
//! Standalone, natively draggable (`rf_ui::title_bar::window_options`) HyperGlass window replacing
//! Microsoft's Windows Settings app (`ms-settings:`, `Win+I`, Start Settings gear, `Win+X` system
//! links, Control Centre detail links, and Desktop right-click Display/Personalize) while keeping
//! an explicit **"Open in Windows Settings"** escape hatch on every page and a toggle
//! (`Settings::shell_own_sys_settings`, default on) to revert at any time.
//!
//! **Drop 9A pages:**
//! - **Display (`display`):** Interactive multi-monitor drag-and-drop layout canvas with magnetic
//!   edge snapping & Apply Layout, primary display switcher, live Resolution & Refresh Rate (Hz)
//!   pickers, live per-monitor DPI Scaling, Orientation, HDR toggle, Night Light toggle + Kelvin
//!   presets, and an automatic **15-second "Keep changes / Revert"** safety banner.
//! - **Sound (`sound`):** Output & Input device switching (default + communications default), live
//!   sample-rate/bit-depth badges, interactive volume step/bar & mute controls, and full per-app
//!   **Volume Mixer** with mute toggles and level adjustments.
//! - **Power (`power`):** Active Windows Power Plan switcher, live battery / AC status pill, and
//!   AC/DC Screen-off & Sleep timeout pickers.
//! - **Personalization (`personalization`):** Apps & System Dark/Light theme switches, Transparency
//!   effects toggle, Windows Accent color palette + Titlebar accent switch, and live Wallpaper
//!   file browser & Fit mode selector (`Fill`/`Fit`/`Stretch`/`Tile`/`Center`/`Span`).
//! - **Drop 9B previews** (**Apps**, **Storage**, **Network**, **Time & Language**) appear in the
//!   sidebar with quick jump actions to Windows Settings until Drop 9B ships their native views.

use std::path::PathBuf;
use std::time::Duration;

use gpui::*;
use rf_ui::input::{InputEvent, InputState};
use rf_ui::tokens::{caption, icon, space, typography};
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};
use rf_win::sys_settings::{
    self, DisplayOrientation, DisplaySnapshot, MonitorConfig, PersonalizationSnapshot, PowerSnapshot,
    SoundSnapshot, WallpaperFit,
};
use rf_win::sysstatus::nightlight::{self, NightLightState};

use crate::t;
use crate::theme::{self, Palette};

pub const LAUNCH_ARG: &str = "--sys-settings";
pub const PAGE_ARG_PREFIX: &str = "--sys-settings=";

/// Categories shown in the left sidebar of the HyperGlass Windows Settings Hub.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SettingsPage {
    Display,
    Sound,
    Power,
    Personalization,
    Apps,
    Storage,
    Network,
    DateTime,
}

impl SettingsPage {
    pub const ALL: [Self; 8] = [
        Self::Display,
        Self::Sound,
        Self::Power,
        Self::Personalization,
        Self::Apps,
        Self::Storage,
        Self::Network,
        Self::DateTime,
    ];

    pub fn slug(self) -> &'static str {
        match self {
            Self::Display => "display",
            Self::Sound => "sound",
            Self::Power => "power",
            Self::Personalization => "personalization",
            Self::Apps => "apps",
            Self::Storage => "storage",
            Self::Network => "network",
            Self::DateTime => "datetime",
        }
    }

    pub fn from_slug(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "sound" | "audio" | "mixer" | "apps-volume" => Self::Sound,
            "power" | "powersleep" | "battery" | "batterysaver" => Self::Power,
            "personalization" | "themes" | "colors" | "background" => Self::Personalization,
            "apps" | "appsfeatures" | "defaultapps" => Self::Apps,
            "storage" | "storagesense" => Self::Storage,
            "network" | "wifi" | "network-wifi" | "ethernet" | "bluetooth" => Self::Network,
            "datetime" | "dateandtime" | "regionlanguage" => Self::DateTime,
            _ => Self::Display,
        }
    }

    /// Maps an incoming `ms-settings:...` URI to a hub page if handled by the HyperGlass Settings Hub.
    /// Returns `None` for URIs we intentionally leave to Windows Settings (Windows Update, Privacy,
    /// Accounts, Notifications, Bluetooth pairing, etc.).
    pub fn from_ms_settings_uri(uri: &str) -> Option<Self> {
        let rest = uri.trim().strip_prefix("ms-settings:")?;
        let key = rest.split(['?', '/']).next().unwrap_or("").to_ascii_lowercase();
        match key.as_str() {
            "" | "home" | "display" | "nightlight" | "screenrotation" | "display-advanced" | "display-advancedgraphics" => Some(Self::Display),
            "sound" | "apps-volume" | "sound-devices" => Some(Self::Sound),
            "powersleep" | "batterysaver" | "batterysaver-settings" | "batterysaver-usagedetails" => Some(Self::Power),
            "personalization"
            | "personalization-background"
            | "personalization-colors"
            | "themes"
            | "colors"
            | "lockscreen" => Some(Self::Personalization),
            _ => None,
        }
    }

    /// Canonical `ms-settings:` URI for the **"Open in Windows Settings"** escape hatch button.
    pub fn windows_uri(self) -> &'static str {
        match self {
            Self::Display => "ms-settings:display",
            Self::Sound => "ms-settings:sound",
            Self::Power => "ms-settings:powersleep",
            Self::Personalization => "ms-settings:personalization",
            Self::Apps => "ms-settings:appsfeatures",
            Self::Storage => "ms-settings:storagesense",
            Self::Network => "ms-settings:network",
            Self::DateTime => "ms-settings:dateandtime",
        }
    }

    pub fn icon(self) -> L {
        match self {
            Self::Display => L::Monitor,
            Self::Sound => L::Volume2,
            Self::Power => L::Zap,
            Self::Personalization => L::Palette,
            Self::Apps => L::AppWindow,
            Self::Storage => L::HardDrive,
            Self::Network => L::Wifi,
            Self::DateTime => L::Clock,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Display => t!("Ekran"),
            Self::Sound => t!("Ses"),
            Self::Power => t!("Güç ve uyku"),
            Self::Personalization => t!("Kişiselleştirme"),
            Self::Apps => t!("Uygulamalar"),
            Self::Storage => t!("Depolama"),
            Self::Network => t!("Ağ ve İnternet"),
            Self::DateTime => t!("Saat ve dil"),
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Self::Display => t!("Monitörler, çözünürlük, yenileme hızı, ölçek, HDR ve Gece ışığı"),
            Self::Sound => t!("Çıkış ve giriş cihazları, biçim ve uygulama ses karıştırıcısı"),
            Self::Power => t!("Güç planları, pil durumu ve ekran/uyku zaman aşımı"),
            Self::Personalization => t!("Koyu/Açık mod, saydamlık, vurgu rengi ve duvar kağıdı"),
            Self::Apps => t!("Yüklü uygulamalar ve varsayılan uygulamalar (Drop 9B'de geliyor)"),
            Self::Storage => t!("Disk kullanımı ve depolama temizliği (Drop 9B'de geliyor)"),
            Self::Network => t!("Wi-Fi, Ethernet, DNS ve Proxy ayarları (Drop 9B'de geliyor)"),
            Self::DateTime => t!("Tarih, saat dilimi ve bölge ayarları (Drop 9B'de geliyor)"),
        }
    }

    /// Whether Drop 9A implements this page natively inside the hub (vs. Drop 9B bridge card).
    pub fn is_native(self) -> bool {
        matches!(self, Self::Display | Self::Sound | Self::Power | Self::Personalization)
    }

    fn search_keywords(self) -> &'static str {
        match self {
            Self::Display => "display ekran monitor resolution çözünürlük hz refresh scale dpi hdr night light gece ışığı rotation orientation",
            Self::Sound => "sound ses audio volume mixer karıştırıcı output input mic mikrofon speaker headphones kulaklık",
            Self::Power => "power güç sleep uyku battery pil plan scheme timeout ekran kapanma",
            Self::Personalization => "personalization kişiselleştirme theme tema dark light koyu açık accent vurgu renk transparency saydamlık wallpaper duvar kağıdı",
            Self::Apps => "apps uygulamalar uninstall kaldır default varsayılan",
            Self::Storage => "storage depolama disk cleanup temizlik",
            Self::Network => "network ağ wifi ethernet dns proxy vpn internet",
            Self::DateTime => "date time saat tarih language dil region bölge",
        }
    }
}

/// Parses `--sys-settings` or `--sys-settings=<page>` from argv[1].
pub fn parse_launch_arg(arg: Option<&str>) -> Option<SettingsPage> {
    let a = arg?;
    if a == LAUNCH_ARG {
        return Some(SettingsPage::Display);
    }
    a.strip_prefix(PAGE_ARG_PREFIX).map(SettingsPage::from_slug)
}

/// Returns `true` when the user wants RustyFiles' native HyperGlass Windows Settings Hub
/// instead of Microsoft's Windows Settings app (`Settings::shell_own_sys_settings`).
pub fn enabled_in_settings() -> bool {
    crate::settings::Settings::load_raw().shell_own_sys_settings
}

/// Spawns a standalone `--sys-settings=<page>` HyperGlass Settings Hub process (used from
/// background threads or the dock process when intercepting `ms-settings:` URIs).
pub fn spawn_for_page(page: SettingsPage) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    rf_win::look::win::allow_any_foreground();
    std::process::Command::new(exe)
        .arg(format!("{PAGE_ARG_PREFIX}{}", page.slug()))
        .spawn()
        .is_ok()
}

/// Attempts to route a `ms-settings:` URI to the native HyperGlass Settings Hub when
/// `shell_own_sys_settings` is enabled. Returns `true` if handled natively.
pub fn try_handle_uri(uri: &str) -> bool {
    if !enabled_in_settings() {
        return false;
    }
    let Some(page) = SettingsPage::from_ms_settings_uri(uri) else {
        return false;
    };
    spawn_for_page(page)
}

/// Explicitly opens Microsoft's real Windows Settings app for a URI, bypassing hub interception.
pub fn open_in_windows_settings(uri: &'static str) {
    crate::dock::panel_parts::open_windows_uri(uri);
}

// ============================================================================ Window management

struct ActiveHub {
    window: AnyWindowHandle,
    view: Entity<SysSettingsHub>,
}
impl Global for ActiveHub {}

pub fn close(cx: &mut App) {
    let Some(win) = cx.try_global::<ActiveHub>().map(|a| a.window) else { return };
    cx.remove_global::<ActiveHub>();
    let _ = win.update(cx, |_, window, _| window.remove_window());
}

/// Opens (or focuses & navigates) the standalone draggable HyperGlass Windows Settings Hub.
pub fn open_page(page: SettingsPage, cx: &mut App) {
    if let Some(active) = cx.try_global::<ActiveHub>() {
        let win = active.window;
        let view = active.view.clone();
        let navigated = win
            .update(cx, |_, window, cx| {
                let hwnd = crate::look::window::hwnd_of(window);
                if hwnd != 0 {
                    rf_win::window::bring_to_front(hwnd);
                }
                window.activate_window();
                view.update(cx, |v, cx| v.select_page(page, cx));
            })
            .is_ok();
        if navigated {
            return;
        }
        cx.remove_global::<ActiveHub>();
    }

    let display = cx
        .active_window()
        .and_then(|w| w.update(cx, |_, w, cx| w.display(cx).map(|d| d.id())).ok())
        .flatten()
        .or_else(|| cx.primary_display().map(|d| d.id()));

    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(display, size(px(1040.), px(720.)), cx))),
        display_id: display,
        window_min_size: Some(size(px(820.), px(560.))),
        window_background: crate::theme::properties_material(),
        ..rf_ui::title_bar::window_options()
    };

    let mut view_handle: Option<Entity<SysSettingsHub>> = None;
    match rf_ui::root::open(opts, cx, |window, cx| {
        let hwnd = crate::look::window::hwnd_of(window);
        if hwnd != 0 {
            crate::glass::keep_out_of_capture(hwnd);
            rf_win::window::bring_to_front(hwnd);
        }
        let ent = cx.new(|cx| SysSettingsHub::new(page, window, cx));
        view_handle = Some(ent.clone());
        ent
    }) {
        Ok((win, _)) => {
            if let Some(view) = view_handle {
                cx.set_global(ActiveHub { window: win, view });
            }
        }
        Err(e) => log::warn!("sys_settings_hub: could not open window: {e:#}"),
    }
}

fn title_bar_width(viewport_w: Pixels, rem: Pixels) -> Pixels {
    let controls = caption::START + caption::BUTTON * 3.;
    (viewport_w - controls - space::LG.to_pixels(rem)).max(caption::MIN_TITLE)
}

// ============================================================================ Preset constants

const TIMEOUT_OPTIONS: &[(u32, &str)] = &[
    (1, "1 min"),
    (3, "3 min"),
    (5, "5 min"),
    (10, "10 min"),
    (15, "15 min"),
    (30, "30 min"),
    (60, "1 hr"),
    (0, "Never"),
];

const ACCENT_PRESETS: &[(u32, &str)] = &[
    (0x0078D4, "Windows Blue"),
    (0x3B82F6, "Electric Blue"),
    (0x6366F1, "Indigo"),
    (0x8B5CF6, "Violet"),
    (0xEC4899, "Rose"),
    (0xEF4444, "Crimson"),
    (0xF97316, "Tangerine"),
    (0xEAB308, "Amber"),
    (0x22C55E, "Emerald"),
    (0x14B8A6, "Teal"),
    (0x06B6D4, "Cyan"),
    (0x64748B, "Slate"),
];

const NIGHT_LIGHT_PRESETS: &[(u32, &str)] = &[
    (5500, "Mild (5500K)"),
    (4500, "Warm (4500K)"),
    (3400, "Cozy (3400K)"),
    (2400, "Deep (2400K)"),
    (1600, "Candle (1600K)"),
];

// ============================================================================ View State

struct PendingDisplayConfirm {
    snapshot: DisplaySnapshot,
    seconds_left: u8,
    generation: u64,
}

#[derive(Clone, Debug)]
struct CanvasDrag {
    monitor_idx: usize,
    start_mouse: Point<Pixels>,
    orig_x: i32,
    orig_y: i32,
    px_per_desktop_px: f32,
}

struct SysSettingsHub {
    page: SettingsPage,
    search_input: Entity<InputState>,
    search_query: String,
    user_label: String,
    host_label: String,
    status_banner: Option<(String, bool)>,

    // Display state
    displays: Vec<MonitorConfig>,
    selected_display: usize,
    /// Staged `(gdi_name, x, y)` positions while arranging monitors on the canvas.
    staged_positions: Vec<(String, i32, i32)>,
    layout_dirty: bool,
    canvas_drag: Option<CanvasDrag>,
    night_light: NightLightState,
    display_confirm: Option<PendingDisplayConfirm>,
    confirm_gen: u64,

    // Sound state
    sound: SoundSnapshot,

    // Power state
    power: PowerSnapshot,

    // Personalization state
    pers: PersonalizationSnapshot,

    // Loading flags & window chrome
    loading: bool,
    focus: FocusHandle,
    frame_dark: Option<bool>,
    acrylic_seen: bool,
    glass: crate::glass_watch::WindowGlass,
    _subs: Vec<Subscription>,
}

impl SysSettingsHub {
    fn new(page: SettingsPage, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Ayarlarda ara…")));
        let sub = cx.subscribe(&search_input, |this, state, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.search_query = state.read(cx).value().trim().to_string();
                cx.notify();
            }
        });

        window.on_window_should_close(cx, |_, cx| {
            if cx.has_global::<ActiveHub>() {
                cx.remove_global::<ActiveHub>();
            }
            true
        });
        window.focus(&focus, cx);
        window.activate_window();

        let user_label = std::env::var("USERNAME").unwrap_or_else(|_| "User".into());
        let host_label = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows PC".into());

        let mut hub = Self {
            page,
            search_input,
            search_query: String::new(),
            user_label,
            host_label,
            status_banner: None,
            displays: Vec::new(),
            selected_display: 0,
            staged_positions: Vec::new(),
            layout_dirty: false,
            canvas_drag: None,
            night_light: NightLightState::default(),
            display_confirm: None,
            confirm_gen: 0,
            sound: SoundSnapshot::default(),
            power: PowerSnapshot::default(),
            pers: PersonalizationSnapshot::default(),
            loading: true,
            focus,
            frame_dark: None,
            acrylic_seen: crate::theme::properties_acrylic(),
            glass: Default::default(),
            _subs: vec![sub],
        };
        hub.refresh_active_page(cx);
        hub
    }

    fn select_page(&mut self, page: SettingsPage, cx: &mut Context<Self>) {
        self.page = page;
        self.status_banner = None;
        self.refresh_active_page(cx);
        cx.notify();
    }

    fn set_status(&mut self, msg: impl Into<String>, is_err: bool, cx: &mut Context<Self>) {
        self.status_banner = Some((msg.into(), is_err));
        cx.notify();
    }

    fn refresh_active_page(&mut self, cx: &mut Context<Self>) {
        self.loading = true;
        let page = self.page;
        cx.spawn(async move |this, cx| {
            match page {
                SettingsPage::Display => {
                    let (displays, nl) = cx
                        .background_executor()
                        .spawn(async { (sys_settings::read_displays(), nightlight::read()) })
                        .await;
                    let _ = this.update(cx, |me, cx| {
                        me.staged_positions = displays.iter().map(|m| (m.gdi_name.clone(), m.x, m.y)).collect();
                        me.displays = displays;
                        me.layout_dirty = false;
                        if me.selected_display >= me.displays.len() {
                            me.selected_display = 0;
                        }
                        me.night_light = nl;
                        me.loading = false;
                        cx.notify();
                    });
                }
                SettingsPage::Sound => {
                    let sound = cx.background_executor().spawn(async { sys_settings::read_sound_snapshot() }).await;
                    let _ = this.update(cx, |me, cx| {
                        me.sound = sound;
                        me.loading = false;
                        cx.notify();
                    });
                }
                SettingsPage::Power => {
                    let power = cx.background_executor().spawn(async { sys_settings::read_power_snapshot() }).await;
                    let _ = this.update(cx, |me, cx| {
                        me.power = power;
                        me.loading = false;
                        cx.notify();
                    });
                }
                SettingsPage::Personalization => {
                    let pers = cx.background_executor().spawn(async { sys_settings::read_personalization() }).await;
                    let _ = this.update(cx, |me, cx| {
                        me.pers = pers;
                        me.loading = false;
                        cx.notify();
                    });
                }
                _ => {
                    let _ = this.update(cx, |me, cx| {
                        me.loading = false;
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    // ------------------------------------------------------------------ Display actions

    fn start_display_confirm(&mut self, snap: DisplaySnapshot, cx: &mut Context<Self>) {
        self.confirm_gen = self.confirm_gen.wrapping_add(1);
        let generation = self.confirm_gen;
        self.display_confirm = Some(PendingDisplayConfirm {
            snapshot: snap,
            seconds_left: 15,
            generation,
        });
        cx.notify();

        cx.spawn(async move |this, cx| {
            for remaining in (0..15u8).rev() {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                let still_active = this
                    .update(cx, |me, cx| {
                        let Some(ref mut pending) = me.display_confirm else {
                            return false;
                        };
                        if pending.generation != generation {
                            return false;
                        }
                        pending.seconds_left = remaining;
                        if remaining == 0 {
                            me.revert_display_changes(cx);
                            return false;
                        }
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !still_active {
                    break;
                }
            }
        })
        .detach();
    }

    fn keep_display_changes(&mut self, cx: &mut Context<Self>) {
        self.display_confirm = None;
        self.set_status(t!("Ekran değişiklikleri kaydedildi."), false, cx);
    }

    fn revert_display_changes(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = self.display_confirm.take() else { return };
        let snap = pending.snapshot;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { sys_settings::revert_display_snapshot(&snap) })
                .await;
            let _ = this.update(cx, |me, cx| {
                match res {
                    Ok(()) => me.set_status(t!("Önceki ekran ayarlarına dönüldü."), false, cx),
                    Err(e) => me.set_status(format!("{}: {e:#}", t!("Geri alma başarısız")), true, cx),
                }
                me.refresh_active_page(cx);
            });
        })
        .detach();
    }

    fn apply_mode(
        &mut self,
        gdi_name: String,
        width: u32,
        height: u32,
        refresh_hz: u32,
        orientation: DisplayOrientation,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    sys_settings::apply_display_mode(&gdi_name, width, height, refresh_hz, orientation)
                })
                .await;
            let _ = this.update(cx, |me, cx| match res {
                Ok(snap) => {
                    me.start_display_confirm(snap, cx);
                    me.refresh_active_page(cx);
                }
                Err(e) => me.set_status(format!("{}: {e:#}", t!("Ekran modu uygulanamadı")), true, cx),
            });
        })
        .detach();
    }

    fn apply_staged_layout(&mut self, new_primary: Option<String>, cx: &mut Context<Self>) {
        let positions = self.staged_positions.clone();
        if positions.is_empty() {
            return;
        }
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    sys_settings::apply_display_layout(&positions, new_primary.as_deref())
                })
                .await;
            let _ = this.update(cx, |me, cx| match res {
                Ok(snap) => {
                    me.layout_dirty = false;
                    me.start_display_confirm(snap, cx);
                    me.refresh_active_page(cx);
                }
                Err(e) => me.set_status(format!("{}: {e:#}", t!("Monitör düzeni uygulanamadı")), true, cx),
            });
        })
        .detach();
    }

    fn apply_dpi_scale(&mut self, adapter: (i32, u32), source_id: u32, rel_idx: i32, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { sys_settings::set_display_scale(adapter, source_id, rel_idx) })
                .await;
            let _ = this.update(cx, |me, cx| match res {
                Ok(()) => {
                    me.set_status(t!("Ölçek güncellendi."), false, cx);
                    me.refresh_active_page(cx);
                }
                Err(e) => me.set_status(format!("{}: {e:#}", t!("Ölçek değiştirilemedi")), true, cx),
            });
        })
        .detach();
    }

    fn toggle_hdr(&mut self, adapter: (i32, u32), target_id: u32, enable: bool, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { sys_settings::set_display_hdr(adapter, target_id, enable) })
                .await;
            let _ = this.update(cx, |me, cx| match res {
                Ok(()) => {
                    me.set_status(if enable { t!("HDR etkinleştirildi.") } else { t!("HDR kapatıldı.") }, false, cx);
                    me.refresh_active_page(cx);
                }
                Err(e) => me.set_status(format!("HDR: {e:#}"), true, cx),
            });
        })
        .detach();
    }

    fn toggle_night_light(&mut self, cx: &mut Context<Self>) {
        if !self.night_light.available {
            return;
        }
        let want = !self.night_light.enabled;
        self.night_light.enabled = want;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let nl = cx
                .background_executor()
                .spawn(async move {
                    let _ = nightlight::set_enabled(want);
                    nightlight::read()
                })
                .await;
            let _ = this.update(cx, |me, cx| {
                me.night_light = nl;
                cx.notify();
            });
        })
        .detach();
    }

    fn set_night_light_kelvin(&mut self, kelvin: u32, cx: &mut Context<Self>) {
        if !self.night_light.available {
            return;
        }
        let k = kelvin.clamp(nightlight::MIN_KELVIN, nightlight::MAX_KELVIN);
        self.night_light.kelvin = k;
        nightlight::set_kelvin_async(k);
        if !self.night_light.enabled {
            self.toggle_night_light(cx);
        } else {
            cx.notify();
        }
    }

    // ------------------------------------------------------------------ Sound actions

    fn set_default_audio(&mut self, id: String, comm_only: bool, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { sys_settings::set_default_audio_device(&id, comm_only) })
                .await;
            let _ = this.update(cx, |me, cx| match res {
                Ok(()) => me.refresh_active_page(cx),
                Err(e) => me.set_status(format!("{}: {e:#}", t!("Varsayılan ses cihazı değiştirilemedi")), true, cx),
            });
        })
        .detach();
    }

    fn update_endpoint_audio(&mut self, id: String, vol: Option<f32>, muted: Option<bool>, cx: &mut Context<Self>) {
        // Optimistic UI update
        for list in [&mut self.sound.outputs, &mut self.sound.inputs] {
            if let Some(d) = list.iter_mut().find(|d| d.id == id) {
                if let Some(v) = vol {
                    d.volume = v.clamp(0.0, 1.0);
                    if v > 0.0 && muted.is_none() {
                        d.muted = false;
                    }
                }
                if let Some(m) = muted {
                    d.muted = m;
                }
            }
        }
        cx.notify();
        cx.spawn(async move |_, cx| {
            let _ = cx
                .background_executor()
                .spawn(async move { sys_settings::set_endpoint_audio(&id, vol, muted) })
                .await;
        })
        .detach();
    }

    fn update_mixer_app_level(&mut self, device_id: String, app_name: String, vol: f32, cx: &mut Context<Self>) {
        let clamped = vol.clamp(0.0, 1.0);
        for dev in &mut self.sound.mixer {
            if dev.id == device_id {
                if let Some(app) = dev.apps.iter_mut().find(|a| a.name.eq_ignore_ascii_case(&app_name)) {
                    app.level.volume = clamped;
                    if clamped > 0.0 {
                        app.level.muted = false;
                    }
                }
            }
        }
        cx.notify();
        rf_win::appvolume::set_mixer_level(&device_id, &app_name, clamped);
    }

    fn toggle_mixer_app_mute(&mut self, device_id: String, app_name: String, muted: bool, cx: &mut Context<Self>) {
        for dev in &mut self.sound.mixer {
            if dev.id == device_id {
                if let Some(app) = dev.apps.iter_mut().find(|a| a.name.eq_ignore_ascii_case(&app_name)) {
                    app.level.muted = muted;
                }
            }
        }
        cx.notify();
        cx.spawn(async move |_, cx| {
            cx.background_executor()
                .spawn(async move { sys_settings::set_mixer_app_mute(&device_id, &app_name, muted) })
                .await;
        })
        .detach();
    }

    // ------------------------------------------------------------------ Power actions

    fn activate_power_plan(&mut self, guid: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { sys_settings::set_active_power_plan(&guid) })
                .await;
            let _ = this.update(cx, |me, cx| match res {
                Ok(()) => {
                    me.set_status(t!("Güç planı etkinleştirildi."), false, cx);
                    me.refresh_active_page(cx);
                }
                Err(e) => me.set_status(format!("{}: {e:#}", t!("Güç planı değiştirilemedi")), true, cx),
            });
        })
        .detach();
    }

    fn set_power_timeout(&mut self, is_sleep: bool, on_ac: bool, mins: u32, cx: &mut Context<Self>) {
        match (is_sleep, on_ac) {
            (false, true) => self.power.screen_ac_mins = mins,
            (false, false) => self.power.screen_dc_mins = mins,
            (true, true) => self.power.sleep_ac_mins = mins,
            (true, false) => self.power.sleep_dc_mins = mins,
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { sys_settings::set_power_timeout(is_sleep, on_ac, mins) })
                .await;
            let _ = this.update(cx, |me, cx| {
                if let Err(e) = res {
                    me.set_status(format!("{}: {e:#}", t!("Zaman aşımı kaydedilemedi")), true, cx);
                    me.refresh_active_page(cx);
                }
            });
        })
        .detach();
    }

    // ------------------------------------------------------------------ Personalization actions

    fn set_theme_flags(&mut self, apps_dark: bool, system_dark: bool, cx: &mut Context<Self>) {
        self.pers.apps_dark = apps_dark;
        self.pers.system_dark = system_dark;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { sys_settings::set_windows_theme(apps_dark, system_dark) })
                .await;
            let _ = this.update(cx, |me, cx| {
                if let Err(e) = res {
                    me.set_status(format!("{}: {e:#}", t!("Tema değiştirilemedi")), true, cx);
                }
            });
        })
        .detach();
    }

    fn set_transparency(&mut self, enabled: bool, cx: &mut Context<Self>) {
        self.pers.transparency = enabled;
        cx.notify();
        cx.spawn(async move |_, cx| {
            let _ = cx
                .background_executor()
                .spawn(async move { sys_settings::set_windows_transparency(enabled) })
                .await;
        })
        .detach();
    }

    fn set_accent(&mut self, rgb: u32, titlebars: bool, cx: &mut Context<Self>) {
        self.pers.accent_rgb = rgb;
        self.pers.accent_on_titlebars = titlebars;
        cx.notify();
        cx.spawn(async move |_, cx| {
            let _ = cx
                .background_executor()
                .spawn(async move { sys_settings::set_windows_accent(rgb, titlebars) })
                .await;
        })
        .detach();
    }

    fn set_wallpaper_fit(&mut self, fit: WallpaperFit, cx: &mut Context<Self>) {
        self.pers.wallpaper_fit = fit;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { sys_settings::set_wallpaper_fit(fit) })
                .await;
            let _ = this.update(cx, |me, cx| match res {
                Ok(()) => me.set_status(t!("Duvar kağıdı yerleşimi güncellendi."), false, cx),
                Err(e) => me.set_status(format!("{e:#}"), true, cx),
            });
        })
        .detach();
    }

    fn browse_wallpaper(&mut self, window: &Window, cx: &mut Context<Self>) {
        let owner_hwnd = crate::look::window::hwnd_of(window);
        let title = t!("Duvar kağıdı seç").to_string();
        let images_lbl = t!("Resim dosyaları").to_string();
        let (tx, rx) = futures::channel::oneshot::channel::<Option<PathBuf>>();
        rf_win::sta::run(move |_| {
            let owner = windows::Win32::Foundation::HWND(owner_hwnd as *mut _);
            let picked = rf_win::dialogs::pick(
                owner,
                &title,
                rf_win::dialogs::Pick::File {
                    filters: &[(&images_lbl, "*.jpg;*.jpeg;*.png;*.bmp;*.webp")],
                },
            );
            let _ = tx.send(picked);
        });
        cx.spawn(async move |this, cx| {
            let Ok(Some(path)) = rx.await else { return };
            let path_clone = path.clone();
            let res = cx
                .background_executor()
                .spawn(async move { sys_settings::set_wallpaper_file(&path_clone) })
                .await;
            let _ = this.update(cx, |me, cx| match res {
                Ok(()) => {
                    me.pers.wallpaper_path = path.to_string_lossy().into_owned();
                    me.set_status(t!("Duvar kağıdı uygulandı."), false, cx);
                }
                Err(e) => me.set_status(format!("{}: {e:#}", t!("Duvar kağıdı uygulanamadı")), true, cx),
            });
        })
        .detach();
    }

    // ------------------------------------------------------------------ Shared UI builders

    fn card(&self, title: &'static str, subtitle: Option<&'static str>, ic: L, p: &Palette) -> Div {
        v_flex()
            .p_4()
            .gap_3()
            .rounded(theme::RADIUS)
            .bg(p.card_bg)
            .border_1()
            .border_color(p.border)
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        div()
                            .size(px(28.))
                            .rounded(theme::RADIUS_SM)
                            .bg(p.accent.opacity(0.14))
                            .flex()
                            .items_center()
                            .justify_center()
                            .flex_shrink_0()
                            .child(Icon::new(ic).size(px(14.)).text_color(p.accent)),
                    )
                    .child(
                        v_flex()
                            .min_w_0()
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).text_color(p.text).child(title))
                            .when_some(subtitle, |d, sub| {
                                d.child(div().text_xs().text_color(p.text_secondary).child(sub))
                            }),
                    ),
            )
    }

    fn pill_button(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        selected: bool,
        p: &Palette,
    ) -> Stateful<Div> {
        let bg = if selected { p.accent } else { p.hover };
        let fg = if selected { p.accent_text } else { p.text };
        let hover_bg = if selected { p.accent.opacity(0.9) } else { p.accent.opacity(0.22) };
        div()
            .id(id)
            .px_2p5()
            .py_1()
            .rounded(theme::RADIUS_SM)
            .bg(bg)
            .border_1()
            .border_color(if selected { p.accent } else { p.border })
            .text_xs()
            .font_weight(if selected { FontWeight::SEMIBOLD } else { FontWeight::MEDIUM })
            .text_color(fg)
            .cursor_pointer()
            .hover(move |s| s.bg(hover_bg))
            .child(label.into())
    }

    fn toggle_switch(
        &self,
        id: impl Into<ElementId>,
        checked: bool,
        p: &Palette,
    ) -> Stateful<Div> {
        let track_bg = if checked { p.accent } else { p.hover };
        let knob_x = if checked { px(18.) } else { px(2.) };
        let knob_bg = if checked { p.accent_text } else { p.text_secondary };
        div()
            .id(id)
            .w(px(38.))
            .h(px(22.))
            .rounded_full()
            .bg(track_bg)
            .border_1()
            .border_color(if checked { p.accent } else { p.border })
            .relative()
            .cursor_pointer()
            .flex_shrink_0()
            .child(
                div()
                    .absolute()
                    .top(px(2.))
                    .left(knob_x)
                    .size(px(16.))
                    .rounded_full()
                    .bg(knob_bg),
            )
    }

    // ------------------------------------------------------------------ Page 1: Display

    fn render_display_page(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut content = v_flex().gap_3();

        // 15-second Keep Changes / Revert safety banner
        if let Some(ref pending) = self.display_confirm {
            let msg = format!(
                "{} ({} s)",
                t!("Bu ekran ayarlarını korumak istiyor musunuz?"),
                pending.seconds_left
            );
            content = content.child(
                h_flex()
                    .p_3()
                    .rounded(theme::RADIUS)
                    .bg(p.accent.opacity(0.16))
                    .border_1()
                    .border_color(p.accent)
                    .justify_between()
                    .items_center()
                    .gap_3()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(Icon::new(L::Timer).size(px(16.)).text_color(p.accent))
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(msg)),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .child(
                                self.pill_button("disp-keep-btn", t!("Değişiklikleri koru"), true, p)
                                    .on_click(cx.listener(|this, _, _, cx| this.keep_display_changes(cx))),
                            )
                            .child(
                                self.pill_button("disp-revert-btn", t!("Geri al"), false, p)
                                    .on_click(cx.listener(|this, _, _, cx| this.revert_display_changes(cx))),
                            ),
                    ),
            );
        }

        // Interactive Multi-Monitor Arrangement Canvas
        let canvas_w = 640.0_f32;
        let canvas_h = 190.0_f32;
        let rects: Vec<(usize, String, i32, i32, i32, i32, bool)> = self
            .displays
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let (x, y) = self
                    .staged_positions
                    .get(i)
                    .map(|(_, sx, sy)| (*sx, *sy))
                    .unwrap_or((m.x, m.y));
                (i, m.friendly_name.clone(), x, y, m.width as i32, m.height as i32, m.primary)
            })
            .collect();

        let (min_x, min_y, max_x, max_y) = rects.iter().fold(
            (i32::MAX, i32::MAX, i32::MIN, i32::MIN),
            |(lx, ly, rx, ry), &(_, _, x, y, w, h, _)| (lx.min(x), ly.min(y), rx.max(x + w), ry.max(y + h)),
        );
        let span_w = (max_x - min_x).max(1920) as f32;
        let span_h = (max_y - min_y).max(1080) as f32;
        let scale = ((canvas_w - 64.0) / span_w).min((canvas_h - 48.0) / span_h).clamp(0.03, 0.14);
        let draw_w = span_w * scale;
        let draw_h = span_h * scale;
        let off_x = (canvas_w - draw_w) * 0.5;
        let off_y = (canvas_h - draw_h) * 0.5;

        let mut canvas = div()
            .id("monitor-arrangement-canvas")
            .w_full()
            .h(px(canvas_h))
            .rounded(theme::RADIUS_SM)
            .bg(p.window_bg.opacity(0.65))
            .border_1()
            .border_color(p.border)
            .relative()
            .overflow_hidden()
            .on_mouse_move(cx.listener(|this, ev: &MouseMoveEvent, _, cx| {
                let Some(ref drag) = this.canvas_drag else { return };
                if ev.pressed_button != Some(MouseButton::Left) {
                    this.canvas_drag = None;
                    return;
                }
                let idx = drag.monitor_idx;
                let dx_px = f32::from(ev.position.x - drag.start_mouse.x);
                let dy_px = f32::from(ev.position.y - drag.start_mouse.y);
                let raw_x = drag.orig_x + (dx_px / drag.px_per_desktop_px).round() as i32;
                let raw_y = drag.orig_y + (dy_px / drag.px_per_desktop_px).round() as i32;

                let anchors: Vec<(i32, i32, i32, i32)> = this
                    .displays
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| *i != idx)
                    .map(|(i, m)| {
                        let (ax, ay) = this.staged_positions.get(i).map(|(_, x, y)| (*x, *y)).unwrap_or((m.x, m.y));
                        (ax, ay, m.width as i32, m.height as i32)
                    })
                    .collect();
                if let Some(m) = this.displays.get(idx) {
                    let (sx, sy) = if anchors.is_empty() {
                        (0, 0)
                    } else {
                        sys_settings::snap_monitor_position(raw_x, raw_y, m.width as i32, m.height as i32, &anchors)
                    };
                    if let Some(slot) = this.staged_positions.get_mut(idx) {
                        if slot.1 != sx || slot.2 != sy {
                            slot.1 = sx;
                            slot.2 = sy;
                            this.layout_dirty = true;
                            cx.notify();
                        }
                    }
                }
            }))
            .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, cx| {
                if this.canvas_drag.take().is_some() {
                    cx.notify();
                }
            }));

        for (i, name, x, y, w, h, primary) in &rects {
            let idx = *i;
            let is_sel = self.selected_display == idx;
            let left = off_x + (*x - min_x) as f32 * scale;
            let top = off_y + (*y - min_y) as f32 * scale;
            let rw = (*w as f32 * scale).max(66.0);
            let rh = (*h as f32 * scale).max(46.0);
            let orig_x = *x;
            let orig_y = *y;

            canvas = canvas.child(
                div()
                    .id(ElementId::Name(format!("mon-box-{idx}").into()))
                    .absolute()
                    .left(px(left))
                    .top(px(top))
                    .w(px(rw))
                    .h(px(rh))
                    .rounded(theme::RADIUS_SM)
                    .bg(if is_sel { p.accent } else { p.card_bg })
                    .border_2()
                    .border_color(if is_sel { p.accent_text.opacity(0.6) } else { p.border })
                    .text_color(if is_sel { p.accent_text } else { p.text })
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .p_1()
                    .cursor_grab()
                    .on_mouse_down(MouseButton::Left, cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        this.selected_display = idx;
                        if this.displays.len() > 1 {
                            this.canvas_drag = Some(CanvasDrag {
                                monitor_idx: idx,
                                start_mouse: ev.position,
                                orig_x,
                                orig_y,
                                px_per_desktop_px: scale,
                            });
                        }
                        cx.notify();
                    }))
                    .child(div().text_base().font_weight(FontWeight::BOLD).child(format!("{}", idx + 1)))
                    .child(
                        div()
                            .text_size(px(10.))
                            .truncate()
                            .max_w_full()
                            .opacity(0.88)
                            .child(if *primary { format!("{name} ★") } else { name.clone() }),
                    ),
            );
        }

        let mut arrangement_card = self
            .card(
                t!("Ekran düzeni"),
                Some(if self.displays.len() > 1 {
                    t!("Düzenlemek için monitörleri sürükleyip bırakın, ardından Uygula'ya tıklayın.")
                } else {
                    t!("Aktif monitörünüz aşağıda gösterilmektedir.")
                }),
                L::Monitor,
                p,
            )
            .child(canvas);

        if self.displays.len() > 1 {
            let selected_primary = self.displays.get(self.selected_display).is_some_and(|m| m.primary);
            let selected_gdi = self.displays.get(self.selected_display).map(|m| m.gdi_name.clone());
            arrangement_card = arrangement_card.child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(if !selected_primary {
                        let gdi_opt = selected_gdi.clone();
                        self.pill_button("disp-make-primary", t!("Bunu ana ekranım yap"), false, p)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.apply_staged_layout(gdi_opt.clone(), cx);
                            }))
                            .into_any_element()
                    } else {
                        div()
                            .text_xs()
                            .text_color(p.text_secondary)
                            .child(t!("Seçili ekran şu anda ana ekranınız."))
                            .into_any_element()
                    })
                    .when(self.layout_dirty, |row| {
                        row.child(
                            self.pill_button("disp-apply-layout", t!("Düzeni uygula"), true, p)
                                .on_click(cx.listener(|this, _, _, cx| this.apply_staged_layout(None, cx))),
                        )
                    }),
            );
        }
        content = content.child(arrangement_card);

        // Selected monitor settings
        if let Some(m) = self.displays.get(self.selected_display).cloned() {
            let resolutions = sys_settings::unique_resolutions(&m.modes);
            let rates = sys_settings::refresh_rates_for(&m.modes, m.width, m.height);

            // Resolution & Refresh Rate card
            let mut mode_card = self.card(
                t!("Çözünürlük ve Yenileme Hızı"),
                Some(t!("Değişiklikler anında uygulanır ve 15 saniye içinde geri alınabilir.")),
                L::SlidersHorizontal,
                p,
            );
            mode_card = mode_card.child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .text_xs()
                    .text_color(p.text_secondary)
                    .child(format!(
                        "#{} · {} ({})",
                        m.number,
                        m.friendly_name,
                        m.gdi_name.trim_start_matches(r"\\.\")
                    ))
                    .child(format!("{}×{} · {} Hz · {}%", m.width, m.height, m.refresh_hz, m.dpi_percent)),
            );

            // Resolution chips (top 8 resolutions)
            let mut res_row = h_flex().flex_wrap().gap_1p5();
            for (i, (rw, rh)) in resolutions.into_iter().take(8).enumerate() {
                let active = rw == m.width && rh == m.height;
                let gdi = m.gdi_name.clone();
                let best_hz = sys_settings::refresh_rates_for(&m.modes, rw, rh)
                    .into_iter()
                    .find(|&h| h == m.refresh_hz)
                    .or_else(|| sys_settings::refresh_rates_for(&m.modes, rw, rh).first().copied())
                    .unwrap_or(m.refresh_hz);
                let orient = m.orientation;
                res_row = res_row.child(
                    self.pill_button(
                        ElementId::Name(format!("res-chip-{i}").into()),
                        format!("{rw} × {rh}"),
                        active,
                        p,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.apply_mode(gdi.clone(), rw, rh, best_hz, orient, cx);
                    })),
                );
            }
            mode_card = mode_card
                .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(p.text_secondary).child(t!("Ekran çözünürlüğü")))
                .child(res_row);

            // Refresh rate chips
            let mut hz_row = h_flex().flex_wrap().gap_1p5();
            for (i, hz) in rates.into_iter().enumerate() {
                let active = hz == m.refresh_hz;
                let gdi = m.gdi_name.clone();
                let (rw, rh, orient) = (m.width, m.height, m.orientation);
                hz_row = hz_row.child(
                    self.pill_button(
                        ElementId::Name(format!("hz-chip-{i}").into()),
                        format!("{hz} Hz"),
                        active,
                        p,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.apply_mode(gdi.clone(), rw, rh, hz, orient, cx);
                    })),
                );
            }
            mode_card = mode_card
                .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(p.text_secondary).child(t!("Yenileme hızı")))
                .child(hz_row);

            // Orientation chips
            let mut orient_row = h_flex().flex_wrap().gap_1p5();
            for (i, orient) in DisplayOrientation::ALL.into_iter().enumerate() {
                let active = orient == m.orientation;
                let lbl = match orient {
                    DisplayOrientation::Landscape => t!("Yatay"),
                    DisplayOrientation::Portrait => t!("Dikey"),
                    DisplayOrientation::LandscapeFlipped => t!("Yatay (çevrilmiş)"),
                    DisplayOrientation::PortraitFlipped => t!("Dikey (çevrilmiş)"),
                };
                let gdi = m.gdi_name.clone();
                let (rw, rh, hz) = (m.width, m.height, m.refresh_hz);
                orient_row = orient_row.child(
                    self.pill_button(ElementId::Name(format!("orient-chip-{i}").into()), lbl, active, p)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.apply_mode(gdi.clone(), rw, rh, hz, orient, cx);
                        })),
                );
            }
            mode_card = mode_card
                .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(p.text_secondary).child(t!("Ekran yönü")))
                .child(orient_row);

            content = content.child(mode_card);

            // Scale, HDR & Night Light card
            let mut scale_row = h_flex().flex_wrap().gap_1p5();
            for (i, &(rel, pct)) in m.scale_options.iter().enumerate() {
                let active = pct == m.dpi_percent;
                let lbl = if pct == m.recommended_dpi {
                    format!("{pct}% ({})", t!("Önerilen"))
                } else {
                    format!("{pct}%")
                };
                let adapter = m.adapter_luid;
                let src_id = m.source_id;
                scale_row = scale_row.child(
                    self.pill_button(ElementId::Name(format!("dpi-chip-{i}").into()), lbl, active, p)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.apply_dpi_scale(adapter, src_id, rel, cx);
                        })),
                );
            }

            let mut color_card = self
                .card(
                    t!("Ölçek, HDR ve Gece Işığı"),
                    Some(t!("Oturumu kapatmadan anında metin ölçeği, HDR ve renk sıcaklığı ayarı.")),
                    L::SunMoon,
                    p,
                )
                .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(p.text_secondary).child(t!("Metin ve uygulama ölçeği")))
                .child(scale_row);

            // HDR row
            let hdr_enabled = m.hdr_enabled;
            let hdr_supported = m.hdr_supported;
            let adapter = m.adapter_luid;
            let target_id = m.target_id;
            color_card = color_card.child(
                h_flex()
                    .pt_2()
                    .border_t_1()
                    .border_color(p.divider)
                    .justify_between()
                    .items_center()
                    .child(
                        v_flex()
                            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child("HDR (High Dynamic Range)"))
                            .child(div().text_xs().text_color(p.text_secondary).child(if hdr_supported {
                                t!("Bu monitör Windows HDR çıkışını destekliyor.")
                            } else {
                                t!("Bu monitörde HDR desteklenmiyor.")
                            })),
                    )
                    .child(if hdr_supported {
                        self.toggle_switch("disp-hdr-toggle", hdr_enabled, p)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.toggle_hdr(adapter, target_id, !hdr_enabled, cx);
                            }))
                            .into_any_element()
                    } else {
                        div().text_xs().text_color(p.text_secondary).child(t!("Desteklenmiyor")).into_any_element()
                    }),
            );

            // Night Light row + Kelvin presets
            let nl = self.night_light;
            color_card = color_card.child(
                v_flex()
                    .pt_2()
                    .gap_2()
                    .border_t_1()
                    .border_color(p.divider)
                    .child(
                        h_flex()
                            .justify_between()
                            .items_center()
                            .child(
                                v_flex()
                                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(t!("Gece ışığı")))
                                    .child(div().text_xs().text_color(p.text_secondary).child(if nl.available {
                                        format!("{} · {} K", if nl.enabled { t!("Açık") } else { t!("Kapalı") }, nl.kelvin)
                                    } else {
                                        t!("Bu sistemde kullanılamıyor").to_string()
                                    })),
                            )
                            .when(nl.available, |r| {
                                r.child(
                                    self.toggle_switch("disp-nl-toggle", nl.enabled, p)
                                        .on_click(cx.listener(|this, _, _, cx| this.toggle_night_light(cx))),
                                )
                            }),
                    )
                    .when(nl.available, |v| {
                        let mut k_row = h_flex().flex_wrap().gap_1p5();
                        for (i, &(k, lbl)) in NIGHT_LIGHT_PRESETS.iter().enumerate() {
                            let near = nl.enabled && (nl.kelvin as i32 - k as i32).abs() <= 350;
                            k_row = k_row.child(
                                self.pill_button(ElementId::Name(format!("nl-preset-{i}").into()), lbl, near, p)
                                    .on_click(cx.listener(move |this, _, _, cx| this.set_night_light_kelvin(k, cx))),
                            );
                        }
                        v.child(k_row)
                    }),
            );

            content = content.child(color_card);
        }

        content.into_any_element()
    }

    // ------------------------------------------------------------------ Page 2: Sound

    fn render_audio_device_list(
        &self,
        prefix: &'static str,
        devices: &[sys_settings::AudioDeviceInfo],
        is_input: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut list = v_flex().gap_2();
        if devices.is_empty() {
            return list.child(div().text_xs().text_color(p.text_secondary).child(t!("Aktif ses cihazı bulunamadı.")));
        }
        for (i, dev) in devices.iter().enumerate() {
            let pct = (dev.volume * 100.0).round() as u8;
            let id_def = dev.id.clone();
            let id_comm = dev.id.clone();
            let id_mute = dev.id.clone();
            let id_dn = dev.id.clone();
            let id_up = dev.id.clone();
            let cur_vol = dev.volume;
            let cur_muted = dev.muted;
            let dev_ic = if is_input {
                if cur_muted { L::MicOff } else { L::Mic }
            } else if cur_muted || pct == 0 {
                L::VolumeX
            } else if pct < 50 {
                L::Volume1
            } else {
                L::Volume2
            };

            let mut row = v_flex()
                .p_3()
                .gap_2()
                .rounded(theme::RADIUS_SM)
                .bg(if dev.is_default { p.accent.opacity(0.11) } else { p.window_bg.opacity(0.45) })
                .border_1()
                .border_color(if dev.is_default { p.accent.opacity(0.65) } else { p.border });

            row = row.child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .min_w_0()
                            .flex_1()
                            .child(Icon::new(dev_ic).size(px(16.)).text_color(if dev.is_default { p.accent } else { p.text_secondary }))
                            .child(
                                v_flex()
                                    .min_w_0()
                                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).truncate().child(dev.name.clone()))
                                    .when(!dev.format.is_empty(), |v| {
                                        v.child(div().text_xs().text_color(p.text_secondary).child(dev.format.clone()))
                                    }),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .flex_shrink_0()
                            .child(
                                self.pill_button(
                                    ElementId::Name(format!("{prefix}-def-{i}").into()),
                                    if dev.is_default { t!("Varsayılan") } else { t!("Varsayılan yap") },
                                    dev.is_default,
                                    p,
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.set_default_audio(id_def.clone(), false, cx);
                                })),
                            )
                            .child(
                                self.pill_button(
                                    ElementId::Name(format!("{prefix}-comm-{i}").into()),
                                    if dev.is_comm_default { t!("İletişim ★") } else { t!("İletişim") },
                                    dev.is_comm_default,
                                    p,
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.set_default_audio(id_comm.clone(), true, cx);
                                })),
                            ),
                    ),
            );

            // Volume bar + quick steps + mute
            let mut steps = h_flex().gap_1().items_center();
            steps = steps.child(
                div()
                    .id(ElementId::Name(format!("{prefix}-mute-{i}").into()))
                    .size(px(26.))
                    .rounded(theme::RADIUS_SM)
                    .bg(p.hover)
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(p.accent.opacity(0.22)))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.update_endpoint_audio(id_mute.clone(), None, Some(!cur_muted), cx);
                    }))
                    .child(Icon::new(dev_ic).size(px(13.)).text_color(if cur_muted { rgb(0xEF4444).into() } else { p.text })),
            );
            steps = steps.child(
                self.pill_button(ElementId::Name(format!("{prefix}-dn-{i}").into()), "−10%", false, p)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.update_endpoint_audio(id_dn.clone(), Some((cur_vol - 0.10).max(0.0)), None, cx);
                    })),
            );
            // Interactive clickable 10-step bar (0..100%)
            let mut bar = h_flex().flex_1().h(px(10.)).gap(px(2.)).items_center();
            for step in 1..=10u8 {
                let target = step as f32 / 10.0;
                let filled = !cur_muted && pct >= step * 10 - 5;
                let id_step = dev.id.clone();
                bar = bar.child(
                    div()
                        .id(ElementId::Name(format!("{prefix}-bar-{i}-{step}").into()))
                        .flex_1()
                        .h(px(8.))
                        .rounded(px(3.))
                        .bg(if filled { p.accent } else { p.hover })
                        .cursor_pointer()
                        .hover(|s| s.bg(p.accent.opacity(0.75)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.update_endpoint_audio(id_step.clone(), Some(target), Some(false), cx);
                        })),
                );
            }
            steps = steps.child(bar);
            steps = steps.child(
                self.pill_button(ElementId::Name(format!("{prefix}-up-{i}").into()), "+10%", false, p)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.update_endpoint_audio(id_up.clone(), Some((cur_vol + 0.10).min(1.0)), Some(false), cx);
                    })),
            );
            steps = steps.child(
                div()
                    .w(px(38.))
                    .text_right()
                    .text_xs()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(if cur_muted { p.text_secondary } else { p.text })
                    .child(if cur_muted { t!("Sessiz").to_string() } else { format!("{pct}%") }),
            );

            row = row.child(steps);
            list = list.child(row);
        }
        list
    }

    fn render_sound_page(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut content = v_flex().gap_3();

        content = content.child(
            self.card(
                t!("Çıkış cihazları"),
                Some(t!("Varsayılan hoparlör / kulaklık seçimi ve ses seviyesi.")),
                L::Headphones,
                p,
            )
            .child(self.render_audio_device_list("out", &self.sound.outputs, false, p, cx)),
        );

        content = content.child(
            self.card(
                t!("Giriş cihazları (Mikrofon)"),
                Some(t!("Varsayılan mikrofon seçimi ve giriş kazancı.")),
                L::Mic,
                p,
            )
            .child(self.render_audio_device_list("in", &self.sound.inputs, true, p, cx)),
        );

        // Per-app Volume Mixer card
        let mut mixer_card = self.card(
            t!("Ses Karıştırıcısı"),
            Some(t!("Ses çalan her uygulamanın ses seviyesini ve sessiz durumunu ayrı ayrı yönetin.")),
            L::SlidersHorizontal,
            p,
        );

        let any_apps = self.sound.mixer.iter().any(|d| !d.apps.is_empty());
        if !any_apps {
            mixer_card = mixer_card.child(
                div()
                    .text_xs()
                    .text_color(p.text_secondary)
                    .child(t!("Şu anda aktif ses oturumu olan bir uygulama yok.")),
            );
        } else {
            for (di, dev) in self.sound.mixer.iter().enumerate() {
                if dev.apps.is_empty() {
                    continue;
                }
                let mut dev_box = v_flex().gap_1p5().child(
                    div()
                        .text_xs()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.text_secondary)
                        .child(dev.name.clone()),
                );
                for (ai, app) in dev.apps.iter().enumerate() {
                    let display_name = if app.system || app.name.is_empty() {
                        t!("Sistem sesleri").to_string()
                    } else {
                        app.name.clone()
                    };
                    let pct = app.level.percent();
                    let muted = app.level.muted;
                    let dev_id = dev.id.clone();
                    let app_key = app.name.clone();
                    let dev_id_mute = dev.id.clone();
                    let app_key_mute = app.name.clone();

                    let mut bar = h_flex().flex_1().h(px(10.)).gap(px(2.)).items_center();
                    for step in 1..=10u8 {
                        let target = step as f32 / 10.0;
                        let filled = !muted && pct >= (step as i32 * 10 - 5);
                        let d_id = dev_id.clone();
                        let a_key = app_key.clone();
                        bar = bar.child(
                            div()
                                .id(ElementId::Name(format!("mix-bar-{di}-{ai}-{step}").into()))
                                .flex_1()
                                .h(px(7.))
                                .rounded(px(3.))
                                .bg(if filled { p.accent } else { p.hover })
                                .cursor_pointer()
                                .hover(|s| s.bg(p.accent.opacity(0.75)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.update_mixer_app_level(d_id.clone(), a_key.clone(), target, cx);
                                })),
                        );
                    }

                    dev_box = dev_box.child(
                        h_flex()
                            .p_2()
                            .gap_2p5()
                            .items_center()
                            .rounded(theme::RADIUS_SM)
                            .bg(p.window_bg.opacity(0.45))
                            .border_1()
                            .border_color(p.border)
                            .child(
                                div()
                                    .id(ElementId::Name(format!("mix-mute-{di}-{ai}").into()))
                                    .size(px(26.))
                                    .rounded(theme::RADIUS_SM)
                                    .bg(p.hover)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.toggle_mixer_app_mute(dev_id_mute.clone(), app_key_mute.clone(), !muted, cx);
                                    }))
                                    .child(
                                        Icon::new(if muted { L::VolumeX } else { L::Volume2 })
                                            .size(px(13.))
                                            .text_color(if muted { rgb(0xEF4444).into() } else { p.accent }),
                                    ),
                            )
                            .child(div().w(px(150.)).text_xs().font_weight(FontWeight::MEDIUM).truncate().child(display_name))
                            .child(bar)
                            .child(
                                div()
                                    .w(px(38.))
                                    .text_right()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child(if muted { t!("Sessiz").to_string() } else { format!("{pct}%") }),
                            ),
                    );
                }
                mixer_card = mixer_card.child(dev_box);
            }
        }
        content = content.child(mixer_card);

        content.into_any_element()
    }

    // ------------------------------------------------------------------ Page 3: Power

    fn render_timeout_row(
        &self,
        id_prefix: &'static str,
        label: &'static str,
        current_mins: u32,
        is_sleep: bool,
        on_ac: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut chips = h_flex().flex_wrap().gap_1p5();
        for (i, &(mins, text)) in TIMEOUT_OPTIONS.iter().enumerate() {
            let active = current_mins == mins;
            let lbl = if mins == 0 { t!("Hiçbir zaman") } else { text };
            chips = chips.child(
                self.pill_button(ElementId::Name(format!("{id_prefix}-{i}").into()), lbl, active, p)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_power_timeout(is_sleep, on_ac, mins, cx);
                    })),
            );
        }
        v_flex()
            .gap_1p5()
            .child(
                h_flex()
                    .justify_between()
                    .text_xs()
                    .child(div().font_weight(FontWeight::MEDIUM).text_color(p.text).child(label))
                    .child(div().text_color(p.text_secondary).child(if current_mins == 0 {
                        t!("Hiçbir zaman").to_string()
                    } else {
                        format!("{current_mins} min")
                    })),
            )
            .child(chips)
    }

    fn render_power_page(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut content = v_flex().gap_3();

        // Battery / AC hero status
        let bat = self.power.battery;
        let power_summary = if bat.present {
            let state = if bat.on_ac { t!("Prize takılı") } else { t!("Pil ile çalışıyor") };
            match bat.percent {
                Some(pct) => format!("{pct}% · {state}"),
                None => state.to_string(),
            }
        } else {
            t!("Masaüstü güç kaynağı (AC)").to_string()
        };

        let mut plan_card = self
            .card(
                t!("Güç Planı"),
                Some(t!("Performans ve enerji dengesini belirleyen Windows güç şemasını seçin.")),
                L::Zap,
                p,
            )
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .rounded(theme::RADIUS_SM)
                    .bg(p.accent.opacity(0.12))
                    .border_1()
                    .border_color(p.accent.opacity(0.45))
                    .gap_2()
                    .items_center()
                    .child(Icon::new(if bat.present { L::BatteryCharging } else { L::Plug }).size(px(15.)).text_color(p.accent))
                    .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).child(power_summary)),
            );

        let mut plan_list = v_flex().gap_1p5();
        for (i, plan) in self.power.plans.iter().enumerate() {
            let guid = plan.guid.clone();
            let active = plan.active;
            plan_list = plan_list.child(
                h_flex()
                    .id(ElementId::Name(format!("pwr-plan-{i}").into()))
                    .px_3()
                    .py_2p5()
                    .rounded(theme::RADIUS_SM)
                    .bg(if active { p.accent.opacity(0.14) } else { p.window_bg.opacity(0.45) })
                    .border_1()
                    .border_color(if active { p.accent } else { p.border })
                    .justify_between()
                    .items_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(p.hover))
                    .on_click(cx.listener(move |this, _, _, cx| this.activate_power_plan(guid.clone(), cx)))
                    .child(
                        v_flex()
                            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(plan.name.clone()))
                            .child(div().text_xs().text_color(p.text_secondary).child(plan.guid.clone())),
                    )
                    .child(if active {
                        div()
                            .px_2()
                            .py(px(2.))
                            .rounded_full()
                            .bg(p.accent)
                            .text_color(p.accent_text)
                            .text_xs()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(t!("Etkin"))
                            .into_any_element()
                    } else {
                        div().text_xs().text_color(p.text_secondary).child(t!("Seç")).into_any_element()
                    }),
            );
        }
        plan_card = plan_card.child(plan_list);
        content = content.child(plan_card);

        // Screen & Sleep timeouts card
        let mut timeout_card = self
            .card(
                t!("Ekran ve Uyku Zaman Aşımı"),
                Some(t!("Etkin güç planındaki ekran kapatma ve uyku sürelerini doğrudan düzenleyin.")),
                L::Clock,
                p,
            )
            .child(self.render_timeout_row("scr-ac", t!("Prize takılıyken ekranı kapat"), self.power.screen_ac_mins, false, true, p, cx))
            .child(self.render_timeout_row("slp-ac", t!("Prize takılıyken bilgisayarı uyut"), self.power.sleep_ac_mins, true, true, p, cx));

        if bat.present {
            timeout_card = timeout_card
                .child(div().h(px(1.)).bg(p.divider))
                .child(self.render_timeout_row("scr-dc", t!("Pildeyken ekranı kapat"), self.power.screen_dc_mins, false, false, p, cx))
                .child(self.render_timeout_row("slp-dc", t!("Pildeyken bilgisayarı uyut"), self.power.sleep_dc_mins, true, false, p, cx));
        }

        content = content.child(timeout_card);
        content.into_any_element()
    }

    // ------------------------------------------------------------------ Page 4: Personalization

    fn render_personalization_page(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut content = v_flex().gap_3();
        let pers = &self.pers;

        // Colors & Theme card
        let apps_dark = pers.apps_dark;
        let sys_dark = pers.system_dark;
        let transparency = pers.transparency;
        let titlebars = pers.accent_on_titlebars;
        let cur_accent = pers.accent_rgb;

        let mut theme_card = self.card(
            t!("Tema ve Saydamlık"),
            Some(t!("Windows uygulamaları ve sistem kabuğu için Koyu/Açık mod ve saydamlık efektleri.")),
            L::SunMoon,
            p,
        );

        theme_card = theme_card
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        v_flex()
                            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(t!("Uygulama modu")))
                            .child(div().text_xs().text_color(p.text_secondary).child(if apps_dark { t!("Koyu") } else { t!("Açık") })),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(
                                self.pill_button("pers-app-dark", t!("Koyu"), apps_dark, p)
                                    .on_click(cx.listener(move |this, _, _, cx| this.set_theme_flags(true, sys_dark, cx))),
                            )
                            .child(
                                self.pill_button("pers-app-light", t!("Açık"), !apps_dark, p)
                                    .on_click(cx.listener(move |this, _, _, cx| this.set_theme_flags(false, sys_dark, cx))),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .pt_2()
                    .border_t_1()
                    .border_color(p.divider)
                    .justify_between()
                    .items_center()
                    .child(
                        v_flex()
                            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(t!("Windows sistem modu")))
                            .child(div().text_xs().text_color(p.text_secondary).child(if sys_dark { t!("Koyu") } else { t!("Açık") })),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(
                                self.pill_button("pers-sys-dark", t!("Koyu"), sys_dark, p)
                                    .on_click(cx.listener(move |this, _, _, cx| this.set_theme_flags(apps_dark, true, cx))),
                            )
                            .child(
                                self.pill_button("pers-sys-light", t!("Açık"), !sys_dark, p)
                                    .on_click(cx.listener(move |this, _, _, cx| this.set_theme_flags(apps_dark, false, cx))),
                            ),
                    ),
            )
            .child(
                h_flex()
                    .pt_2()
                    .border_t_1()
                    .border_color(p.divider)
                    .justify_between()
                    .items_center()
                    .child(
                        v_flex()
                            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(t!("Saydamlık efektleri")))
                            .child(div().text_xs().text_color(p.text_secondary).child(t!("Mica, Acrylic ve HyperGlass cam arka planlarını etkinleştirir."))),
                    )
                    .child(
                        self.toggle_switch("pers-trans-toggle", transparency, p)
                            .on_click(cx.listener(move |this, _, _, cx| this.set_transparency(!transparency, cx))),
                    ),
            );
        content = content.child(theme_card);

        // Accent color card
        let mut swatches = h_flex().flex_wrap().gap_2();
        for (i, &(hex, name)) in ACCENT_PRESETS.iter().enumerate() {
            let active = (cur_accent & 0x00FF_FFFF) == (hex & 0x00FF_FFFF);
            let swatch_color: Hsla = rgb(hex).into();
            swatches = swatches.child(
                div()
                    .id(ElementId::Name(format!("accent-swatch-{i}").into()))
                    .size(px(30.))
                    .rounded(theme::RADIUS_SM)
                    .bg(swatch_color)
                    .border_2()
                    .border_color(if active { p.text } else { transparent_black() })
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .tooltip(move |_, cx| rf_ui::tooltip::label(name, cx))
                    .on_click(cx.listener(move |this, _, _, cx| this.set_accent(hex, titlebars, cx)))
                    .when(active, |d| d.child(Icon::new(L::Check).size(px(14.)).text_color(white()))),
            );
        }

        let accent_card = self
            .card(
                t!("Vurgu Rengi"),
                Some(t!("Windows DWM vurgu rengini ve başlık çubuğu renklendirmesini değiştirin.")),
                L::Palette,
                p,
            )
            .child(swatches)
            .child(
                h_flex()
                    .pt_2()
                    .border_t_1()
                    .border_color(p.divider)
                    .justify_between()
                    .items_center()
                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(t!("Başlık çubuklarında ve pencere kenarlıklarında vurgu rengini göster")))
                    .child(
                        self.toggle_switch("pers-titlebar-accent", titlebars, p)
                            .on_click(cx.listener(move |this, _, _, cx| this.set_accent(cur_accent, !titlebars, cx))),
                    ),
            );
        content = content.child(accent_card);

        // Wallpaper card
        let mut fit_row = h_flex().flex_wrap().gap_1p5();
        for (i, fit) in WallpaperFit::ALL.into_iter().enumerate() {
            let active = fit == pers.wallpaper_fit;
            let lbl = match fit {
                WallpaperFit::Fill => t!("Doldur"),
                WallpaperFit::Fit => t!("Sığdır"),
                WallpaperFit::Stretch => t!("Uzat"),
                WallpaperFit::Tile => t!("Döşe"),
                WallpaperFit::Center => t!("Ortala"),
                WallpaperFit::Span => t!("Yay"),
            };
            fit_row = fit_row.child(
                self.pill_button(ElementId::Name(format!("wp-fit-{i}").into()), lbl, active, p)
                    .on_click(cx.listener(move |this, _, _, cx| this.set_wallpaper_fit(fit, cx))),
            );
        }

        let wp_card = self
            .card(
                t!("Masaüstü Arka Planı"),
                Some(t!("Geçerli duvar kağıdı dosyası ve yerleştirme biçimi.")),
                L::Image,
                p,
            )
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .px_2p5()
                            .py_1p5()
                            .rounded(theme::RADIUS_SM)
                            .bg(p.window_bg.opacity(0.5))
                            .border_1()
                            .border_color(p.border)
                            .text_xs()
                            .truncate()
                            .text_color(p.text_secondary)
                            .child(if pers.wallpaper_path.is_empty() {
                                t!("Duvar kağıdı seçili değil").to_string()
                            } else {
                                pers.wallpaper_path.clone()
                            }),
                    )
                    .child(
                        self.pill_button("pers-wp-browse", t!("Gözat…"), true, p)
                            .on_click(cx.listener(|this, _, window, cx| this.browse_wallpaper(window, cx))),
                    ),
            )
            .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(p.text_secondary).child(t!("Yerleştirme biçimi")))
            .child(fit_row);
        content = content.child(wp_card);

        content.into_any_element()
    }

    // ------------------------------------------------------------------ Drop 9B Bridge Card

    fn render_drop9b_placeholder(&self, page: SettingsPage, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let uri = page.windows_uri();
        self.card(page.label(), Some(page.subtitle()), page.icon(), p)
            .child(
                div()
                    .text_xs()
                    .text_color(p.text_secondary)
                    .child(t!("Bu kategori Drop 9B ile yerel HyperGlass olarak eklenecek. Şimdilik doğrudan Windows Ayarları sayfasına geçebilirsiniz.")),
            )
            .child(
                h_flex().child(
                    self.pill_button("hub-open-win-bridge", t!("Windows Ayarları'nda aç"), true, p)
                        .on_click(cx.listener(move |_, _, _, _| open_in_windows_settings(uri))),
                ),
            )
            .into_any_element()
    }
}

impl Render for SysSettingsHub {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut p = Palette::for_window(window).on_material(crate::theme::properties_material(), window);
        let hwnd = crate::look::window::hwnd_of(window);
        if crate::glass::shown(hwnd) {
            p.card_bg = p.hover;
        }
        if self.frame_dark != Some(p.dark) {
            self.frame_dark = Some(p.dark);
            if hwnd != 0 {
                rf_win::window::set_dark_mode(hwnd, p.dark);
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
            |v: &mut SysSettingsHub| &mut v.glass,
        );

        let win_title = format!("{} — {}", t!("Windows Ayarlar Merkezi"), self.page.label());
        window.set_window_title(&win_title);
        let bar_w = title_bar_width(window.viewport_size().width, window.rem_size());

        let q = self.search_query.to_ascii_lowercase();
        let filtered_pages: Vec<SettingsPage> = SettingsPage::ALL
            .into_iter()
            .filter(|pg| q.is_empty() || pg.search_keywords().contains(&q) || pg.label().to_ascii_lowercase().contains(&q))
            .collect();

        let initial = self
            .user_label
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_else(|| "U".into());

        // Left Sidebar (Windows 11 Settings style)
        let mut nav = v_flex()
            .w(px(250.))
            .flex_shrink_0()
            .h_full()
            .p_3()
            .gap_3()
            .border_r_1()
            .border_color(p.divider)
            .child(
                // User / PC hero block
                h_flex()
                    .p_2()
                    .gap_2p5()
                    .items_center()
                    .rounded(theme::RADIUS)
                    .bg(p.card_bg)
                    .border_1()
                    .border_color(p.border)
                    .child(
                        div()
                            .size(px(38.))
                            .rounded_full()
                            .bg(p.accent)
                            .text_color(p.accent_text)
                            .flex()
                            .items_center()
                            .justify_center()
                            .font_weight(FontWeight::BOLD)
                            .text_sm()
                            .flex_shrink_0()
                            .child(initial),
                    )
                    .child(
                        v_flex()
                            .min_w_0()
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).truncate().child(self.user_label.clone()))
                            .child(div().text_xs().text_color(p.text_secondary).truncate().child(self.host_label.clone())),
                    ),
            )
            .child(crate::text_menu::input(&self.search_input));

        let mut nav_list = v_flex().flex_1().min_h_0().gap_1();
        for pg in filtered_pages {
            let active = pg == self.page;
            nav_list = nav_list.child(
                h_flex()
                    .id(ElementId::Name(format!("hub-nav-{}", pg.slug()).into()))
                    .px_2p5()
                    .py_2()
                    .gap_2p5()
                    .items_center()
                    .rounded(theme::RADIUS_SM)
                    .bg(if active { p.accent.opacity(0.16) } else { transparent_black() })
                    .border_1()
                    .border_color(if active { p.accent.opacity(0.5) } else { transparent_black() })
                    .cursor_pointer()
                    .hover(|s| s.bg(p.hover))
                    .on_click(cx.listener(move |this, _, _, cx| this.select_page(pg, cx)))
                    .child(Icon::new(pg.icon()).size(px(15.)).text_color(if active { p.accent } else { p.text_secondary }))
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                            .text_color(if active { p.text } else { p.text_secondary })
                            .child(pg.label()),
                    )
                    .when(!pg.is_native(), |r| {
                        r.child(
                            div()
                                .text_size(px(10.))
                                .text_color(p.text_secondary)
                                .opacity(0.75)
                                .child("9B"),
                        )
                    }),
            );
        }
        nav = nav.child(nav_list);

        // Quick jumps at bottom of sidebar (About PC + Env Vars)
        nav = nav.child(
            v_flex()
                .pt_2()
                .border_t_1()
                .border_color(p.divider)
                .gap_1()
                .child(
                    h_flex()
                        .id("hub-open-about")
                        .px_2p5()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .rounded(theme::RADIUS_SM)
                        .cursor_pointer()
                        .hover(|s| s.bg(p.hover))
                        .on_click(cx.listener(|_, _, _, cx| crate::sys_dialogs::open_about(cx)))
                        .child(Icon::new(L::Info).size(px(13.)).text_color(p.text_secondary))
                        .child(div().text_xs().text_color(p.text_secondary).child(t!("Windows Hakkında"))),
                )
                .child(
                    h_flex()
                        .id("hub-open-env")
                        .px_2p5()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .rounded(theme::RADIUS_SM)
                        .cursor_pointer()
                        .hover(|s| s.bg(p.hover))
                        .on_click(cx.listener(|_, _, _, cx| crate::sys_dialogs::open_env_vars(cx)))
                        .child(Icon::new(L::Terminal).size(px(13.)).text_color(p.text_secondary))
                        .child(div().text_xs().text_color(p.text_secondary).child(t!("Ortam Değişkenleri"))),
                ),
        );

        // Right page content
        let win_uri = self.page.windows_uri();
        let page_body: AnyElement = match self.page {
            SettingsPage::Display => self.render_display_page(&p, cx),
            SettingsPage::Sound => self.render_sound_page(&p, cx),
            SettingsPage::Power => self.render_power_page(&p, cx),
            SettingsPage::Personalization => self.render_personalization_page(&p, cx),
            other => self.render_drop9b_placeholder(other, &p, cx),
        };

        let mut right = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .p_5()
            .gap_3()
            .child(
                // Page header + Refresh + "Open in Windows Settings" escape hatch
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_3()
                    .child(
                        v_flex()
                            .min_w_0()
                            .child(div().text_xl().font_weight(FontWeight::BOLD).child(self.page.label()))
                            .child(div().text_xs().text_color(p.text_secondary).child(self.page.subtitle())),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_shrink_0()
                            .child(
                                div()
                                    .id("hub-refresh-btn")
                                    .px_2p5()
                                    .py_1p5()
                                    .rounded(theme::RADIUS_SM)
                                    .bg(p.card_bg)
                                    .border_1()
                                    .border_color(p.border)
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .text_xs()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(p.hover))
                                    .on_click(cx.listener(|this, _, _, cx| this.refresh_active_page(cx)))
                                    .child(Icon::new(L::RefreshCw).size(px(12.)).text_color(p.text_secondary))
                                    .child(t!("Yenile")),
                            )
                            .child(
                                div()
                                    .id("hub-open-ms-settings")
                                    .px_2p5()
                                    .py_1p5()
                                    .rounded(theme::RADIUS_SM)
                                    .bg(p.card_bg)
                                    .border_1()
                                    .border_color(p.border)
                                    .flex()
                                    .items_center()
                                    .gap_1p5()
                                    .text_xs()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(p.hover))
                                    .on_click(cx.listener(move |_, _, _, _| open_in_windows_settings(win_uri)))
                                    .child(Icon::new(L::ExternalLink).size(px(12.)).text_color(p.accent))
                                    .child(t!("Windows Ayarları'nda aç")),
                            ),
                    ),
            );

        if let Some((ref msg, is_err)) = self.status_banner {
            let banner_col: Hsla = if is_err { rgb(0xEF4444).into() } else { rgb(0x22C55E).into() };
            right = right.child(
                h_flex()
                    .px_3()
                    .py_2()
                    .rounded(theme::RADIUS_SM)
                    .bg(banner_col.opacity(0.14))
                    .border_1()
                    .border_color(banner_col.opacity(0.55))
                    .justify_between()
                    .items_center()
                    .child(div().text_xs().font_weight(FontWeight::MEDIUM).child(msg.clone()))
                    .child(
                        div()
                            .id("hub-dismiss-banner")
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.status_banner = None;
                                cx.notify();
                            }))
                            .child(Icon::new(L::X).size(px(12.)).text_color(p.text_secondary)),
                    ),
            );
        }

        right = right.child(
            div()
                .id("hub-content-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .pr_1()
                .child(page_body),
        );

        v_flex()
            .id("hyperglass-sys-settings-hub")
            .size_full()
            .bg(p.window_bg)
            .text_color(p.text)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" {
                    if this.display_confirm.is_some() {
                        cx.stop_propagation();
                        this.revert_display_changes(cx);
                    } else {
                        cx.stop_propagation();
                        window.remove_window();
                    }
                }
            }))
            .child(
                p.title_bar(
                    theme::TITLEBAR_H,
                    typography::CAPTION.apply(
                        h_flex()
                            .w(bar_w)
                            .min_w_0()
                            .overflow_hidden()
                            .gap(space::SM)
                            .child(Icon::new(L::Settings).size(icon::SM).text_color(p.accent))
                            .child(div().flex_1().min_w_0().truncate().child(t!("Windows Ayarlar Merkezi"))),
                    ),
                ),
            )
            .child(h_flex().flex_1().min_h_0().child(nav).child(right))
    }
}

#[cfg(test)]
mod tests {
    use super::{LAUNCH_ARG, SettingsPage, parse_launch_arg};

    #[test]
    fn launch_arg_and_uri_routing_map_drop9a_pages() {
        assert_eq!(parse_launch_arg(Some(LAUNCH_ARG)), Some(SettingsPage::Display));
        assert_eq!(parse_launch_arg(Some("--sys-settings=sound")), Some(SettingsPage::Sound));
        assert_eq!(parse_launch_arg(Some("--sys-settings=power")), Some(SettingsPage::Power));
        assert_eq!(parse_launch_arg(Some("--sys-settings=personalization")), Some(SettingsPage::Personalization));
        assert_eq!(parse_launch_arg(Some("--winver")), None);

        assert_eq!(SettingsPage::from_ms_settings_uri("ms-settings:"), Some(SettingsPage::Display));
        assert_eq!(SettingsPage::from_ms_settings_uri("ms-settings:display"), Some(SettingsPage::Display));
        assert_eq!(SettingsPage::from_ms_settings_uri("ms-settings:nightlight"), Some(SettingsPage::Display));
        assert_eq!(SettingsPage::from_ms_settings_uri("ms-settings:sound"), Some(SettingsPage::Sound));
        assert_eq!(SettingsPage::from_ms_settings_uri("ms-settings:apps-volume"), Some(SettingsPage::Sound));
        assert_eq!(SettingsPage::from_ms_settings_uri("ms-settings:powersleep"), Some(SettingsPage::Power));
        assert_eq!(SettingsPage::from_ms_settings_uri("ms-settings:personalization"), Some(SettingsPage::Personalization));
        // Unhandled Windows-only pages cleanly fall through to Microsoft Settings
        assert_eq!(SettingsPage::from_ms_settings_uri("ms-settings:windowsupdate"), None);
        assert_eq!(SettingsPage::from_ms_settings_uri("ms-settings:privacy-location"), None);
        assert_eq!(SettingsPage::from_ms_settings_uri("DisplaySwitch.exe"), None);
    }
}
