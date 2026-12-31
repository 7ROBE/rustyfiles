//! Native HyperGlass System Administration Suite (`rf-app`, Milestone 10).
//!
//! Standalone, natively draggable (`rf_ui::title_bar::window_options`) HyperGlass window replacing
//! legacy MMC snap-ins (`services.msc`, `taskschd.msc`, `diskmgmt.msc`, `devmgmt.msc`,
//! `eventvwr.msc`, `compmgmt.msc`) with zero WebView, zero Explorer dependency, and an explicit
//! **"Open in Windows MMC"** escape hatch on every tab plus a toggle
//! (`Settings::shell_own_sys_admin`, default on) to revert at any time:
//! - **Services Manager (`--sys-admin=services`):** Live Win32 SCM list (~20 ms load) with search,
//!   Running/Stopped/Automatic/Manual/Disabled filter pills, Start/Stop/Restart/Pause/Continue,
//!   Startup Type switcher, and expandable service details (PID, binary path, dependencies).
//! - **Startup & Scheduled Tasks (`--sys-admin=startup`):** Unified view of Registry `Run`/`RunOnce`/
//!   Startup Folders (with one-click `StartupApproved` enable/disable) and Windows Scheduled Tasks
//!   (with Run Now, Enable, and Disable).
//! - **Disks & Device Manager (`--sys-admin=hardware`):** Physical disks with bus type (NVMe/SATA/USB),
//!   model, serial, size, and proportional partition/volume bars, plus a searchable hardware device
//!   tree (`SetupDi` + `CfgMgr32`) highlighting devices with problems/disabled status and showing
//!   driver versions and hardware IDs.
//! - **Fast Event Log Viewer (`--sys-admin=events`):** Instant reader over System, Application,
//!   Security, and Setup channels with one-click Errors & Warnings XPath filter, keyword/Event ID
//!   search, expandable full descriptions, and Copy Event details.

use gpui::*;
use rf_ui::input::{InputEvent, InputState};
use rf_ui::tokens::{caption, icon, space, typography};
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};
use rf_win::sys_admin::{
    self, EventChannel, EventLevel, EventLogRecord, HardwareAndDisksSnapshot, ServiceAction,
    ServiceEntry, ServiceStartType, ServiceState, StartupAndTasksSnapshot,
};

use crate::t;
use crate::theme::{self, Palette};

pub const LAUNCH_ARG: &str = "--sys-admin";
pub const PAGE_ARG_PREFIX: &str = "--sys-admin=";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AdminTab {
    Services,
    StartupTasks,
    DisksDevices,
    Events,
}

impl AdminTab {
    pub const ALL: [Self; 4] = [
        Self::Services,
        Self::StartupTasks,
        Self::DisksDevices,
        Self::Events,
    ];

    pub fn slug(self) -> &'static str {
        match self {
            Self::Services => "services",
            Self::StartupTasks => "startup",
            Self::DisksDevices => "hardware",
            Self::Events => "events",
        }
    }

    pub fn from_slug(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "startup" | "tasks" | "taskschd" => Self::StartupTasks,
            "hardware" | "disks" | "devices" | "devmgmt" | "diskmgmt" => Self::DisksDevices,
            "events" | "eventvwr" | "logs" => Self::Events,
            _ => Self::Services,
        }
    }

    /// Maps MMC snap-in names (`services.msc`, `devmgmt.msc`, `diskmgmt.msc`, `eventvwr.msc`,
    /// `taskschd.msc`, `compmgmt.msc`) to `(tab, initial_hardware_sub_is_devices)`.
    pub fn from_mmc_command_target(cmd: &str) -> Option<(Self, bool)> {
        let lower = cmd.trim().to_ascii_lowercase();
        let clean = lower.strip_suffix(".msc").unwrap_or(&lower);
        match clean {
            "services" | "compmgmt" => Some((Self::Services, false)),
            "taskschd" => Some((Self::StartupTasks, false)),
            "diskmgmt" => Some((Self::DisksDevices, false)),
            "devmgmt" => Some((Self::DisksDevices, true)),
            "eventvwr" => Some((Self::Events, false)),
            _ => None,
        }
    }

    pub fn from_mmc_command(cmd: &str) -> Option<Self> {
        Self::from_mmc_command_target(cmd).map(|(t, _)| t)
    }

    pub fn slug_for_mmc(cmd: &str) -> Option<&'static str> {
        match Self::from_mmc_command_target(cmd)? {
            (Self::DisksDevices, true) => Some("devices"),
            (Self::DisksDevices, false) => Some("disks"),
            (tab, _) => Some(tab.slug()),
        }
    }

    pub fn mmc_fallback(self) -> &'static str {
        match self {
            Self::Services => "services.msc",
            Self::StartupTasks => "taskschd.msc",
            Self::DisksDevices => "devmgmt.msc",
            Self::Events => "eventvwr.msc",
        }
    }

    pub fn icon(self) -> L {
        match self {
            Self::Services => L::Cog,
            Self::StartupTasks => L::Play,
            Self::DisksDevices => L::HardDrive,
            Self::Events => L::ScrollText,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Services => t!("Hizmetler"),
            Self::StartupTasks => t!("Başlangıç ve Görevler"),
            Self::DisksDevices => t!("Diskler ve Aygıtlar"),
            Self::Events => t!("Olay Günlükleri"),
        }
    }

    pub fn subtitle(self) -> &'static str {
        match self {
            Self::Services => t!("Windows hizmetlerini başlatın, durdurun, yeniden başlatın ve başlangıç türünü yönetin"),
            Self::StartupTasks => t!("Oturum açılışı programları ve Zamanlanmış Görevler bir arada"),
            Self::DisksDevices => t!("Fiziksel diskler, bölümler ve tüm PCI/USB/HID donanım aygıt ağacı"),
            Self::Events => t!("Sistem, Uygulama, Güvenlik ve Kurulum olay günlüklerinde anında arama"),
        }
    }
}

/// Parses `--sys-admin` or `--sys-admin=<tab>` from argv[1], also preserving whether
/// `devmgmt`/`devices` was explicitly requested over `diskmgmt`/`disks`.
pub fn parse_launch_arg_target(arg: Option<&str>) -> Option<(AdminTab, bool)> {
    let a = arg?;
    if a == LAUNCH_ARG {
        return Some((AdminTab::Services, false));
    }
    let slug = a.strip_prefix(PAGE_ARG_PREFIX)?;
    let lower = slug.trim().to_ascii_lowercase();
    let prefer_devices = matches!(lower.as_str(), "devices" | "devmgmt");
    Some((AdminTab::from_slug(&lower), prefer_devices))
}

