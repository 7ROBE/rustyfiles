//! Native HyperGlass Windows System Settings Hub (`rf-app`, Milestone 9 — Drop 9A + Drop 9B).
//!
//! Standalone, natively draggable (`rf_ui::title_bar::window_options`) HyperGlass window replacing
//! Microsoft's Windows Settings app (`ms-settings:`, `Win+I`, Start Settings gear, `Win+X` system
//! links, Control Centre detail links, and Desktop right-click Display/Personalize) while keeping
//! an explicit **"Open in Windows Settings"** escape hatch on every page and a toggle
//! (`Settings::shell_own_sys_settings`, default on) to revert at any time.
//!
//! **Drop 9A + 9B pages (all 8 native):**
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
//! - **Installed Apps (`apps`):** Unified fast search across Win32/MSI + MSIX/Store apps with
//!   sizes, versions, install dates, Modify/Uninstall, open install folder, and leftover folder scan.
//! - **Storage (`storage`):** Per-drive capacity bars, per-drive Recycle Bin max-size quotas, and
//!   one-click Temp / Windows Update Cache / Shader Cache / Recycle Bin cleanup.
//! - **Network (`network`):** Adapters table (IPv4/IPv6/MAC/Gateway/DNS/Speed), 1-click DNS
//!   switcher (DHCP / Cloudflare / Google / Quad9 / AdGuard / Custom), System Proxy editor, saved
//!   Wi-Fi profiles with revealable keys, and RAS VPN connect/disconnect.
//! - **Time & Defaults (`datetime`):** Live clock, 24h/12h format switch, searchable Windows Time
//!   Zone picker, NTP sync, and common file-extension Default Apps viewer/changer.