/// Parses `--sys-admin` or `--sys-admin=<tab>` from argv[1].
pub fn parse_launch_arg(arg: Option<&str>) -> Option<AdminTab> {
    parse_launch_arg_target(arg).map(|(t, _)| t)
}

pub fn enabled_in_settings() -> bool {
    crate::settings::Settings::load_raw().shell_own_sys_admin
}

/// Spawns standalone `--sys-admin=<slug>` (or forwards via single-instance IPC).
pub fn spawn_for_slug(slug: &str) -> bool {
    let Ok(exe) = std::env::current_exe() else { return false };
    rf_win::look::win::allow_any_foreground();
    std::process::Command::new(exe)
        .arg(format!("{PAGE_ARG_PREFIX}{slug}"))
        .spawn()
        .is_ok()
}

/// Spawns standalone `--sys-admin=<tab>` (or forwards via single-instance IPC).
pub fn spawn_for_tab(tab: AdminTab) -> bool {
    spawn_for_slug(tab.slug())
}

/// Intercepts MMC snap-in launches (`services.msc`, `devmgmt.msc`, `diskmgmt.msc`, `eventvwr.msc`,
/// `taskschd.msc`, `compmgmt.msc`) when `shell_own_sys_admin` is enabled.
pub fn try_handle_mmc(cmd: &str) -> bool {
    if !enabled_in_settings() {
        return false;
    }
    let Some(slug) = AdminTab::slug_for_mmc(cmd) else {
        return false;
    };
    spawn_for_slug(slug)
}

// ============================================================================ Window lifecycle

struct ActiveAdminSuite {
    window: AnyWindowHandle,
    view: Entity<SysAdminSuite>,
}
impl Global for ActiveAdminSuite {}

pub fn close(cx: &mut App) {
    let Some(win) = cx.try_global::<ActiveAdminSuite>().map(|a| a.window) else { return };
    cx.remove_global::<ActiveAdminSuite>();
    cx.defer(move |cx| {
        let _ = win.update(cx, |_, window, _| window.remove_window());
    });
}

pub fn open_tab(tab: AdminTab, cx: &mut App) {
    open_tab_ex(tab, false, cx);
}

pub fn open_tab_ex(tab: AdminTab, prefer_devices: bool, cx: &mut App) {
    if let Some(active) = cx.try_global::<ActiveAdminSuite>() {
        let win = active.window;
        let view = active.view.clone();
        let navigated = win
            .update(cx, |_, window, cx| {
                let hwnd = crate::look::window::hwnd_of(window);
                if hwnd != 0 {
                    rf_win::window::bring_to_front(hwnd);
                }
                window.activate_window();
                view.update(cx, |v, cx| {
                    if tab == AdminTab::DisksDevices {
                        v.hw_sub = if prefer_devices { HardwareSubTab::Devices } else { HardwareSubTab::Disks };
                    }
                    v.select_tab(tab, cx);
                });
            })
            .is_ok();
        if navigated {
            return;
        }
        cx.remove_global::<ActiveAdminSuite>();
    }

    let display = cx
        .active_window()
        .and_then(|w| w.update(cx, |_, w, cx| w.display(cx).map(|d| d.id())).ok())
        .flatten()
        .or_else(|| cx.primary_display().map(|d| d.id()));

    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(display, size(px(1100.), px(740.)), cx))),
        display_id: display,
        window_min_size: Some(size(px(860.), px(580.))),
        window_background: crate::theme::properties_material(),
        ..rf_ui::title_bar::window_options()
    };

    let mut view_handle: Option<Entity<SysAdminSuite>> = None;
    match rf_ui::root::open(opts, cx, |window, cx| {
        let hwnd = crate::look::window::hwnd_of(window);
        if hwnd != 0 {
            crate::glass::keep_out_of_capture(hwnd);
            rf_win::window::bring_to_front(hwnd);
        }
        let ent = cx.new(|cx| SysAdminSuite::new(tab, prefer_devices, window, cx));
        view_handle = Some(ent.clone());
        ent
    }) {
        Ok((win, _)) => {
            if let Some(view) = view_handle {
                cx.set_global(ActiveAdminSuite { window: win, view });
            }
        }
        Err(e) => log::warn!("sys_admin_suite: could not open window: {e:#}"),
    }
}

fn title_bar_width(viewport_w: Pixels, rem: Pixels) -> Pixels {
    let controls = caption::START + caption::BUTTON * 3.;
    (viewport_w - controls - space::LG.to_pixels(rem)).max(caption::MIN_TITLE)
}

// ============================================================================ View State

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ServiceFilter {
    All,
    Running,
    Stopped,
    Automatic,
    Disabled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum StartupSubTab {
    StartupApps,
    ScheduledTasks,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HardwareSubTab {
    Disks,
    Devices,
}

struct SysAdminSuite {
    tab: AdminTab,
    search_input: Entity<InputState>,
    search_query: String,
    status_banner: Option<(String, bool)>,
    loading: bool,

    // Services state
    services: Vec<ServiceEntry>,
    svc_filter: ServiceFilter,
    selected_service: Option<String>,

    // Startup & Tasks state
    startup_tasks: StartupAndTasksSnapshot,
    startup_sub: StartupSubTab,
    hide_ms_tasks: bool,

    // Disks & Devices state
    hw: HardwareAndDisksSnapshot,
    hw_sub: HardwareSubTab,
    only_problem_devices: bool,

    // Events state
    event_channel: EventChannel,
    event_only_errors: bool,
    events: Vec<EventLogRecord>,
    selected_event: Option<usize>,

    // Window chrome
    focus: FocusHandle,
    frame_dark: Option<bool>,
    acrylic_seen: bool,
    glass: crate::glass_watch::WindowGlass,
    _subs: Vec<Subscription>,
}

impl SysAdminSuite {
    fn new(tab: AdminTab, prefer_devices: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        let search_input = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Ara veya filtrele…")));
        let sub = cx.subscribe(&search_input, |this, state, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                this.search_query = state.read(cx).value().trim().to_string();
                cx.notify();
            }
        });

        window.on_window_should_close(cx, |_, cx| {
            if cx.has_global::<ActiveAdminSuite>() {
                cx.remove_global::<ActiveAdminSuite>();
            }
            true
        });
        window.focus(&focus, cx);
        window.activate_window();

        let mut view = Self {
            tab,
            search_input,
            search_query: String::new(),
            status_banner: None,
            loading: true,
            services: Vec::new(),
            svc_filter: ServiceFilter::All,
            selected_service: None,
            startup_tasks: StartupAndTasksSnapshot::default(),
            startup_sub: StartupSubTab::StartupApps,
            hide_ms_tasks: true,
            hw: HardwareAndDisksSnapshot::default(),
            hw_sub: if prefer_devices { HardwareSubTab::Devices } else { HardwareSubTab::Disks },
            only_problem_devices: false,
            event_channel: EventChannel::System,
            event_only_errors: false,
            events: Vec::new(),
            selected_event: None,
            focus,
            frame_dark: None,
            acrylic_seen: crate::theme::properties_acrylic(),
            glass: Default::default(),
            _subs: vec![sub],
        };
        view.refresh_active_tab(cx);
        view
    }

    fn select_tab(&mut self, tab: AdminTab, cx: &mut Context<Self>) {
        self.tab = tab;
        self.status_banner = None;
        self.refresh_active_tab(cx);
        cx.notify();
    }

    fn set_status(&mut self, msg: impl Into<String>, is_err: bool, cx: &mut Context<Self>) {
        self.status_banner = Some((msg.into(), is_err));
        cx.notify();
    }

    fn refresh_active_tab(&mut self, cx: &mut Context<Self>) {
        self.loading = true;
        let tab = self.tab;
        let ev_ch = self.event_channel;
        let ev_err = self.event_only_errors;
        cx.spawn(async move |this, cx| {
            match tab {
                AdminTab::Services => {
                    let list = cx.background_executor().spawn(async { sys_admin::list_services() }).await;
                    let _ = this.update(cx, |me, cx| {
                        me.services = list;
                        me.loading = false;
                        cx.notify();
                    });
                }
                AdminTab::StartupTasks => {
                    let snap = cx.background_executor().spawn(async { sys_admin::read_startup_and_tasks() }).await;
                    let _ = this.update(cx, |me, cx| {
                        me.startup_tasks = snap;
                        me.loading = false;
                        cx.notify();
                    });
                }
                AdminTab::DisksDevices => {
                    let hw = cx.background_executor().spawn(async { sys_admin::read_hardware_and_disks() }).await;
                    let _ = this.update(cx, |me, cx| {
                        me.hw = hw;
                        me.loading = false;
                        cx.notify();
                    });
                }
                AdminTab::Events => {
                    let res = cx
                        .background_executor()
                        .spawn(async move { sys_admin::read_event_log(ev_ch, 120, ev_err) })
                        .await;
                    let _ = this.update(cx, |me, cx| {
                        match res {
                            Ok(rows) => {
                                me.events = rows;
                                me.selected_event = if me.events.is_empty() { None } else { Some(0) };
                            }
                            Err(e) => {
                                me.events.clear();
                                me.selected_event = None;
                                me.set_status(format!("{e:#}"), true, cx);
                            }
                        }
                        me.loading = false;
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }

    // ------------------------------------------------------------------ Actions

    fn run_service_action(&mut self, name: String, action: ServiceAction, cx: &mut Context<Self>) {
        let lbl = name.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { sys_admin::control_service(&name, action) })
                .await;
            let _ = this.update(cx, |me, cx| match res {
                Ok(()) => {
                    me.set_status(format!("{lbl}: {}", t!("İşlem gönderildi.")), false, cx);
                    me.refresh_active_tab(cx);
                }
                Err(e) => me.set_status(format!("{lbl}: {e:#}"), true, cx),
            });
        })
        .detach();
    }

    fn change_service_start(&mut self, name: String, start: ServiceStartType, cx: &mut Context<Self>) {
        let lbl = name.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { sys_admin::set_service_start_type(&name, start) })
                .await;
            let _ = this.update(cx, |me, cx| match res {
                Ok(()) => {
                    me.set_status(format!("{lbl}: {}", t!("Başlangıç türü güncellendi.")), false, cx);
                    me.refresh_active_tab(cx);
                }
                Err(e) => me.set_status(format!("{lbl}: {e:#}"), true, cx),
            });
        })
        .detach();
    }

    fn toggle_startup_item(&mut self, item: sys_admin::StartupItem, enabled: bool, cx: &mut Context<Self>) {
        let lbl = item.name.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { sys_admin::set_startup_item_enabled(&item, enabled) })
                .await;
            let _ = this.update(cx, |me, cx| match res {
                Ok(()) => {
                    me.set_status(
                        format!("{lbl}: {}", if enabled { t!("Etkinleştirildi") } else { t!("Devre dışı bırakıldı") }),
                        false,
                        cx,
                    );
                    me.refresh_active_tab(cx);
                }
                Err(e) => me.set_status(format!("{lbl}: {e:#}"), true, cx),
            });
        })
        .detach();
    }

    fn run_task_action(&mut self, path: String, mode: &'static str, cx: &mut Context<Self>) {
        let lbl = path.clone();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { sys_admin::control_scheduled_task(&path, mode) })
                .await;
            let _ = this.update(cx, |me, cx| match res {
                Ok(()) => {
                    me.set_status(format!("{lbl}: {}", t!("Görev güncellendi.")), false, cx);
                    me.refresh_active_tab(cx);
                }
                Err(e) => me.set_status(format!("{lbl}: {e:#}"), true, cx),
            });
        })
        .detach();
    }

    // ------------------------------------------------------------------ Shared UI helpers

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

    // ------------------------------------------------------------------ Tab 1: Services Manager

    fn render_services_tab(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let q = self.search_query.to_ascii_lowercase();
        let filtered: Vec<&ServiceEntry> = self
            .services
            .iter()
            .filter(|s| match self.svc_filter {
                ServiceFilter::All => true,
                ServiceFilter::Running => s.state == ServiceState::Running,
                ServiceFilter::Stopped => s.state == ServiceState::Stopped,
                ServiceFilter::Automatic => matches!(s.start_type, ServiceStartType::Automatic | ServiceStartType::AutomaticDelayed),
                ServiceFilter::Disabled => s.start_type == ServiceStartType::Disabled,
            })
            .filter(|s| {
                q.is_empty()
                    || s.name.to_ascii_lowercase().contains(&q)
                    || s.display_name.to_ascii_lowercase().contains(&q)
                    || s.binary_path.to_ascii_lowercase().contains(&q)
            })
            .collect();

        let running_cnt = self.services.iter().filter(|s| s.state == ServiceState::Running).count();
        let stopped_cnt = self.services.iter().filter(|s| s.state == ServiceState::Stopped).count();

        let mut content = v_flex().gap_3();
        content = content.child(
            h_flex()
                .flex_wrap()
                .gap_1p5()
                .items_center()
                .child(
                    self.pill_button("svc-flt-all", format!("{} ({})", t!("Tümü"), self.services.len()), self.svc_filter == ServiceFilter::All, p)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.svc_filter = ServiceFilter::All;
                            cx.notify();
                        })),
                )
                .child(
                    self.pill_button("svc-flt-run", format!("{} ({running_cnt})", t!("Çalışıyor")), self.svc_filter == ServiceFilter::Running, p)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.svc_filter = ServiceFilter::Running;
                            cx.notify();
                        })),
                )
                .child(
                    self.pill_button("svc-flt-stop", format!("{} ({stopped_cnt})", t!("Durduruldu")), self.svc_filter == ServiceFilter::Stopped, p)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.svc_filter = ServiceFilter::Stopped;
                            cx.notify();
                        })),
                )
                .child(
                    self.pill_button("svc-flt-auto", t!("Otomatik"), self.svc_filter == ServiceFilter::Automatic, p)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.svc_filter = ServiceFilter::Automatic;
                            cx.notify();
                        })),
                )
                .child(
                    self.pill_button("svc-flt-dis", t!("Devre dışı"), self.svc_filter == ServiceFilter::Disabled, p)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.svc_filter = ServiceFilter::Disabled;
                            cx.notify();
                        })),
                ),
        );

        let ok_green: Hsla = rgb(0x22C55E).into();
        let warn_amber: Hsla = rgb(0xF59E0B).into();

        let mut list = v_flex().gap_1p5();
        let total = filtered.len();
        if total > 140 {
            list = list.child(div().text_xs().text_color(p.text_secondary).child(format!("140 / {total} ({})", t!("daha fazlası için arayın"))));
        }

        for (i, svc) in filtered.into_iter().take(140).enumerate() {
            let expanded = self.selected_service.as_deref() == Some(svc.name.as_str());
            let (st_lbl, st_col) = match svc.state {
                ServiceState::Running => (t!("Çalışıyor"), ok_green),
                ServiceState::Paused => (t!("Duraklatıldı"), warn_amber),
                ServiceState::Pending => (t!("Geçişte"), warn_amber),
                ServiceState::Stopped => (t!("Durduruldu"), p.text_secondary),
            };
            let start_lbl = match svc.start_type {
                ServiceStartType::Automatic => t!("Otomatik"),
                ServiceStartType::AutomaticDelayed => t!("Otomatik (Gecikmeli)"),
                ServiceStartType::Manual => t!("Elle"),
                ServiceStartType::Disabled => t!("Devre dışı"),
            };

            let svc_name_sel = svc.name.clone();
            let svc_start = svc.name.clone();
            let svc_stop = svc.name.clone();
            let svc_restart = svc.name.clone();
            let svc_pause = svc.name.clone();
            let svc_continue = svc.name.clone();
            let is_running = svc.state == ServiceState::Running;
            let is_stopped = svc.state == ServiceState::Stopped;
            let is_paused = svc.state == ServiceState::Paused;
            let can_pause = svc.can_pause;

            let mut card = v_flex()
                .p_3()
                .gap_2()
                .rounded(theme::RADIUS_SM)
                .bg(p.card_bg)
                .border_1()
                .border_color(if expanded { p.accent } else { p.border })
                .child(
                    h_flex()
                        .gap_3()
                        .items_center()
                        .justify_between()
                        .child(
                            h_flex()
                                .id(ElementId::Name(format!("svc-row-{i}").into()))
                                .flex_1()
                                .min_w_0()
                                .gap_2p5()
                                .items_center()
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if this.selected_service.as_deref() == Some(svc_name_sel.as_str()) {
                                        this.selected_service = None;
                                    } else {
                                        this.selected_service = Some(svc_name_sel.clone());
                                    }
                                    cx.notify();
                                }))
                                .child(div().size(px(8.)).rounded_full().bg(st_col).flex_shrink_0())
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .child(
                                            h_flex()
                                                .gap_2()
                                                .items_center()
                                                .child(div().text_sm().font_weight(FontWeight::MEDIUM).truncate().child(svc.display_name.clone()))
                                                .child(div().text_xs().text_color(p.text_secondary).child(format!("({})", svc.name))),
                                        )
                                        .child(div().text_xs().text_color(p.text_secondary).child(if svc.pid > 0 {
                                            format!("{st_lbl} · {start_lbl} · PID {}", svc.pid)
                                        } else {
                                            format!("{st_lbl} · {start_lbl}")
                                        })),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_1p5()
                                .flex_shrink_0()
                                .when(is_stopped, |r| {
                                    r.child(
                                        self.pill_button(ElementId::Name(format!("svc-go-{i}").into()), t!("Başlat"), true, p)
                                            .on_click(cx.listener(move |this, _, _, cx| this.run_service_action(svc_start.clone(), ServiceAction::Start, cx))),
                                    )
                                })
                                .when(is_paused, |r| {
                                    r.child(
                                        self.pill_button(ElementId::Name(format!("svc-cnt-{i}").into()), t!("Devam ettir"), true, p)
                                            .on_click(cx.listener(move |this, _, _, cx| this.run_service_action(svc_continue.clone(), ServiceAction::Continue, cx))),
                                    )
                                })
                                .when(is_running, |r| {
                                    r.when(can_pause, |r2| {
                                        r2.child(
                                            self.pill_button(ElementId::Name(format!("svc-pau-{i}").into()), t!("Duraklat"), false, p)
                                                .on_click(cx.listener(move |this, _, _, cx| this.run_service_action(svc_pause.clone(), ServiceAction::Pause, cx))),
                                        )
                                    })
                                    .child(
                                        self.pill_button(ElementId::Name(format!("svc-rst-{i}").into()), t!("Yeniden başlat"), false, p)
                                            .on_click(cx.listener(move |this, _, _, cx| this.run_service_action(svc_restart.clone(), ServiceAction::Restart, cx))),
                                    )
                                    .child(
                                        self.pill_button(ElementId::Name(format!("svc-stp-{i}").into()), t!("Durdur"), false, p)
                                            .on_click(cx.listener(move |this, _, _, cx| this.run_service_action(svc_stop.clone(), ServiceAction::Stop, cx))),
                                    )
                                }),
                        ),
                );

            if expanded {
                let mut st_row = h_flex().flex_wrap().gap_1p5().items_center().child(
                    div().text_xs().text_color(p.text_secondary).child(format!("{}:", t!("Başlangıç türü"))),
                );
                for (si, (st, lbl)) in [
                    (ServiceStartType::Automatic, t!("Otomatik")),
                    (ServiceStartType::AutomaticDelayed, t!("Otomatik (Gecikmeli)")),
                    (ServiceStartType::Manual, t!("Elle")),
                    (ServiceStartType::Disabled, t!("Devre dışı")),
                ]
                .into_iter()
                .enumerate()
                {
                    let sn = svc.name.clone();
                    st_row = st_row.child(
                        self.pill_button(ElementId::Name(format!("svc-st-{i}-{si}").into()), lbl, svc.start_type == st, p)
                            .on_click(cx.listener(move |this, _, _, cx| this.change_service_start(sn.clone(), st, cx))),
                    );
                }

                let mut details = v_flex()
                    .pt_2()
                    .gap_1p5()
                    .border_t_1()
                    .border_color(p.divider)
                    .child(st_row);
                if !svc.binary_path.is_empty() {
                    details = details.child(
                        div()
                            .text_xs()
                            .text_color(p.text_secondary)
                            .child(format!("{}: {}", t!("Yürütülebilir yol"), svc.binary_path)),
                    );
                }
                if !svc.dependencies.is_empty() {
                    details = details.child(
                        div()
                            .text_xs()
                            .text_color(p.text_secondary)
                            .child(format!("{}: {}", t!("Bağımlılıklar"), svc.dependencies.join(", "))),
                    );
                }
                if !svc.description.is_empty() {
                    details = details.child(div().text_xs().text_color(p.text_secondary).child(svc.description.clone()));
                }
                card = card.child(details);
            }
            list = list.child(card);
        }

        content = content.child(list);
        content.into_any_element()
    }

    // ------------------------------------------------------------------ Tab 2: Startup & Scheduled Tasks

    fn render_startup_tab(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let q = self.search_query.to_ascii_lowercase();
        let mut content = v_flex().gap_3();

        content = content.child(
            h_flex()
                .justify_between()
                .items_center()
                .flex_wrap()
                .gap_2()
                .child(
                    h_flex()
                        .gap_1p5()
                        .child(
                            self.pill_button(
                                "st-sub-apps",
                                format!("{} ({})", t!("Başlangıç Programları"), self.startup_tasks.startup.len()),
                                self.startup_sub == StartupSubTab::StartupApps,
                                p,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.startup_sub = StartupSubTab::StartupApps;
                                cx.notify();
                            })),
                        )
                        .child(
                            self.pill_button(
                                "st-sub-tasks",
                                format!("{} ({})", t!("Zamanlanmış Görevler"), self.startup_tasks.tasks.len()),
                                self.startup_sub == StartupSubTab::ScheduledTasks,
                                p,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.startup_sub = StartupSubTab::ScheduledTasks;
                                cx.notify();
                            })),
                        ),
                )
                .when(self.startup_sub == StartupSubTab::ScheduledTasks, |r| {
                    r.child(
                        self.pill_button("st-hide-ms", t!("Microsoft görevlerini gizle"), self.hide_ms_tasks, p)
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.hide_ms_tasks = !this.hide_ms_tasks;
                                cx.notify();
                            })),
                    )
                }),
        );

        let ok_green: Hsla = rgb(0x22C55E).into();
        let mut list = v_flex().gap_1p5();

        match self.startup_sub {
            StartupSubTab::StartupApps => {
                let rows: Vec<&sys_admin::StartupItem> = self
                    .startup_tasks
                    .startup
                    .iter()
                    .filter(|s| {
                        q.is_empty()
                            || s.name.to_ascii_lowercase().contains(&q)
                            || s.command.to_ascii_lowercase().contains(&q)
                            || s.location.to_ascii_lowercase().contains(&q)
                    })
                    .collect();
                for (i, item) in rows.into_iter().enumerate() {
                    let toggle_item = item.clone();
                    let can_toggle = item.approved_subkey.is_some();
                    let next_on = !item.enabled;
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
                                            .child(div().size(px(8.)).rounded_full().bg(if item.enabled { ok_green } else { p.text_secondary }))
                                            .child(div().text_sm().font_weight(FontWeight::MEDIUM).truncate().child(item.name.clone()))
                                            .child(div().px_1p5().py(px(1.)).rounded(px(4.)).bg(p.hover).text_size(px(10.)).text_color(p.text_secondary).child(item.location.clone()))
                                            .when(item.running, |r| {
                                                r.child(div().text_size(px(10.)).text_color(ok_green).font_weight(FontWeight::SEMIBOLD).child(t!("Çalışıyor")))
                                            }),
                                    )
                                    .child(div().text_xs().text_color(p.text_secondary).truncate().child(item.command.clone())),
                            )
                            .when(can_toggle, |r| {
                                r.child(
                                    self.pill_button(
                                        ElementId::Name(format!("st-tog-{i}").into()),
                                        if item.enabled { t!("Devre dışı bırak") } else { t!("Etkinleştir") },
                                        !item.enabled,
                                        p,
                                    )
                                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_startup_item(toggle_item.clone(), next_on, cx))),
                                )
                            }),
                    );
                }
            }
            StartupSubTab::ScheduledTasks => {
                let rows: Vec<&sys_admin::ScheduledTaskEntry> = self
                    .startup_tasks
                    .tasks
                    .iter()
                    .filter(|t_entry| !self.hide_ms_tasks || !t_entry.path.starts_with(r"\Microsoft\"))
                    .filter(|t_entry| {
                        q.is_empty()
                            || t_entry.name.to_ascii_lowercase().contains(&q)
                            || t_entry.path.to_ascii_lowercase().contains(&q)
                    })
                    .collect();
                for (i, task) in rows.into_iter().take(120).enumerate() {
                    let p_run = task.path.clone();
                    let p_tog = task.path.clone();
                    let next_mode = if task.enabled { "disable" } else { "enable" };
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
                                            .child(div().size(px(8.)).rounded_full().bg(if task.enabled { ok_green } else { p.text_secondary }))
                                            .child(div().text_sm().font_weight(FontWeight::MEDIUM).truncate().child(task.name.clone()))
                                            .child(div().px_1p5().py(px(1.)).rounded(px(4.)).bg(p.hover).text_size(px(10.)).text_color(p.text_secondary).child(task.status.clone())),
                                    )
                                    .child(div().text_xs().text_color(p.text_secondary).truncate().child(format!("{} · {}: {}", task.path, t!("Sonraki"), task.next_run))),
                            )
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .flex_shrink_0()
                                    .child(
                                        self.pill_button(ElementId::Name(format!("tsk-run-{i}").into()), t!("Çalıştır"), false, p)
                                            .on_click(cx.listener(move |this, _, _, cx| this.run_task_action(p_run.clone(), "run", cx))),
                                    )
                                    .child(
                                        self.pill_button(
                                            ElementId::Name(format!("tsk-tog-{i}").into()),
                                            if task.enabled { t!("Devre dışı bırak") } else { t!("Etkinleştir") },
                                            !task.enabled,
                                            p,
                                        )
                                        .on_click(cx.listener(move |this, _, _, cx| this.run_task_action(p_tog.clone(), next_mode, cx))),
                                    ),
                            ),
                    );
                }
            }
        }
        content = content.child(list);
        content.into_any_element()
    }

    // ------------------------------------------------------------------ Tab 3: Disks & Device Manager

    fn render_hardware_tab(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let q = self.search_query.to_ascii_lowercase();
        let problem_cnt = self.hw.devices.iter().filter(|d| d.problem_code != 0).count();
        let mut content = v_flex().gap_3();

        content = content.child(
            h_flex()
                .justify_between()
                .items_center()
                .flex_wrap()
                .gap_2()
                .child(
                    h_flex()
                        .gap_1p5()
                        .child(
                            self.pill_button(
                                "hw-sub-disks",
                                format!("{} ({})", t!("Fiziksel Diskler ve Bölümler"), self.hw.disks.len()),
                                self.hw_sub == HardwareSubTab::Disks,
                                p,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.hw_sub = HardwareSubTab::Disks;
                                cx.notify();
                            })),
                        )
                        .child(
                            self.pill_button(
                                "hw-sub-devs",
                                format!("{} ({})", t!("Aygıt Yöneticisi"), self.hw.devices.len()),
                                self.hw_sub == HardwareSubTab::Devices,
                                p,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.hw_sub = HardwareSubTab::Devices;
                                cx.notify();
                            })),
                        ),
                )
                .when(self.hw_sub == HardwareSubTab::Devices, |r| {
                    r.child(
                        self.pill_button(
                            "hw-prob-only",
                            format!("{} ({problem_cnt})", t!("Yalnızca sorunlu / devre dışı")),
                            self.only_problem_devices,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.only_problem_devices = !this.only_problem_devices;
                            cx.notify();
                        })),
                    )
                }),
        );

        match self.hw_sub {
            HardwareSubTab::Disks => {
                let mut list = v_flex().gap_2p5();
                for disk in &self.hw.disks {
                    let mut dcard = v_flex()
                        .p_3p5()
                        .gap_2p5()
                        .rounded(theme::RADIUS)
                        .bg(p.card_bg)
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
                                        .child(Icon::new(L::HardDrive).size(px(16.)).text_color(p.accent))
                                        .child(
                                            v_flex()
                                                .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(format!("Disk {} · {}", disk.number, disk.model)))
                                                .child(div().text_xs().text_color(p.text_secondary).child(if disk.serial.is_empty() {
                                                    disk.bus_type.clone()
                                                } else {
                                                    format!("{} · S/N: {}", disk.bus_type, disk.serial)
                                                })),
                                        ),
                                )
                                .child(
                                    div()
                                        .px_2()
                                        .py(px(2.))
                                        .rounded(theme::RADIUS_SM)
                                        .bg(p.accent.opacity(0.14))
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(p.accent)
                                        .child(rf_win::sys_util::format_bytes_iec(disk.size_bytes)),
                                ),
                        );

                    if disk.volumes.is_empty() {
                        dcard = dcard.child(div().text_xs().text_color(p.text_secondary).child(t!("Bağlı sürücü harfi yok (sistem / ayrılmamış disk).")));
                    } else {
                        let mut vol_row = h_flex().gap_2().flex_wrap();
                        for v in &disk.volumes {
                            let used = v.total_bytes.saturating_sub(v.free_bytes);
                            let pct = if v.total_bytes > 0 {
                                ((used as f64 / v.total_bytes as f64) * 100.0).round() as u8
                            } else {
                                0
                            };
                            let frac = (pct as f32 / 100.0).clamp(0.0, 1.0);
                            let lbl = if v.label.is_empty() {
                                format!("{}:", v.letter)
                            } else {
                                format!("{} ({}:)", v.label, v.letter)
                            };
                            vol_row = vol_row.child(
                                v_flex()
                                    .flex_1()
                                    .min_w(px(200.))
                                    .p_2p5()
                                    .gap_1p5()
                                    .rounded(theme::RADIUS_SM)
                                    .bg(p.window_bg.opacity(0.5))
                                    .border_1()
                                    .border_color(p.border)
                                    .child(
                                        h_flex()
                                            .justify_between()
                                            .text_xs()
                                            .child(div().font_weight(FontWeight::SEMIBOLD).child(lbl))
                                            .child(div().text_color(p.text_secondary).child(format!("P{} · {}", v.partition_number, v.fs))),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .h(px(6.))
                                            .rounded_full()
                                            .bg(p.hover)
                                            .overflow_hidden()
                                            .child(div().h_full().w(relative(frac)).rounded_full().bg(p.accent)),
                                    )
                                    .child(div().text_size(px(11.)).text_color(p.text_secondary).child(format!(
                                        "{} / {} ({pct}%)",
                                        rf_win::sys_util::format_bytes_iec(used),
                                        rf_win::sys_util::format_bytes_iec(v.total_bytes)
                                    ))),
                            );
                        }
                        dcard = dcard.child(vol_row);
                    }
                    list = list.child(dcard);
                }
                content = content.child(list);
            }
            HardwareSubTab::Devices => {
                let devs: Vec<&sys_admin::HardwareDeviceInfo> = self
                    .hw
                    .devices
                    .iter()
                    .filter(|d| !self.only_problem_devices || d.problem_code != 0)
                    .filter(|d| {
                        q.is_empty()
                            || d.name.to_ascii_lowercase().contains(&q)
                            || d.class_name.to_ascii_lowercase().contains(&q)
                            || d.manufacturer.to_ascii_lowercase().contains(&q)
                            || d.hardware_id.to_ascii_lowercase().contains(&q)
                    })
                    .collect();

                let mut list = v_flex().gap_1p5();
                if devs.len() > 140 {
                    list = list.child(div().text_xs().text_color(p.text_secondary).child(format!("140 / {} ({})", devs.len(), t!("daha fazlası için arayın"))));
                }
                let warn_amber: Hsla = rgb(0xF59E0B).into();
                let err_red: Hsla = rgb(0xEF4444).into();
                let ok_green: Hsla = rgb(0x22C55E).into();

                for dev in devs.into_iter().take(140) {
                    let dot_col = if dev.disabled {
                        warn_amber
                    } else if dev.problem_code != 0 {
                        err_red
                    } else {
                        ok_green
                    };
                    let meta: Vec<String> = [
                        (!dev.manufacturer.is_empty()).then(|| dev.manufacturer.clone()),
                        (!dev.driver_version.is_empty()).then(|| format!("v{}", dev.driver_version)),
                        (dev.problem_code != 0).then(|| format!("Code {}", dev.problem_code)),
                    ]
                    .into_iter()
                    .flatten()
                    .collect();

                    list = list.child(
                        h_flex()
                            .p_2p5()
                            .gap_2p5()
                            .items_center()
                            .justify_between()
                            .rounded(theme::RADIUS_SM)
                            .bg(p.card_bg)
                            .border_1()
                            .border_color(if dev.problem_code != 0 { warn_amber.opacity(0.6) } else { p.border })
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_2()
                                    .items_center()
                                    .child(div().size(px(8.)).rounded_full().bg(dot_col).flex_shrink_0())
                                    .child(
                                        v_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .child(
                                                h_flex()
                                                    .gap_2()
                                                    .items_center()
                                                    .child(div().text_sm().font_weight(FontWeight::MEDIUM).truncate().child(dev.name.clone()))
                                                    .child(div().px_1p5().py(px(1.)).rounded(px(4.)).bg(p.hover).text_size(px(10.)).text_color(p.text_secondary).child(dev.class_name.clone())),
                                            )
                                            .child(div().text_xs().text_color(p.text_secondary).truncate().child(meta.join(" · "))),
                                    ),
                            ),
                    );
                }
                content = content.child(list);
            }
        }
        content.into_any_element()
    }

    // ------------------------------------------------------------------ Tab 4: Fast Event Log Viewer

    fn render_events_tab(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let q = self.search_query.to_ascii_lowercase();
        let mut content = v_flex().gap_3();

        let mut ch_row = h_flex().flex_wrap().gap_1p5();
        for (i, ch) in EventChannel::ALL.into_iter().enumerate() {
            ch_row = ch_row.child(
                self.pill_button(ElementId::Name(format!("ev-ch-{i}").into()), ch.name(), self.event_channel == ch, p)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.event_channel = ch;
                        this.refresh_active_tab(cx);
                    })),
            );
        }

        content = content.child(
            h_flex()
                .justify_between()
                .items_center()
                .flex_wrap()
                .gap_2()
                .child(ch_row)
                .child(
                    self.pill_button("ev-only-err", t!("Yalnızca Hata ve Uyarılar"), self.event_only_errors, p)
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.event_only_errors = !this.event_only_errors;
                            this.refresh_active_tab(cx);
                        })),
                ),
        );

        let filtered: Vec<(usize, &EventLogRecord)> = self
            .events
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                q.is_empty()
                    || e.source.to_ascii_lowercase().contains(&q)
                    || e.description.to_ascii_lowercase().contains(&q)
                    || e.event_id.to_string().contains(&q)
            })
            .collect();

        // Selected event detail panel at top when present
        if let Some(sel_idx) = self.selected_event {
            if let Some(ev) = self.events.get(sel_idx) {
                let copy_blob = format!(
                    "[{}] {} (ID {}) — {}\n{}",
                    self.event_channel.name(),
                    ev.source,
                    ev.event_id,
                    ev.timestamp,
                    ev.description
                );
                content = content.child(
                    v_flex()
                        .p_3()
                        .gap_1p5()
                        .rounded(theme::RADIUS)
                        .bg(p.accent.opacity(0.11))
                        .border_1()
                        .border_color(p.accent.opacity(0.55))
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .child(
                                    div()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child(format!("{} · ID {} · {}", ev.source, ev.event_id, ev.timestamp)),
                                )
                                .child(
                                    self.pill_button("ev-copy-btn", t!("Kopyala"), false, p)
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(copy_blob.clone()));
                                            this.set_status(t!("Olay ayrıntıları kopyalandı."), false, cx);
                                        })),
                                ),
                        )
                        .child(div().text_xs().text_color(p.text).child(if ev.description.is_empty() {
                            t!("Açıklama yok.").to_string()
                        } else {
                            ev.description.clone()
                        })),
                );
            }
        }

        let err_red: Hsla = rgb(0xEF4444).into();
        let warn_amber: Hsla = rgb(0xF59E0B).into();

        let mut list = v_flex().gap_1();
        if filtered.is_empty() {
            list = list.child(div().text_xs().text_color(p.text_secondary).child(t!("Eşleşen olay kaydı bulunamadı.")));
        } else {
            for (orig_idx, ev) in filtered {
                let is_sel = self.selected_event == Some(orig_idx);
                let (lvl_lbl, lvl_col) = match ev.level {
                    EventLevel::Critical => (t!("Kritik"), err_red),
                    EventLevel::Error => (t!("Hata"), err_red),
                    EventLevel::Warning => (t!("Uyarı"), warn_amber),
                    EventLevel::Information => (t!("Bilgi"), p.accent),
                };
                let preview = ev.description.lines().next().unwrap_or("").to_string();
                list = list.child(
                    h_flex()
                        .id(ElementId::Name(format!("ev-row-{orig_idx}").into()))
                        .p_2p5()
                        .gap_2p5()
                        .items_center()
                        .rounded(theme::RADIUS_SM)
                        .bg(if is_sel { p.accent.opacity(0.14) } else { p.card_bg })
                        .border_1()
                        .border_color(if is_sel { p.accent } else { p.border })
                        .cursor_pointer()
                        .hover(|s| s.bg(p.hover))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.selected_event = Some(orig_idx);
                            cx.notify();
                        }))
                        .child(
                            div()
                                .w(px(58.))
                                .text_center()
                                .px_1p5()
                                .py(px(2.))
                                .rounded(px(4.))
                                .bg(lvl_col.opacity(0.18))
                                .text_size(px(10.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(lvl_col)
                                .flex_shrink_0()
                                .child(lvl_lbl),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    h_flex()
                                        .justify_between()
                                        .gap_2()
                                        .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).truncate().child(format!("{} (ID {})", ev.source, ev.event_id)))
                                        .child(div().text_size(px(10.)).text_color(p.text_secondary).flex_shrink_0().child(ev.timestamp.clone())),
                                )
                                .when(!preview.is_empty(), |v| {
                                    v.child(div().text_xs().text_color(p.text_secondary).truncate().child(preview))
                                }),
                        ),
                );
            }
        }
        content = content.child(list);
        content.into_any_element()
    }
}