use std::collections::HashMap;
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
use rf_win::sys_settings_b::{
    self, AppKind, CleanupBucketId, DateTimeSnapshot, InstalledApp, NetworkSnapshot, StorageSnapshot,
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
            "appsfeatures" | "installed-apps" | "appsfeatures-app" => Some(Self::Apps),
            "storagesense" | "storagepolicies" | "savelocations" => Some(Self::Storage),
            "network" | "network-status" | "network-ethernet" | "network-proxy" | "network-vpn" => Some(Self::Network),
            "dateandtime" | "regionlanguage" | "defaultapps" => Some(Self::DateTime),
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
            Self::Apps => t!("Yüklü Win32 ve Mağaza uygulamaları, kaldırma ve kalıntı kontrolü"),
            Self::Storage => t!("Disk kapasitesi, geçici dosya temizliği ve Geri Dönüşüm Kutusu limitleri"),
            Self::Network => t!("Bağdaştırıcılar, DNS değiştirici, Proxy, Wi-Fi anahtarları ve VPN"),
            Self::DateTime => t!("Saat dilimi, NTP senkronizasyonu, 24 saat biçimi ve varsayılan uygulamalar"),
        }
    }

    /// All 8 hub pages are now implemented natively (Drop 9A + Drop 9B).
    pub fn is_native(self) -> bool {
        true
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
    cx.defer(move |cx| {
        let _ = win.update(cx, |_, window, _| window.remove_window());
    });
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

const DNS_PRESETS: &[(&str, Option<&str>, Option<&str>)] = &[
    ("DHCP (Auto)", None, None),
    ("Cloudflare (1.1.1.1)", Some("1.1.1.1"), Some("1.0.0.1")),
    ("Google (8.8.8.8)", Some("8.8.8.8"), Some("8.8.4.4")),
    ("Quad9 (9.9.9.9)", Some("9.9.9.9"), Some("149.112.112.112")),
    ("AdGuard (94.140.14.14)", Some("94.140.14.14"), Some("94.140.15.15")),
];

const RECYCLE_QUOTA_MB_OPTIONS: &[(u32, &str)] = &[
    (1024, "1 GB"),
    (4096, "4 GB"),
    (10240, "10 GB"),
    (25600, "25 GB"),
    (51200, "50 GB"),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppFilter {
    All,
    Win32,
    Msix,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppSort {
    Name,
    SizeDesc,
    DateDesc,
}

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

    // Drop 9B — Apps state
    apps: Vec<InstalledApp>,
    apps_search_input: Entity<InputState>,
    apps_search_query: String,
    apps_filter: AppFilter,
    apps_sort: AppSort,
    app_leftovers: Option<(String, Vec<PathBuf>)>,

    // Drop 9B — Storage state
    storage: StorageSnapshot,
    cleaning_bucket: Option<CleanupBucketId>,

    // Drop 9B — Network state
    network: NetworkSnapshot,
    selected_adapter: usize,
    dns_custom_input: Entity<InputState>,
    proxy_server_input: Entity<InputState>,
    proxy_bypass_input: Entity<InputState>,
    revealed_wifi_keys: HashMap<String, String>,

    // Drop 9B — DateTime & Default Apps state
    datetime: DateTimeSnapshot,
    tz_search_input: Entity<InputState>,
    tz_search_query: String,
    editing_default_ext: Option<String>,
    ext_handlers: Vec<rf_win::openwith::App>,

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
        let apps_search_input = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Uygulama veya yayımcı ara…")));
        let dns_custom_input = cx.new(|cx| InputState::new(window, cx).placeholder("1.1.1.1, 1.0.0.1"));
        let proxy_server_input = cx.new(|cx| InputState::new(window, cx).placeholder("127.0.0.1:8080"));
        let proxy_bypass_input = cx.new(|cx| InputState::new(window, cx).placeholder("localhost;127.0.0.1;<local>"));
        let tz_search_input = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Saat dilimi ara…")));

        let sub_nav = cx.subscribe(&search_input, |this, state, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.search_query = state.read(cx).value().trim().to_string();
                cx.notify();
            }
        });
        let sub_apps = cx.subscribe(&apps_search_input, |this, state, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.apps_search_query = state.read(cx).value().trim().to_string();
                cx.notify();
            }
        });
        let sub_tz = cx.subscribe(&tz_search_input, |this, state, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.tz_search_query = state.read(cx).value().trim().to_string();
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
            apps: Vec::new(),
            apps_search_input,
            apps_search_query: String::new(),
            apps_filter: AppFilter::All,
            apps_sort: AppSort::Name,
            app_leftovers: None,
            storage: StorageSnapshot::default(),
            cleaning_bucket: None,
            network: NetworkSnapshot::default(),
            selected_adapter: 0,
            dns_custom_input,
            proxy_server_input,
            proxy_bypass_input,
            revealed_wifi_keys: HashMap::new(),
            datetime: DateTimeSnapshot::default(),
            tz_search_input,
            tz_search_query: String::new(),
            editing_default_ext: None,
            ext_handlers: Vec::new(),
            loading: true,
            focus,
            frame_dark: None,
            acrylic_seen: crate::theme::properties_acrylic(),
            glass: Default::default(),
            _subs: vec![sub_nav, sub_apps, sub_tz],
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
                SettingsPage::Apps => {
                    let apps = cx.background_executor().spawn(async { sys_settings_b::list_installed_apps() }).await;
                    let _ = this.update(cx, |me, cx| {
                        me.apps = apps;
                        me.loading = false;
                        cx.notify();
                    });
                }
                SettingsPage::Storage => {
                    let storage = cx.background_executor().spawn(async { sys_settings_b::read_storage_snapshot() }).await;
                    let _ = this.update(cx, |me, cx| {
                        me.storage = storage;
                        me.loading = false;
                        cx.notify();
                    });
                }
                SettingsPage::Network => {
                    let net = cx.background_executor().spawn(async { sys_settings_b::read_network_snapshot() }).await;
                    let _ = this.update(cx, |me, cx| {
                        me.network = net;
                        if me.selected_adapter >= me.network.adapters.len() {
                            me.selected_adapter = 0;
                        }
                        me.loading = false;
                        cx.notify();
                    });
                }
                SettingsPage::DateTime => {
                    let dt = cx.background_executor().spawn(async { sys_settings_b::read_datetime_and_defaults() }).await;
                    let _ = this.update(cx, |me, cx| {
                        me.datetime = dt;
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

    fn render_display_page(&self, viewport_w: Pixels, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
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

        // Interactive Multi-Monitor Arrangement Canvas (adapts dynamically to window width)
        let canvas_w = (f32::from(viewport_w) - 250.0 - 76.0).clamp(440.0, 1200.0);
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

    // ------------------------------------------------------------------ Drop 9B Actions

    fn uninstall_app(&mut self, app: InstalledApp, modify: bool, cx: &mut Context<Self>) {
        let name = app.name.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { sys_settings_b::launch_uninstall(&app, modify) })
                .await;
            let _ = this.update(cx, |me, cx| match res {
                Ok(()) => {
                    me.set_status(
                        format!(
                            "{}: {name}",
                            if modify { t!("Değiştirme başlatıldı") } else { t!("Kaldırma başlatıldı") }
                        ),
                        false,
                        cx,
                    );
                    me.refresh_active_page(cx);
                }
                Err(e) => me.set_status(format!("{name}: {e:#}"), true, cx),
            });
        })
        .detach();
    }

    fn scan_app_leftovers(&mut self, app: InstalledApp, cx: &mut Context<Self>) {
        let name = app.name.clone();
        cx.spawn(async move |this, cx| {
            let paths = cx
                .background_executor()
                .spawn(async move { sys_settings_b::find_app_leftovers(&app) })
                .await;
            let _ = this.update(cx, |me, cx| {
                if paths.is_empty() {
                    me.set_status(format!("{name}: {}", t!("Kalıntı klasör bulunamadı.")), false, cx);
                    me.app_leftovers = None;
                } else {
                    me.app_leftovers = Some((name, paths));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn clean_bucket(&mut self, id: CleanupBucketId, cx: &mut Context<Self>) {
        self.cleaning_bucket = Some(id);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { sys_settings_b::clean_storage_bucket(id) })
                .await;
            let _ = this.update(cx, |me, cx| {
                me.cleaning_bucket = None;
                match res {
                    Ok((freed, count)) => {
                        me.set_status(
                            format!(
                                "{} {} ({count} {})",
                                rf_win::sys_util::format_bytes_iec(freed),
                                t!("temizlendi"),
                                t!("öğe")
                            ),
                            false,
                            cx,
                        );
                        me.refresh_active_page(cx);
                    }
                    Err(e) => me.set_status(format!("{}: {e:#}", t!("Temizleme başarısız")), true, cx),
                }
            });
        })
        .detach();
    }

    fn update_recycle_quota(&mut self, guid: String, max_mb: u32, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { sys_settings_b::set_recycle_max_mb(&guid, max_mb) })
                .await;
            let _ = this.update(cx, |me, cx| match res {
                Ok(()) => {
                    me.set_status(t!("Geri Dönüşüm Kutusu sınırı güncellendi."), false, cx);
                    me.refresh_active_page(cx);
                }
                Err(e) => me.set_status(format!("{e:#}"), true, cx),
            });
        })
        .detach();
    }

    fn apply_dns_preset(
        &mut self,
        adapter_name: String,
        primary: Option<String>,
        secondary: Option<String>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    sys_settings_b::set_adapter_dns(&adapter_name, primary.as_deref(), secondary.as_deref())
                })
                .await;
            let _ = this.update(cx, |me, cx| match res {
                Ok(()) => {
                    me.set_status(t!("DNS ayarları uygulandı."), false, cx);
                    me.refresh_active_page(cx);
                }
                Err(e) => me.set_status(format!("{e:#}"), true, cx),
            });
        })
        .detach();
    }

    fn save_proxy(&mut self, enabled: bool, cx: &mut Context<Self>) {
        let server = self.proxy_server_input.read(cx).value().trim().to_string();
        let server_eff = if server.is_empty() { self.network.proxy.server.clone() } else { server };
        let bypass = self.proxy_bypass_input.read(cx).value().trim().to_string();
        let bypass_eff = if bypass.is_empty() { self.network.proxy.bypass.clone() } else { bypass };
        self.network.proxy.enabled = enabled;
        self.network.proxy.server = server_eff.clone();
        self.network.proxy.bypass = bypass_eff.clone();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { sys_settings_b::set_proxy_settings(enabled, &server_eff, &bypass_eff) })
                .await;
            let _ = this.update(cx, |me, cx| match res {
                Ok(()) => me.set_status(t!("Proxy ayarları kaydedildi."), false, cx),
                Err(e) => me.set_status(format!("{e:#}"), true, cx),
            });
        })
        .detach();
    }

    fn reveal_wifi_key(&mut self, guid: String, ssid: String, cx: &mut Context<Self>) {
        let ssid_key = ssid.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { sys_settings_b::reveal_wifi_password(&guid, &ssid) })
                .await;
            let _ = this.update(cx, |me, cx| match res {
                Ok(pw) => {
                    me.revealed_wifi_keys.insert(ssid_key, pw);
                    cx.notify();
                }
                Err(e) => me.set_status(format!("{e:#}"), true, cx),
            });
        })
        .detach();
    }

    fn toggle_vpn(&mut self, name: String, connect: bool, cx: &mut Context<Self>) {
        let label = name.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { sys_settings_b::toggle_vpn_profile(&name, connect) })
                .await;
            let _ = this.update(cx, |me, cx| match res {
                Ok(()) => {
                    me.set_status(
                        format!("{label}: {}", if connect { t!("Bağlandı") } else { t!("Bağlantı kesildi") }),
                        false,
                        cx,
                    );
                    me.refresh_active_page(cx);
                }
                Err(e) => me.set_status(format!("{label}: {e:#}"), true, cx),
            });
        })
        .detach();
    }

    fn set_timezone(&mut self, tz_id: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { sys_settings_b::set_time_zone(&tz_id) })
                .await;
            let _ = this.update(cx, |me, cx| match res {
                Ok(()) => {
                    me.set_status(t!("Saat dilimi güncellendi."), false, cx);
                    me.refresh_active_page(cx);
                }
                Err(e) => me.set_status(format!("{e:#}"), true, cx),
            });
        })
        .detach();
    }

    fn sync_ntp_now(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let res = cx.background_executor().spawn(async { sys_settings_b::sync_windows_time() }).await;
            let _ = this.update(cx, |me, cx| match res {
                Ok(()) => {
                    me.set_status(t!("Saat internet sunucusuyla eşitlendi."), false, cx);
                    me.refresh_active_page(cx);
                }
                Err(e) => me.set_status(format!("{e:#}"), true, cx),
            });
        })
        .detach();
    }

    fn toggle_clock_24h(&mut self, use_24h: bool, cx: &mut Context<Self>) {
        self.datetime.use_24h = use_24h;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { sys_settings_b::set_clock_24h(use_24h) })
                .await;
            let _ = this.update(cx, |me, cx| match res {
                Ok(()) => {
                    me.set_status(t!("Saat biçimi güncellendi."), false, cx);
                    me.refresh_active_page(cx);
                }
                Err(e) => me.set_status(format!("{e:#}"), true, cx),
            });
        })
        .detach();
    }

    fn load_ext_handlers(&mut self, ext: String, cx: &mut Context<Self>) {
        self.editing_default_ext = Some(ext.clone());
        self.ext_handlers.clear();
        cx.notify();
        cx.spawn(async move |this, cx| {
            let apps = cx
                .background_executor()
                .spawn(async move {
                    let p = rf_win::openwith::picker_apps(&ext);
                    let mut all = p.recommended;
                    all.extend(p.others);
                    all
                })
                .await;
            let _ = this.update(cx, |me, cx| {
                me.ext_handlers = apps;
                cx.notify();
            });
        })
        .detach();
    }

    fn pick_default_handler(&mut self, ext: String, handler_id: String, handler_name: String, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { rf_win::openwith::set_default_for_ext(&ext, &handler_id, None) })
                .await;
            let _ = this.update(cx, |me, cx| match res {
                Ok(()) => {
                    me.editing_default_ext = None;
                    me.set_status(format!("{handler_name} {}", t!("varsayılan olarak ayarlandı.")), false, cx);
                    me.refresh_active_page(cx);
                }
                Err(e) => me.set_status(format!("{e:#}"), true, cx),
            });
        })
        .detach();
    }

    // ------------------------------------------------------------------ Page 5: Installed Apps

    fn render_apps_page(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut content = v_flex().gap_3();

        let q = self.apps_search_query.to_ascii_lowercase();
        let mut filtered: Vec<&InstalledApp> = self
            .apps
            .iter()
            .filter(|a| match self.apps_filter {
                AppFilter::All => true,
                AppFilter::Win32 => a.kind == AppKind::Win32,
                AppFilter::Msix => a.kind == AppKind::Msix,
            })
            .filter(|a| {
                q.is_empty()
                    || a.name.to_ascii_lowercase().contains(&q)
                    || a.publisher.to_ascii_lowercase().contains(&q)
            })
            .collect();

        match self.apps_sort {
            AppSort::Name => filtered.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase())),
            AppSort::SizeDesc => filtered.sort_by(|a, b| b.size_bytes.cmp(&a.size_bytes).then_with(|| a.name.cmp(&b.name))),
            AppSort::DateDesc => filtered.sort_by(|a, b| b.install_date.cmp(&a.install_date).then_with(|| a.name.cmp(&b.name))),
        }

        let total_shown = filtered.len();
        let total_all = self.apps.len();

        // Filter & Search bar card
        let toolbar = self
            .card(
                t!("Yüklü Uygulamalar"),
                Some(t!("Win32/MSI ve Microsoft Store (MSIX) uygulamalarını arayın, kaldırın veya kalıntılarını denetleyin.")),
                L::AppWindow,
                p,
            )
            .child(crate::text_menu::input(&self.apps_search_input))
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(
                                self.pill_button("apps-flt-all", format!("{} ({total_all})", t!("Tümü")), self.apps_filter == AppFilter::All, p)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.apps_filter = AppFilter::All;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                self.pill_button("apps-flt-win32", "Win32 / MSI", self.apps_filter == AppFilter::Win32, p)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.apps_filter = AppFilter::Win32;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                self.pill_button("apps-flt-msix", "Store / MSIX", self.apps_filter == AppFilter::Msix, p)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.apps_filter = AppFilter::Msix;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .items_center()
                            .child(div().text_xs().text_color(p.text_secondary).child(t!("Sırala:")))
                            .child(
                                self.pill_button("apps-sort-name", t!("Ad"), self.apps_sort == AppSort::Name, p)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.apps_sort = AppSort::Name;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                self.pill_button("apps-sort-size", t!("Boyut"), self.apps_sort == AppSort::SizeDesc, p)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.apps_sort = AppSort::SizeDesc;
                                        cx.notify();
                                    })),
                            )
                            .child(
                                self.pill_button("apps-sort-date", t!("Tarih"), self.apps_sort == AppSort::DateDesc, p)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.apps_sort = AppSort::DateDesc;
                                        cx.notify();
                                    })),
                            ),
                    ),
            );
        content = content.child(toolbar);

        // Leftover folder inspector panel (when triggered)
        if let Some((ref app_name, ref paths)) = self.app_leftovers {
            let mut lcard = v_flex()
                .p_3()
                .gap_2()
                .rounded(theme::RADIUS)
                .bg(p.accent.opacity(0.12))
                .border_1()
                .border_color(p.accent.opacity(0.5))
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            div()
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(format!("{app_name} — {}", t!("İlişkili klasörler"))),
                        )
                        .child(
                            self.pill_button("apps-leftover-close", t!("Kapat"), false, p)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.app_leftovers = None;
                                    cx.notify();
                                })),
                        ),
                );
            for (idx, path) in paths.iter().enumerate() {
                let open_path = path.clone();
                lcard = lcard.child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(div().flex_1().min_w_0().truncate().text_xs().text_color(p.text_secondary).child(path.to_string_lossy().into_owned()))
                        .child(
                            self.pill_button(ElementId::Name(format!("app-lo-open-{idx}").into()), t!("Klasörü aç"), false, p)
                                .on_click(cx.listener(move |_, _, _, _| {
                                    let p_open = open_path.clone();
                                    std::thread::spawn(move || {
                                        let _ = rf_win::shell::open(&p_open);
                                    });
                                })),
                        ),
                );
            }
            content = content.child(lcard);
        }

        // App rows (capped at 120 rendered rows for instant 60fps scrolling; narrow with search)
        let mut list = v_flex().gap_1p5();
        if filtered.is_empty() {
            list = list.child(
                div()
                    .p_4()
                    .rounded(theme::RADIUS)
                    .bg(p.card_bg)
                    .border_1()
                    .border_color(p.border)
                    .text_xs()
                    .text_color(p.text_secondary)
                    .child(t!("Eşleşen uygulama bulunamadı.")),
            );
        } else {
            if total_shown > 120 {
                list = list.child(
                    div()
                        .text_xs()
                        .text_color(p.text_secondary)
                        .child(format!("{} / {total_shown} ({})", 120, t!("daha fazlası için arayın"))),
                );
            }
            for (i, app) in filtered.into_iter().take(120).enumerate() {
                let app_uninst = app.clone();
                let app_mod = app.clone();
                let app_left = app.clone();
                let has_modify = app.kind == AppKind::Win32 && !app.modify_cmd.is_empty();
                let badge = if app.kind == AppKind::Msix { "MSIX" } else { "Win32" };
                let meta_parts: Vec<String> = [
                    (!app.publisher.is_empty()).then(|| app.publisher.clone()),
                    (!app.version.is_empty()).then(|| format!("v{}", app.version)),
                    (app.size_bytes > 0).then(|| rf_win::sys_util::format_bytes_iec(app.size_bytes)),
                    (!app.install_date.is_empty()).then(|| app.install_date.clone()),
                ]
                .into_iter()
                .flatten()
                .collect();

                list = list.child(
                    h_flex()
                        .p_3()
                        .gap_3()
                        .items_center()
                        .justify_between()
                        .rounded(theme::RADIUS_SM)
                        .bg(p.card_bg)
                        .border_1()
                        .border_color(p.border)
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.))
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .items_center()
                                        .child(div().text_sm().font_weight(FontWeight::MEDIUM).truncate().child(app.name.clone()))
                                        .child(
                                            div()
                                                .px_1p5()
                                                .py(px(1.))
                                                .rounded(px(4.))
                                                .bg(p.hover)
                                                .text_size(px(10.))
                                                .text_color(p.text_secondary)
                                                .child(badge),
                                        ),
                                )
                                .child(div().text_xs().text_color(p.text_secondary).truncate().child(meta_parts.join(" · "))),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .flex_shrink_0()
                                .child(
                                    self.pill_button(ElementId::Name(format!("app-lo-{i}").into()), t!("Klasörler"), false, p)
                                        .on_click(cx.listener(move |this, _, _, cx| this.scan_app_leftovers(app_left.clone(), cx))),
                                )
                                .when(has_modify, |row| {
                                    row.child(
                                        self.pill_button(ElementId::Name(format!("app-mod-{i}").into()), t!("Değiştir"), false, p)
                                            .on_click(cx.listener(move |this, _, _, cx| this.uninstall_app(app_mod.clone(), true, cx))),
                                    )
                                })
                                .child(
                                    self.pill_button(ElementId::Name(format!("app-uninst-{i}").into()), t!("Kaldır"), false, p)
                                        .on_click(cx.listener(move |this, _, _, cx| this.uninstall_app(app_uninst.clone(), false, cx))),
                                ),
                        ),
                );
            }
        }
        content = content.child(list);
        content.into_any_element()
    }

    // ------------------------------------------------------------------ Page 6: Storage & Disk Cleanup

    fn render_storage_page(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut content = v_flex().gap_3();

        // Drives overview + per-drive Recycle Bin quota card
        let mut drives_card = self.card(
            t!("Sürücüler ve Geri Dönüşüm Kutusu Sınırları"),
            Some(t!("Disk doluluk oranları ve sürücü başına Geri Dönüşüm Kutusu maksimum boyutu.")),
            L::HardDrive,
            p,
        );
        for (i, d) in self.storage.drives.iter().enumerate() {
            let bar_col: Hsla = if d.used_pct >= 90 {
                rgb(0xEF4444).into()
            } else if d.used_pct >= 75 {
                rgb(0xF59E0B).into()
            } else {
                p.accent
            };
            let title = if d.label.is_empty() {
                format!("Local Disk ({}:)", d.letter)
            } else {
                format!("{} ({}:)", d.label, d.letter)
            };
            let frac = (d.used_pct as f32 / 100.0).clamp(0.0, 1.0);
            let mut drive_box = v_flex()
                .p_3()
                .gap_2()
                .rounded(theme::RADIUS_SM)
                .bg(p.window_bg.opacity(0.45))
                .border_1()
                .border_color(p.border)
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(title))
                                .child(div().text_xs().text_color(p.text_secondary).child(d.fs.clone())),
                        )
                        .child(div().text_xs().font_weight(FontWeight::MEDIUM).child(format!(
                            "{} / {} ({}% · {} {})",
                            rf_win::sys_util::format_bytes_iec(d.used_bytes),
                            rf_win::sys_util::format_bytes_iec(d.total_bytes),
                            d.used_pct,
                            rf_win::sys_util::format_bytes_iec(d.free_bytes),
                            t!("boş")
                        ))),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(8.))
                        .rounded_full()
                        .bg(p.hover)
                        .overflow_hidden()
                        .child(div().h_full().w(relative(frac)).rounded_full().bg(bar_col)),
                );

            if let Some(ref guid) = d.volume_guid {
                let cur_mb = d.recycle_max_mb.unwrap_or(0);
                let mut q_row = h_flex().flex_wrap().gap_1p5().items_center().child(
                    div()
                        .text_xs()
                        .text_color(p.text_secondary)
                        .child(format!("{}:", t!("Geri Dönüşüm Kutusu sınırı"))),
                );
                for (qi, &(mb, lbl)) in RECYCLE_QUOTA_MB_OPTIONS.iter().enumerate() {
                    let g_clone = guid.clone();
                    let active = cur_mb == mb;
                    q_row = q_row.child(
                        self.pill_button(ElementId::Name(format!("rb-q-{i}-{qi}").into()), lbl, active, p)
                            .on_click(cx.listener(move |this, _, _, cx| this.update_recycle_quota(g_clone.clone(), mb, cx))),
                    );
                }
                drive_box = drive_box.child(q_row);
            }
            drives_card = drives_card.child(drive_box);
        }
        content = content.child(drives_card);

        // Disk Cleanup buckets card
        let reclaim_summary = format!(
            "{}: {} · {}: {}",
            t!("Temizlenebilir toplam"),
            rf_win::sys_util::format_bytes_iec(self.storage.total_reclaimable_bytes),
            t!("İndirilenler"),
            rf_win::sys_util::format_bytes_iec(self.storage.downloads_bytes)
        );
        let mut clean_card = self
            .card(
                t!("Geçici Dosyalar ve Disk Temizleme"),
                Some(t!("Kullanımda olan dosyalar güvenle atlanır; temizlik anında yer açar.")),
                L::Trash,
                p,
            )
            .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(p.accent).child(reclaim_summary));

        for (i, b) in self.storage.buckets.iter().enumerate() {
            let (lbl, desc) = match b.id {
                CleanupBucketId::UserTemp => (t!("Kullanıcı Geçici Dosyaları (%TEMP%)"), t!("Uygulamaların bıraktığı geçici kurulum ve önbellek dosyaları.")),
                CleanupBucketId::WindowsTemp => (t!("Windows Geçici Dosyaları"), t!("C:\\Windows\\Temp altındaki sistem geçici dosyaları.")),
                CleanupBucketId::WindowsUpdateCache => (t!("Windows Update İndirme Önbelleği"), t!("Kurulumu tamamlanmış eski güncelleme paketleri.")),
                CleanupBucketId::ShaderCache => (t!("DirectX Gölgelendirici Önbelleği"), t!("Oyunlar ve uygulamalar tarafından yeniden oluşturulabilen GPU önbelleği.")),
                CleanupBucketId::RecycleBin => (t!("Geri Dönüşüm Kutusu"), t!("Tüm sürücülerdeki silinmiş öğeleri kalıcı olarak boşaltır.")),
            };
            let busy = self.cleaning_bucket == Some(b.id);
            let bid = b.id;
            clean_card = clean_card.child(
                h_flex()
                    .p_3()
                    .gap_3()
                    .items_center()
                    .justify_between()
                    .rounded(theme::RADIUS_SM)
                    .bg(p.window_bg.opacity(0.45))
                    .border_1()
                    .border_color(p.border)
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(lbl))
                            .child(div().text_xs().text_color(p.text_secondary).child(desc)),
                    )
                    .child(
                        h_flex()
                            .gap_2p5()
                            .items_center()
                            .flex_shrink_0()
                            .child(
                                v_flex()
                                    .items_end()
                                    .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).child(rf_win::sys_util::format_bytes_iec(b.bytes)))
                                    .child(div().text_size(px(10.)).text_color(p.text_secondary).child(format!("{} {}", b.files, t!("öğe")))),
                            )
                            .child(
                                self.pill_button(
                                    ElementId::Name(format!("clean-btn-{i}").into()),
                                    if busy { t!("Temizleniyor…") } else { t!("Temizle") },
                                    b.bytes > 0 && !busy,
                                    p,
                                )
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if !busy {
                                        this.clean_bucket(bid, cx);
                                    }
                                })),
                            ),
                    ),
            );
        }
        content = content.child(clean_card);
        content.into_any_element()
    }

    // ------------------------------------------------------------------ Page 7: Network & Adapters

    fn render_network_page(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut content = v_flex().gap_3();

        // Adapters & DNS card
        let mut adapter_card = self.card(
            t!("Ağ Bağdaştırıcıları ve DNS"),
            Some(t!("Aktif bağlantıları inceleyin ve tek tıkla DNS sunucusunu değiştirin.")),
            L::Network,
            p,
        );

        let mut ad_tabs = h_flex().flex_wrap().gap_1p5();
        for (i, a) in self.network.adapters.iter().enumerate() {
            let sel = i == self.selected_adapter;
            let dot = if a.up { "● " } else { "○ " };
            ad_tabs = ad_tabs.child(
                self.pill_button(
                    ElementId::Name(format!("net-ad-{i}").into()),
                    format!("{dot}{}", a.name),
                    sel,
                    p,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.selected_adapter = i;
                    cx.notify();
                })),
            );
        }
        adapter_card = adapter_card.child(ad_tabs);

        if let Some(a) = self.network.adapters.get(self.selected_adapter) {
            let speed_txt = a.speed_mbps.map(|s| format!("{s} Mbps")).unwrap_or_else(|| "—".into());
            let dns_txt = if a.dns.is_empty() { "—".into() } else { a.dns.join(", ") };
            let kv = |k: &'static str, v: String| {
                h_flex()
                    .justify_between()
                    .py(px(3.))
                    .border_b_1()
                    .border_color(p.divider)
                    .text_xs()
                    .child(div().text_color(p.text_secondary).child(k))
                    .child(div().font_weight(FontWeight::MEDIUM).child(v))
            };
            adapter_card = adapter_card
                .child(
                    v_flex()
                        .p_3()
                        .rounded(theme::RADIUS_SM)
                        .bg(p.window_bg.opacity(0.45))
                        .border_1()
                        .border_color(p.border)
                        .child(kv(t!("Aygıt"), a.description.clone()))
                        .child(kv("IPv4", if a.ipv4.is_empty() { "—".into() } else { a.ipv4.clone() }))
                        .child(kv("IPv6", if a.ipv6.is_empty() { "—".into() } else { a.ipv6.clone() }))
                        .child(kv(t!("Ağ geçidi"), if a.gateway.is_empty() { "—".into() } else { a.gateway.clone() }))
                        .child(kv("DNS", dns_txt))
                        .child(kv("MAC", if a.mac.is_empty() { "—".into() } else { a.mac.clone() }))
                        .child(kv(t!("Bağlantı hızı"), speed_txt)),
                )
                .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(p.text_secondary).child(t!("Hızlı IPv4 DNS değiştirici")));

            let mut dns_row = h_flex().flex_wrap().gap_1p5();
            for (di, &(lbl, p1, p2)) in DNS_PRESETS.iter().enumerate() {
                let active = match p1 {
                    Some(ip) => a.dns.iter().any(|d| d == ip),
                    None => false,
                };
                let ad_name = a.name.clone();
                let s1 = p1.map(str::to_string);
                let s2 = p2.map(str::to_string);
                dns_row = dns_row.child(
                    self.pill_button(ElementId::Name(format!("dns-p-{di}").into()), lbl, active, p)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.apply_dns_preset(ad_name.clone(), s1.clone(), s2.clone(), cx);
                        })),
                );
            }
            adapter_card = adapter_card.child(dns_row);

            let ad_custom = a.name.clone();
            adapter_card = adapter_card.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(div().flex_1().child(crate::text_menu::input(&self.dns_custom_input)))
                    .child(
                        self.pill_button("dns-custom-apply", t!("Özel DNS uygula"), true, p)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                let raw = this.dns_custom_input.read(cx).value().trim().to_string();
                                let mut parts = raw.split([',', ' ', ';']).map(str::trim).filter(|s| !s.is_empty());
                                if let Some(first) = parts.next() {
                                    let second = parts.next().map(str::to_string);
                                    this.apply_dns_preset(ad_custom.clone(), Some(first.to_string()), second, cx);
                                }
                            })),
                    ),
            );
        }
        content = content.child(adapter_card);

        // System Proxy card
        let proxy_on = self.network.proxy.enabled;
        let proxy_card = self
            .card(
                t!("Sistem Proxy Sunucusu"),
                Some(t!("Windows ve tarayıcılar için manuel HTTP/HTTPS proxy ayarlarını yönetin.")),
                L::Globe,
                p,
            )
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        v_flex()
                            .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(t!("Proxy sunucusu kullan")))
                            .child(div().text_xs().text_color(p.text_secondary).child(if self.network.proxy.server.is_empty() {
                                t!("Sunucu tanımlı değil").to_string()
                            } else {
                                format!("{}: {}", t!("Geçerli"), self.network.proxy.server)
                            })),
                    )
                    .child(
                        self.toggle_switch("net-proxy-toggle", proxy_on, p)
                            .on_click(cx.listener(move |this, _, _, cx| this.save_proxy(!proxy_on, cx))),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().child(crate::text_menu::input(&self.proxy_server_input)))
                    .child(div().flex_1().child(crate::text_menu::input(&self.proxy_bypass_input)))
                    .child(
                        self.pill_button("net-proxy-save", t!("Kaydet"), true, p)
                            .on_click(cx.listener(move |this, _, _, cx| this.save_proxy(proxy_on, cx))),
                    ),
            );
        content = content.child(proxy_card);

        // Saved Wi-Fi Profiles & Keys card
        if !self.network.wifi_profiles.is_empty() {
            let mut wifi_card = self.card(
                t!("Kayıtlı Wi-Fi Ağları"),
                Some(t!("Kayıtlı Wi-Fi profillerini görün ve güvenlik anahtarını tek tıkla kopyalayın.")),
                L::Wifi,
                p,
            );
            for (i, prof) in self.network.wifi_profiles.iter().enumerate() {
                let revealed = self.revealed_wifi_keys.get(&prof.ssid).cloned();
                let guid = prof.interface_guid.clone();
                let ssid = prof.ssid.clone();
                let pw_copy = revealed.clone();
                wifi_card = wifi_card.child(
                    h_flex()
                        .p_2p5()
                        .justify_between()
                        .items_center()
                        .rounded(theme::RADIUS_SM)
                        .bg(p.window_bg.opacity(0.45))
                        .border_1()
                        .border_color(p.border)
                        .child(
                            v_flex()
                                .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(prof.ssid.clone()))
                                .when_some(revealed, |v, pw| {
                                    v.child(div().text_xs().text_color(p.accent).child(pw))
                                }),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .when_some(pw_copy, |r, pw| {
                                    r.child(
                                        self.pill_button(ElementId::Name(format!("wifi-cp-{i}").into()), t!("Kopyala"), false, p)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                cx.write_to_clipboard(ClipboardItem::new_string(pw.clone()));
                                                this.set_status(t!("Wi-Fi parolası kopyalandı."), false, cx);
                                            })),
                                    )
                                })
                                .child(
                                    self.pill_button(ElementId::Name(format!("wifi-key-{i}").into()), t!("Parolayı göster"), false, p)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.reveal_wifi_key(guid.clone(), ssid.clone(), cx);
                                        })),
                                ),
                        ),
                );
            }
            content = content.child(wifi_card);
        }

        // VPN Profiles card
        let mut vpn_card = self.card(
            "VPN",
            Some(t!("Windows RAS VPN profillerine doğrudan bağlanın veya bağlantıyı kesin.")),
            L::ShieldCheck,
            p,
        );
        if self.network.vpn_profiles.is_empty() {
            vpn_card = vpn_card.child(div().text_xs().text_color(p.text_secondary).child(t!("Kayıtlı Windows VPN profili bulunamadı.")));
        } else {
            for (i, vpn) in self.network.vpn_profiles.iter().enumerate() {
                let name = vpn.name.clone();
                let conn = vpn.connected;
                vpn_card = vpn_card.child(
                    h_flex()
                        .p_2p5()
                        .justify_between()
                        .items_center()
                        .rounded(theme::RADIUS_SM)
                        .bg(p.window_bg.opacity(0.45))
                        .border_1()
                        .border_color(p.border)
                        .child(
                            v_flex()
                                .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(vpn.name.clone()))
                                .child(div().text_xs().text_color(p.text_secondary).child(if conn { t!("Bağlı") } else { t!("Bağlı değil") })),
                        )
                        .child(
                            self.pill_button(
                                ElementId::Name(format!("vpn-btn-{i}").into()),
                                if conn { t!("Bağlantıyı kes") } else { t!("Bağlan") },
                                !conn,
                                p,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle_vpn(name.clone(), !conn, cx))),
                        ),
                );
            }
        }
        content = content.child(vpn_card);

        content.into_any_element()
    }

    // ------------------------------------------------------------------ Page 8: Date/Time & Default Apps

    fn render_datetime_page(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let mut content = v_flex().gap_3();
        let dt = &self.datetime;

        // Clock, Format & NTP card
        let use_24h = dt.use_24h;
        let clock_card = self
            .card(
                t!("Tarih, Saat ve NTP Senkronizasyonu"),
                Some(t!("Yerel sistem saati, 24 saat biçimi ve internet zaman sunucusu.")),
                L::Clock,
                p,
            )
            .child(
                h_flex()
                    .p_3()
                    .justify_between()
                    .items_center()
                    .rounded(theme::RADIUS_SM)
                    .bg(p.accent.opacity(0.12))
                    .border_1()
                    .border_color(p.accent.opacity(0.45))
                    .child(
                        v_flex()
                            .child(div().text_2xl().font_weight(FontWeight::BOLD).child(dt.local_time_str.clone()))
                            .child(div().text_xs().text_color(p.text_secondary).child(format!("{} · {}", dt.local_date_str, dt.current_tz_display))),
                    )
                    .child(
                        v_flex()
                            .items_end()
                            .gap_1p5()
                            .child(
                                self.pill_button("dt-ntp-sync", t!("Şimdi eşitle"), true, p)
                                    .on_click(cx.listener(|this, _, _, cx| this.sync_ntp_now(cx))),
                            )
                            .child(div().text_size(px(10.)).text_color(p.text_secondary).child(format!("NTP: {}", dt.ntp_server))),
                    ),
            )
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).child(t!("24 saat biçimi kullan")))
                    .child(
                        self.toggle_switch("dt-24h-toggle", use_24h, p)
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle_clock_24h(!use_24h, cx))),
                    ),
            );
        content = content.child(clock_card);

        // Searchable Time Zone picker card
        let tz_q = self.tz_search_query.to_ascii_lowercase();
        let matching_tzs: Vec<&sys_settings_b::TimeZoneEntry> = dt
            .timezones
            .iter()
            .filter(|z| {
                tz_q.is_empty()
                    || z.display.to_ascii_lowercase().contains(&tz_q)
                    || z.id.to_ascii_lowercase().contains(&tz_q)
            })
            .take(12)
            .collect();

        let mut tz_card = self
            .card(
                t!("Saat Dilimi"),
                Some(t!("İstediğiniz saat dilimini arayın ve tek tıkla geçiş yapın.")),
                L::Globe,
                p,
            )
            .child(crate::text_menu::input(&self.tz_search_input));

        let mut tz_list = v_flex().gap_1();
        for (i, tz) in matching_tzs.into_iter().enumerate() {
            let active = tz.id.eq_ignore_ascii_case(&dt.current_tz_id);
            let tz_id = tz.id.clone();
            tz_list = tz_list.child(
                h_flex()
                    .id(ElementId::Name(format!("tz-row-{i}").into()))
                    .px_3()
                    .py_1p5()
                    .justify_between()
                    .items_center()
                    .rounded(theme::RADIUS_SM)
                    .bg(if active { p.accent.opacity(0.14) } else { p.window_bg.opacity(0.4) })
                    .border_1()
                    .border_color(if active { p.accent } else { p.border })
                    .cursor_pointer()
                    .hover(|s| s.bg(p.hover))
                    .on_click(cx.listener(move |this, _, _, cx| this.set_timezone(tz_id.clone(), cx)))
                    .child(div().text_xs().font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL }).child(tz.display.clone()))
                    .when(active, |r| r.child(Icon::new(L::Check).size(px(13.)).text_color(p.accent))),
            );
        }
        tz_card = tz_card.child(tz_list);
        content = content.child(tz_card);

        // Default Apps (common file extensions) card
        let mut def_card = self.card(
            t!("Varsayılan Uygulamalar"),
            Some(t!("Yaygın dosya türlerinin varsayılan uygulamalarını görüntüleyin ve değiştirin.")),
            L::Layers,
            p,
        );
        for (i, row) in dt.default_exts.iter().enumerate() {
            let ext_str = row.ext.clone();
            let editing = self.editing_default_ext.as_deref() == Some(row.ext.as_str());
            let mut ext_box = v_flex()
                .p_2p5()
                .gap_2()
                .rounded(theme::RADIUS_SM)
                .bg(p.window_bg.opacity(0.45))
                .border_1()
                .border_color(if editing { p.accent } else { p.border })
                .child(
                    h_flex()
                        .justify_between()
                        .items_center()
                        .gap_2()
                        .child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .px_2()
                                        .py(px(2.))
                                        .rounded(px(4.))
                                        .bg(p.accent.opacity(0.16))
                                        .text_xs()
                                        .font_weight(FontWeight::BOLD)
                                        .text_color(p.accent)
                                        .child(row.ext.clone()),
                                )
                                .child(
                                    v_flex()
                                        .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).child(row.category))
                                        .child(div().text_xs().text_color(p.text_secondary).truncate().child(row.current_app.clone())),
                                ),
                        )
                        .child(
                            self.pill_button(
                                ElementId::Name(format!("def-chg-{i}").into()),
                                if editing { t!("Kapat") } else { t!("Değiştir") },
                                editing,
                                p,
                            )
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if editing {
                                    this.editing_default_ext = None;
                                    cx.notify();
                                } else {
                                    this.load_ext_handlers(ext_str.clone(), cx);
                                }
                            })),
                        ),
                );

            if editing {
                let mut h_row = h_flex().flex_wrap().gap_1p5();
                if self.ext_handlers.is_empty() {
                    h_row = h_row.child(div().text_xs().text_color(p.text_secondary).child(t!("Kayıtlı uygulama aranıyor…")));
                } else {
                    for (hi, h) in self.ext_handlers.iter().take(10).enumerate() {
                        let ext_c = row.ext.clone();
                        let hid = h.id.clone();
                        let hname = h.name.clone();
                        h_row = h_row.child(
                            self.pill_button(ElementId::Name(format!("def-h-{i}-{hi}").into()), h.name.clone(), false, p)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.pick_default_handler(ext_c.clone(), hid.clone(), hname.clone(), cx);
                                })),
                        );
                    }
                }
                ext_box = ext_box.child(h_row);
            }
            def_card = def_card.child(ext_box);
        }
        content = content.child(def_card);

        content.into_any_element()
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
                )
                .child(
                    h_flex()
                        .id("hub-open-admin")
                        .px_2p5()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .rounded(theme::RADIUS_SM)
                        .cursor_pointer()
                        .hover(|s| s.bg(p.hover))
                        .on_click(cx.listener(|_, _, _, cx| {
                            crate::sys_admin_suite::open_tab(crate::sys_admin_suite::AdminTab::Services, cx);
                        }))
                        .child(Icon::new(L::Server).size(px(13.)).text_color(p.text_secondary))
                        .child(div().text_xs().text_color(p.text_secondary).child(t!("Sistem Yönetimi"))),
                ),
        );

        // Right page content
        let win_uri = self.page.windows_uri();
        let vp_w = window.viewport_size().width;
        let page_body: AnyElement = match self.page {
            SettingsPage::Display => self.render_display_page(vp_w, &p, cx),
            SettingsPage::Sound => self.render_sound_page(&p, cx),
            SettingsPage::Power => self.render_power_page(&p, cx),
            SettingsPage::Personalization => self.render_personalization_page(&p, cx),
            SettingsPage::Apps => self.render_apps_page(&p, cx),
            SettingsPage::Storage => self.render_storage_page(&p, cx),
            SettingsPage::Network => self.render_network_page(&p, cx),
            SettingsPage::DateTime => self.render_datetime_page(&p, cx),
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
        assert_eq!(SettingsPage::from_ms_settings_uri("ms-settings:appsfeatures"), Some(SettingsPage::Apps));
        assert_eq!(SettingsPage::from_ms_settings_uri("ms-settings:storagesense"), Some(SettingsPage::Storage));
        assert_eq!(SettingsPage::from_ms_settings_uri("ms-settings:network"), Some(SettingsPage::Network));
        assert_eq!(SettingsPage::from_ms_settings_uri("ms-settings:dateandtime"), Some(SettingsPage::DateTime));
        assert_eq!(SettingsPage::from_ms_settings_uri("ms-settings:defaultapps"), Some(SettingsPage::DateTime));
        // Unhandled Windows-only pages cleanly fall through to Microsoft Settings
        assert_eq!(SettingsPage::from_ms_settings_uri("ms-settings:windowsupdate"), None);
        assert_eq!(SettingsPage::from_ms_settings_uri("ms-settings:privacy-location"), None);
        assert_eq!(SettingsPage::from_ms_settings_uri("DisplaySwitch.exe"), None);
    }
}