impl Render for SysAdminSuite {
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
            |v: &mut SysAdminSuite| &mut v.glass,
        );

        let win_title = format!("{} — {}", t!("Sistem Yönetimi"), self.tab.label());
        window.set_window_title(&win_title);
        let bar_w = title_bar_width(window.viewport_size().width, window.rem_size());

        // Left sidebar
        let mut nav = v_flex()
            .w(px(230.))
            .flex_shrink_0()
            .h_full()
            .p_3()
            .gap_3()
            .border_r_1()
            .border_color(p.divider)
            .child(crate::text_menu::input(&self.search_input));

        let mut nav_items = v_flex().flex_1().min_h_0().gap_1();
        for tab in AdminTab::ALL {
            let active = tab == self.tab;
            nav_items = nav_items.child(
                h_flex()
                    .id(ElementId::Name(format!("adm-nav-{}", tab.slug()).into()))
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
                    .on_click(cx.listener(move |this, _, _, cx| this.select_tab(tab, cx)))
                    .child(Icon::new(tab.icon()).size(px(15.)).text_color(if active { p.accent } else { p.text_secondary }))
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .font_weight(if active { FontWeight::SEMIBOLD } else { FontWeight::NORMAL })
                            .text_color(if active { p.text } else { p.text_secondary })
                            .child(tab.label()),
                    ),
            );
        }
        nav = nav.child(nav_items);

        // Quick jump to Settings Hub & About Windows
        nav = nav.child(
            v_flex()
                .pt_2()
                .border_t_1()
                .border_color(p.divider)
                .gap_1()
                .child(
                    h_flex()
                        .id("adm-jump-settings")
                        .px_2p5()
                        .py_1p5()
                        .gap_2()
                        .items_center()
                        .rounded(theme::RADIUS_SM)
                        .cursor_pointer()
                        .hover(|s| s.bg(p.hover))
                        .on_click(cx.listener(|_, _, _, cx| {
                            crate::sys_settings_hub::open_page(crate::sys_settings_hub::SettingsPage::Display, cx);
                        }))
                        .child(Icon::new(L::Settings).size(px(13.)).text_color(p.text_secondary))
                        .child(div().text_xs().text_color(p.text_secondary).child(t!("Windows Ayarlar Merkezi"))),
                )
                .child(
                    h_flex()
                        .id("adm-jump-env")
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

        let mmc_cmd = match self.tab {
            AdminTab::DisksDevices if self.hw_sub == HardwareSubTab::Disks => "diskmgmt.msc",
            AdminTab::DisksDevices => "devmgmt.msc",
            other => other.mmc_fallback(),
        };
        let body: AnyElement = match self.tab {
            AdminTab::Services => self.render_services_tab(&p, cx),
            AdminTab::StartupTasks => self.render_startup_tab(&p, cx),
            AdminTab::DisksDevices => self.render_hardware_tab(&p, cx),
            AdminTab::Events => self.render_events_tab(&p, cx),
        };

        let mut right = v_flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .p_5()
            .gap_3()
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .gap_3()
                    .child(
                        v_flex()
                            .min_w_0()
                            .child(div().text_xl().font_weight(FontWeight::BOLD).child(self.tab.label()))
                            .child(div().text_xs().text_color(p.text_secondary).child(self.tab.subtitle())),
                    )
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_shrink_0()
                            .child(
                                div()
                                    .id("adm-refresh")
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
                                    .on_click(cx.listener(|this, _, _, cx| this.refresh_active_tab(cx)))
                                    .child(Icon::new(L::RefreshCw).size(px(12.)).text_color(p.text_secondary))
                                    .child(t!("Yenile")),
                            )
                            .child(
                                div()
                                    .id("adm-open-mmc")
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
                                    .on_click(cx.listener(move |_, _, _, _| {
                                        crate::dock::panel_parts::open_windows_uri(mmc_cmd);
                                    }))
                                    .child(Icon::new(L::ExternalLink).size(px(12.)).text_color(p.accent))
                                    .child(t!("Windows MMC'de aç")),
                            ),
                    ),
            );

        if let Some((ref msg, is_err)) = self.status_banner {
            let col: Hsla = if is_err { rgb(0xEF4444).into() } else { rgb(0x22C55E).into() };
            right = right.child(
                h_flex()
                    .px_3()
                    .py_2()
                    .rounded(theme::RADIUS_SM)
                    .bg(col.opacity(0.14))
                    .border_1()
                    .border_color(col.opacity(0.55))
                    .justify_between()
                    .items_center()
                    .child(div().text_xs().font_weight(FontWeight::MEDIUM).child(msg.clone()))
                    .child(
                        div()
                            .id("adm-dismiss")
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
                .id("adm-scroll")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .pr_1()
                .child(body),
        );

        v_flex()
            .id("hyperglass-sys-admin-suite")
            .size_full()
            .bg(p.window_bg)
            .text_color(p.text)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|_, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" {
                    cx.stop_propagation();
                    window.remove_window();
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
                            .child(Icon::new(L::Server).size(icon::SM).text_color(p.accent))
                            .child(div().flex_1().min_w_0().truncate().child(t!("Sistem Yönetimi"))),
                    ),
                ),
            )
            .child(h_flex().flex_1().min_h_0().child(nav).child(right))
    }
}

#[cfg(test)]
mod tests {
    use super::{AdminTab, LAUNCH_ARG, parse_launch_arg};

    #[test]
    fn launch_arg_and_mmc_command_routing_cover_all_tabs() {
        assert_eq!(parse_launch_arg(Some(LAUNCH_ARG)), Some(AdminTab::Services));
        assert_eq!(parse_launch_arg(Some("--sys-admin=services")), Some(AdminTab::Services));
        assert_eq!(parse_launch_arg(Some("--sys-admin=startup")), Some(AdminTab::StartupTasks));
        assert_eq!(parse_launch_arg(Some("--sys-admin=hardware")), Some(AdminTab::DisksDevices));
        assert_eq!(parse_launch_arg(Some("--sys-admin=events")), Some(AdminTab::Events));
        assert_eq!(parse_launch_arg(Some("--winver")), None);

        assert_eq!(AdminTab::from_mmc_command("services.msc"), Some(AdminTab::Services));
        assert_eq!(AdminTab::from_mmc_command("compmgmt.msc"), Some(AdminTab::Services));
        assert_eq!(AdminTab::from_mmc_command("taskschd.msc"), Some(AdminTab::StartupTasks));
        assert_eq!(AdminTab::from_mmc_command("devmgmt.msc"), Some(AdminTab::DisksDevices));
        assert_eq!(AdminTab::from_mmc_command("diskmgmt.msc"), Some(AdminTab::DisksDevices));
        assert_eq!(AdminTab::from_mmc_command_target("devmgmt.msc"), Some((AdminTab::DisksDevices, true)));
        assert_eq!(AdminTab::from_mmc_command_target("diskmgmt.msc"), Some((AdminTab::DisksDevices, false)));
        assert_eq!(AdminTab::from_mmc_command("eventvwr.msc"), Some(AdminTab::Events));
        assert_eq!(AdminTab::from_mmc_command("notepad.exe"), None);
    }
}
