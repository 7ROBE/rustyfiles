//! Native HyperGlass Drive Dialogs (`rf-app`, Milestone 8):
//! - **Format Drive (`--format-drive=E`):** Filesystem selector (`NTFS`/`exFAT`/`FAT32`),
//!   Allocation unit selector, Volume label, Quick Format toggle, strict protection blocking
//!   Windows' OS/C: drive, and two-step destructive confirmation.
//! - **Map / Disconnect Network Drive (`--map-drive`):** Free drive letter picker (`Z:`..`D:`),
//!   SMB UNC path (`\\server\share`) with clickable live LAN server suggestions, optional
//!   credentials, persistent reconnect toggle, and a Mapped Drives list with 1-click Disconnect.

use gpui::*;
use rf_ui::input::InputState;
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};
use rf_win::drive_tools::{
    self, FormatFs, FormatOptions, MappedDrive, VolumeInfo,
};

use crate::glass_watch::{self, PopupGlass};
use crate::t;
use crate::theme::Palette as ThemePalette;

pub const FORMAT_ARG_PREFIX: &str = "--format-drive=";
pub const MAP_DRIVE_ARG: &str = "--map-drive";

fn with_alpha(mut c: Hsla, a: f32) -> Hsla {
    c.a = a;
    c
}

fn fmt_bytes(b: u64) -> String {
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    if b as f64 >= GB {
        format!("{:.1} GB", b as f64 / GB)
    } else {
        format!("{:.0} MB", b as f64 / MB)
    }
}

// ============================================================================ Format Drive

struct ActiveFormat {
    handle: WindowHandle<FormatDriveView>,
}
impl Global for ActiveFormat {}

pub fn close_format(cx: &mut App) {
    let Some(h) = cx.try_global::<ActiveFormat>().map(|a| a.handle) else { return };
    cx.remove_global::<ActiveFormat>();
    let _ = h.update(cx, |v, window, _| {
        v.popup = None;
        window.remove_window();
    });
}

/// Opens the native HyperGlass Format Drive dialog for drive `letter` (e.g. `'E'`).
pub fn open_format(letter: char, cx: &mut App) {
    close_format(cx);
    let dark = rf_win::accent::system_is_dark();
    let display = cx.primary_display().map(|d| d.id());
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(display, size(px(440.), px(468.)), cx))),
        display_id: display,
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: true,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };
    let Ok(handle) = cx.open_window_sync(opts, move |window, cx| {
        cx.new(|cx| FormatDriveView::new(letter.to_ascii_uppercase(), dark, window, cx))
    }) else {
        return;
    };
    cx.set_global(ActiveFormat { handle });
}

const ALLOC_CHOICES: &[(Option<u32>, &str)] = &[
    (None, "Default"),
    (Some(4096), "4 KB"),
    (Some(16384), "16 KB"),
    (Some(65536), "64 KB"),
];

struct FormatDriveView {
    hwnd: isize,
    letter: char,
    info: Option<VolumeInfo>,
    loading: bool,
    fs: FormatFs,
    alloc_idx: usize,
    quick: bool,
    confirming: bool,
    running: bool,
    status: Option<(bool, String)>,
    label_input: Entity<InputState>,
    focus: FocusHandle,
    dark: bool,
    popup: Option<PopupGlass>,
    _watch: Option<Task<()>>,
}

impl FormatDriveView {
    fn new(letter: char, dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let hwnd = crate::look::window::hwnd_of(window);
        if hwnd != 0 {
            rf_win::window::set_dark_mode(hwnd, dark);
            rf_win::switcher::mark_shell_window(hwnd);
            rf_win::window::bring_to_front(hwnd);
        }
        let label_input = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Birim etiketi")));
        let focus = cx.focus_handle();
        let popup = (hwnd != 0).then(|| PopupGlass::start_dock_panel_thin_rim(hwnd, dark, 1.0));
        let _watch = popup.is_some().then(|| glass_watch::watch(cx, |this: &mut Self| this.popup.as_mut()));

        cx.spawn_in(window, async move |this, cx| {
            let info = cx.background_executor().spawn(async move { drive_tools::inspect_volume(letter) }).await;
            let _ = this.update_in(cx, |me, window, cx| {
                if let Some(ref v) = info {
                    me.fs = match v.filesystem.to_ascii_uppercase().as_str() {
                        "EXFAT" => FormatFs::ExFat,
                        "FAT32" | "FAT" => FormatFs::Fat32,
                        _ => FormatFs::Ntfs,
                    };
                    if !v.label.is_empty() {
                        let lbl = v.label.clone();
                        me.label_input.update(cx, |s, cx| s.set_value(lbl, window, cx));
                    }
                }
                me.info = info;
                me.loading = false;
                cx.notify();
            });
        })
        .detach();

        Self {
            hwnd,
            letter,
            info: None,
            loading: true,
            fs: FormatFs::Ntfs,
            alloc_idx: 0,
            quick: true,
            confirming: false,
            running: false,
            status: None,
            label_input,
            focus,
            dark,
            popup,
            _watch,
        }
    }

    fn start_format(&mut self, cx: &mut Context<Self>) {
        if self.running || self.info.as_ref().is_none_or(|i| i.protected) {
            return;
        }
        if !self.confirming {
            self.confirming = true;
            self.status = None;
            cx.notify();
            return;
        }
        self.confirming = false;
        self.running = true;
        self.status = None;
        let opts = FormatOptions {
            letter: self.letter,
            fs: self.fs,
            label: self.label_input.read(cx).value().to_string(),
            allocation_bytes: ALLOC_CHOICES.get(self.alloc_idx).and_then(|(a, _)| *a),
            quick: self.quick,
        };
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx.background_executor().spawn(async move { drive_tools::format_volume(&opts) }).await;
            let _ = this.update(cx, |me, cx| {
                me.running = false;
                me.status = Some(match res {
                    Ok(()) => (true, t!("Biçimlendirme tamamlandı.").to_string()),
                    Err(e) => (false, e.to_string()),
                });
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for FormatDriveView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = if self.dark { ThemePalette::dark() } else { ThemePalette::light() };
        let fill = glass_watch::dock_panel_fill(self.dark, self.popup.as_ref().is_none_or(|g| g.fallback()));
        let border = if self.dark { with_alpha(gpui::white(), 0.14) } else { with_alpha(gpui::black(), 0.14) };
        let wash = if self.dark { with_alpha(gpui::white(), 0.06) } else { with_alpha(gpui::black(), 0.05) };
        let protected = self.info.as_ref().is_some_and(|i| i.protected);
        let subtitle = match &self.info {
            Some(v) => format!(
                "{}: · {} · {}",
                v.letter,
                fmt_bytes(v.total_bytes),
                if v.filesystem.is_empty() { "RAW" } else { v.filesystem.as_str() }
            ),
            None if self.loading => t!("Yükleniyor…").to_string(),
            None => format!("{}:", self.letter),
        };

        v_flex()
            .id("hyperglass-format-drive")
            .size_full()
            .rounded(px(16.))
            .bg(fill)
            .border_1()
            .border_color(border)
            .text_color(theme.text)
            .p(px(18.))
            .gap(px(12.))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|_, ev: &KeyDownEvent, _, cx| {
                if ev.keystroke.key == "escape" {
                    cx.stop_propagation();
                    cx.defer(close_format);
                }
            }))
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        h_flex()
                            .gap_2p5()
                            .items_center()
                            .child(Icon::new(L::HardDrive).size(px(18.)).text_color(theme.accent))
                            .child(
                                v_flex()
                                    .child(div().text_base().font_weight(FontWeight::SEMIBOLD).child(format!("{} ({}:)", t!("Sürücüyü biçimlendir"), self.letter)))
                                    .child(div().text_xs().text_color(theme.text_secondary).child(subtitle)),
                            ),
                    )
                    .child(
                        div()
                            .id("format-close")
                            .size(px(28.))
                            .rounded(px(7.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(wash))
                            .child(Icon::new(L::X).size(px(14.)).text_color(theme.text_secondary))
                            .on_click(|_, _, cx| cx.defer(close_format)),
                    ),
            )
            .when(protected, |d| {
                d.child(
                    h_flex()
                        .p_3()
                        .gap_2()
                        .rounded(px(10.))
                        .bg(with_alpha(theme.danger, 0.18))
                        .border_1()
                        .border_color(theme.danger)
                        .child(Icon::new(L::ShieldAlert).size(px(16.)).text_color(theme.danger))
                        .child(div().text_xs().child(t!("Windows sistem sürücüsü güvenlik nedeniyle biçimlendirilemez."))),
                )
            })
            .child(
                v_flex()
                    .gap_1p5()
                    .child(div().text_xs().text_color(theme.text_secondary).child(t!("Dosya sistemi")))
                    .child(
                        h_flex()
                            .gap_2()
                            .children(FormatFs::ALL.into_iter().map(|fs| {
                                let on = self.fs == fs;
                                div()
                                    .id(("fmt-fs", fs as usize))
                                    .flex_1()
                                    .py_1p5()
                                    .rounded(px(8.))
                                    .border_1()
                                    .text_center()
                                    .text_xs()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .cursor_pointer()
                                    .when(on, |d| d.bg(with_alpha(theme.accent, 0.22)).border_color(theme.accent))
                                    .when(!on, |d| d.bg(wash).border_color(border))
                                    .child(fs.cli_name())
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.fs = fs;
                                        this.confirming = false;
                                        cx.notify();
                                    }))
                            })),
                    ),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .child(div().text_xs().text_color(theme.text_secondary).child(t!("Ayırma birimi boyutu")))
                    .child(
                        h_flex()
                            .gap_1p5()
                            .children(ALLOC_CHOICES.iter().enumerate().map(|(i, (_, lbl))| {
                                let on = self.alloc_idx == i;
                                div()
                                    .id(("fmt-alloc", i))
                                    .flex_1()
                                    .py_1()
                                    .rounded(px(7.))
                                    .border_1()
                                    .text_center()
                                    .text_xs()
                                    .cursor_pointer()
                                    .when(on, |d| d.bg(with_alpha(theme.accent, 0.22)).border_color(theme.accent))
                                    .when(!on, |d| d.bg(wash).border_color(border))
                                    .child(*lbl)
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.alloc_idx = i;
                                        cx.notify();
                                    }))
                            })),
                    ),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .child(div().text_xs().text_color(theme.text_secondary).child(t!("Birim etiketi")))
                    .child(
                        div()
                            .h(px(34.))
                            .px_2p5()
                            .rounded(px(8.))
                            .bg(wash)
                            .border_1()
                            .border_color(border)
                            .flex()
                            .items_center()
                            .child(div().w_full().child(crate::text_menu::input(&self.label_input).appearance(false))),
                    ),
            )
            .child(
                h_flex()
                    .id("fmt-quick-toggle")
                    .gap_2()
                    .items_center()
                    .cursor_pointer()
                    .child(
                        div()
                            .size(px(18.))
                            .rounded(px(5.))
                            .border_1()
                            .border_color(if self.quick { theme.accent } else { border })
                            .bg(if self.quick { theme.accent } else { transparent_black() })
                            .flex()
                            .items_center()
                            .justify_center()
                            .when(self.quick, |d| d.child(Icon::new(L::Check).size(px(12.)).text_color(gpui::white()))),
                    )
                    .child(div().text_sm().child(t!("Hızlı biçimlendir")))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.quick = !this.quick;
                        cx.notify();
                    })),
            )
            .when(self.confirming, |d| {
                d.child(
                    div()
                        .p_2p5()
                        .rounded(px(8.))
                        .bg(with_alpha(theme.danger, 0.16))
                        .border_1()
                        .border_color(theme.danger)
                        .text_xs()
                        .child(t!("Uyarı: Bu sürücüdeki tüm veriler kalıcı olarak silinecek. Devam etmek için tekrar tıklayın.")),
                )
            })
            .when_some(self.status.clone(), |d, (ok, msg)| {
                let col: Hsla = if ok { rgb(0x22C55E).into() } else { theme.danger };
                d.child(div().text_xs().text_color(col).child(msg))
            })
            .child(
                h_flex()
                    .mt_auto()
                    .justify_end()
                    .gap_2()
                    .child(
                        div()
                            .id("fmt-cancel")
                            .px_4()
                            .py_1p5()
                            .rounded(px(8.))
                            .bg(wash)
                            .border_1()
                            .border_color(border)
                            .text_sm()
                            .cursor_pointer()
                            .child(t!("Kapat"))
                            .on_click(|_, _, cx| cx.defer(close_format)),
                    )
                    .child(
                        div()
                            .id("fmt-start")
                            .px_4()
                            .py_1p5()
                            .rounded(px(8.))
                            .bg(if self.confirming { theme.danger } else { theme.accent })
                            .text_color(gpui::white())
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .when(!protected && !self.running && self.info.is_some(), |d| d.cursor_pointer())
                            .when(protected || self.running || self.info.is_none(), |d| d.opacity(0.45))
                            .child(if self.running {
                                t!("Biçimlendiriliyor…")
                            } else if self.confirming {
                                t!("Evet, biçimlendir")
                            } else {
                                t!("Başlat")
                            })
                            .on_click(cx.listener(|this, _, _, cx| this.start_format(cx))),
                    ),
            )
    }
}

// ============================================================================ Map Network Drive

struct ActiveMapDrive {
    handle: WindowHandle<MapDriveView>,
}
impl Global for ActiveMapDrive {}

pub fn close_map_drive(cx: &mut App) {
    let Some(h) = cx.try_global::<ActiveMapDrive>().map(|a| a.handle) else { return };
    cx.remove_global::<ActiveMapDrive>();
    let _ = h.update(cx, |v, window, _| {
        v.popup = None;
        window.remove_window();
    });
}

/// Opens our HyperGlass Map / Disconnect Network Drive dialog (or Windows' dialog when opted out).
pub fn open_map_drive(cx: &mut App) {
    close_map_drive(cx);
    let dark = rf_win::accent::system_is_dark();
    let display = cx.primary_display().map(|d| d.id());
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(display, size(px(512.), px(536.)), cx))),
        display_id: display,
        titlebar: None,
        focus: true,
        show: true,
        kind: WindowKind::PopUp,
        is_movable: true,
        is_resizable: false,
        is_minimizable: false,
        window_background: WindowBackgroundAppearance::Transparent,
        ..Default::default()
    };
    let Ok(handle) = cx.open_window_sync(opts, move |window, cx| {
        cx.new(|cx| MapDriveView::new(dark, window, cx))
    }) else {
        return;
    };
    cx.set_global(ActiveMapDrive { handle });
}

struct MapDriveView {
    hwnd: isize,
    free_letters: Vec<char>,
    letter_idx: usize,
    mapped: Vec<MappedDrive>,
    lan_hosts: Vec<String>,
    persistent: bool,
    use_creds: bool,
    busy: bool,
    status: Option<(bool, String)>,
    unc_input: Entity<InputState>,
    user_input: Entity<InputState>,
    pass_input: Entity<InputState>,
    focus: FocusHandle,
    dark: bool,
    popup: Option<PopupGlass>,
    _watch: Option<Task<()>>,
}

impl MapDriveView {
    fn new(dark: bool, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let hwnd = crate::look::window::hwnd_of(window);
        if hwnd != 0 {
            rf_win::window::set_dark_mode(hwnd, dark);
            rf_win::switcher::mark_shell_window(hwnd);
            rf_win::window::bring_to_front(hwnd);
        }
        let unc_input = cx.new(|cx| InputState::new(window, cx).placeholder(r"\\sunucu\paylaşım"));
        let user_input = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Kullanıcı adı")));
        let pass_input = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Parola")).masked(true));
        let focus = cx.focus_handle();
        let popup = (hwnd != 0).then(|| PopupGlass::start_dock_panel_thin_rim(hwnd, dark, 1.0));
        let _watch = popup.is_some().then(|| glass_watch::watch(cx, |this: &mut Self| this.popup.as_mut()));
        unc_input.update(cx, |s, cx| s.focus(window, cx));

        let mut this = Self {
            hwnd,
            free_letters: vec!['Z'],
            letter_idx: 0,
            mapped: Vec::new(),
            lan_hosts: Vec::new(),
            persistent: true,
            use_creds: false,
            busy: false,
            status: None,
            unc_input,
            user_input,
            pass_input,
            focus,
            dark,
            popup,
            _watch,
        };
        this.reload_state(window, cx);
        this
    }

    fn reload_state(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        cx.spawn_in(window, async move |this, cx| {
            let (free, mapped) = cx
                .background_executor()
                .spawn(async { (drive_tools::free_drive_letters(), drive_tools::list_mapped_drives()) })
                .await;
            let _ = this.update(cx, |me, cx| {
                me.free_letters = if free.is_empty() { vec!['Z'] } else { free };
                me.letter_idx = me.letter_idx.min(me.free_letters.len().saturating_sub(1));
                me.mapped = mapped;
                cx.notify();
            });
            let hosts = cx
                .background_executor()
                .spawn(async {
                    rf_win::network::discover_smb_neighbors(&|| false)
                        .into_iter()
                        .take(6)
                        .map(|(_, unc)| format!("{}\\", unc.trim_end_matches('\\')))
                        .collect::<Vec<_>>()
                })
                .await;
            let _ = this.update(cx, |me, cx| {
                me.lan_hosts = hosts;
                cx.notify();
            });
        })
        .detach();
    }

    fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let letter = self.free_letters.get(self.letter_idx).copied().unwrap_or('Z');
        let unc = self.unc_input.read(cx).value().to_string();
        let user = self.use_creds.then(|| self.user_input.read(cx).value().to_string());
        let pass = self.use_creds.then(|| self.pass_input.read(cx).value().to_string());
        let persistent = self.persistent;
        self.busy = true;
        self.status = None;
        cx.notify();

        cx.spawn_in(window, async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    drive_tools::map_network_drive(letter, &unc, user.as_deref(), pass.as_deref(), persistent)
                })
                .await;
            let _ = this.update_in(cx, |me, window, cx| {
                me.busy = false;
                match res {
                    Ok(()) => {
                        me.status = Some((true, format!("{letter}: {}", t!("bağlandı."))));
                        me.reload_state(window, cx);
                    }
                    Err(e) => {
                        me.status = Some((false, e.to_string()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn disconnect(&mut self, letter: char, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.status = None;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { drive_tools::disconnect_network_drive(letter, true) })
                .await;
            let _ = this.update_in(cx, |me, window, cx| {
                me.busy = false;
                match res {
                    Ok(()) => {
                        me.status = Some((true, format!("{letter}: {}", t!("bağlantısı kesildi."))));
                        me.reload_state(window, cx);
                    }
                    Err(e) => {
                        me.status = Some((false, e.to_string()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for MapDriveView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = if self.dark { ThemePalette::dark() } else { ThemePalette::light() };
        let fill = glass_watch::dock_panel_fill(self.dark, self.popup.as_ref().is_none_or(|g| g.fallback()));
        let border = if self.dark { with_alpha(gpui::white(), 0.14) } else { with_alpha(gpui::black(), 0.14) };
        let wash = if self.dark { with_alpha(gpui::white(), 0.06) } else { with_alpha(gpui::black(), 0.05) };
        let cur_letter = self.free_letters.get(self.letter_idx).copied().unwrap_or('Z');

        v_flex()
            .id("hyperglass-map-drive")
            .size_full()
            .rounded(px(16.))
            .bg(fill)
            .border_1()
            .border_color(border)
            .text_color(theme.text)
            .p(px(18.))
            .gap(px(10.))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" {
                    cx.stop_propagation();
                    cx.defer(close_map_drive);
                } else if ev.keystroke.key == "enter" {
                    cx.stop_propagation();
                    this.connect(window, cx);
                }
            }))
            .child(
                h_flex()
                    .justify_between()
                    .items_center()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_center()
                            .child(Icon::new(L::Network).size(px(17.)).text_color(theme.accent))
                            .child(div().text_base().font_weight(FontWeight::SEMIBOLD).child(t!("Ağ sürücüsüne bağlan"))),
                    )
                    .child(
                        div()
                            .id("map-drive-close")
                            .size(px(28.))
                            .rounded(px(7.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |s| s.bg(wash))
                            .child(Icon::new(L::X).size(px(14.)).text_color(theme.text_secondary))
                            .on_click(|_, _, cx| cx.defer(close_map_drive)),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .child(
                        h_flex()
                            .id("map-drive-letter-cycle")
                            .h(px(34.))
                            .px_3()
                            .gap_1p5()
                            .rounded(px(8.))
                            .bg(with_alpha(theme.accent, 0.20))
                            .border_1()
                            .border_color(theme.accent)
                            .text_sm()
                            .font_weight(FontWeight::BOLD)
                            .items_center()
                            .cursor_pointer()
                            .child(format!("{cur_letter}:"))
                            .child(Icon::new(L::ChevronDown).size(px(12.)).text_color(theme.accent))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if !this.free_letters.is_empty() {
                                    this.letter_idx = (this.letter_idx + 1) % this.free_letters.len();
                                    cx.notify();
                                }
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .h(px(34.))
                            .px_2p5()
                            .rounded(px(8.))
                            .bg(wash)
                            .border_1()
                            .border_color(border)
                            .flex()
                            .items_center()
                            .child(div().w_full().child(crate::text_menu::input(&self.unc_input).appearance(false))),
                    ),
            )
            .when(!self.lan_hosts.is_empty(), |d| {
                d.child(
                    h_flex()
                        .gap_1p5()
                        .flex_wrap()
                        .children(self.lan_hosts.clone().into_iter().enumerate().map(|(i, host)| {
                            let h_set = host.clone();
                            div()
                                .id(("map-lan-host", i))
                                .px_2()
                                .py_0p5()
                                .rounded(px(6.))
                                .bg(wash)
                                .border_1()
                                .border_color(border)
                                .text_xs()
                                .cursor_pointer()
                                .child(host)
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    let val = h_set.clone();
                                    this.unc_input.update(cx, |s, cx| s.set_value(val, window, cx));
                                }))
                        })),
                )
            })
            .child(
                h_flex()
                    .gap_4()
                    .child(
                        h_flex()
                            .id("map-persist-toggle")
                            .gap_1p5()
                            .items_center()
                            .cursor_pointer()
                            .child(
                                div()
                                    .size(px(16.))
                                    .rounded(px(4.))
                                    .border_1()
                                    .border_color(if self.persistent { theme.accent } else { border })
                                    .bg(if self.persistent { theme.accent } else { transparent_black() })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when(self.persistent, |d| d.child(Icon::new(L::Check).size(px(11.)).text_color(gpui::white()))),
                            )
                            .child(div().text_xs().child(t!("Oturum açıldığında yeniden bağlan")))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.persistent = !this.persistent;
                                cx.notify();
                            })),
                    )
                    .child(
                        h_flex()
                            .id("map-creds-toggle")
                            .gap_1p5()
                            .items_center()
                            .cursor_pointer()
                            .child(
                                div()
                                    .size(px(16.))
                                    .rounded(px(4.))
                                    .border_1()
                                    .border_color(if self.use_creds { theme.accent } else { border })
                                    .bg(if self.use_creds { theme.accent } else { transparent_black() })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when(self.use_creds, |d| d.child(Icon::new(L::Check).size(px(11.)).text_color(gpui::white()))),
                            )
                            .child(div().text_xs().child(t!("Farklı kimlik bilgileri kullan")))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.use_creds = !this.use_creds;
                                cx.notify();
                            })),
                    ),
            )
            .when(self.use_creds, |d| {
                d.child(
                    h_flex()
                        .gap_2()
                        .child(
                            div()
                                .flex_1()
                                .h(px(32.))
                                .px_2()
                                .rounded(px(7.))
                                .bg(wash)
                                .border_1()
                                .border_color(border)
                                .flex()
                                .items_center()
                                .child(div().w_full().child(crate::text_menu::input(&self.user_input).appearance(false))),
                        )
                        .child(
                            div()
                                .flex_1()
                                .h(px(32.))
                                .px_2()
                                .rounded(px(7.))
                                .bg(wash)
                                .border_1()
                                .border_color(border)
                                .flex()
                                .items_center()
                                .child(div().w_full().child(crate::text_menu::input(&self.pass_input).appearance(false))),
                        ),
                )
            })
            .when_some(self.status.clone(), |d, (ok, msg)| {
                let col: Hsla = if ok { rgb(0x22C55E).into() } else { theme.danger };
                d.child(div().text_xs().text_color(col).child(msg))
            })
            .child(
                h_flex()
                    .justify_end()
                    .child(
                        div()
                            .id("map-connect-btn")
                            .px_4()
                            .py_1p5()
                            .rounded(px(8.))
                            .bg(theme.accent)
                            .text_color(gpui::white())
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .when(!self.busy, |d| d.cursor_pointer())
                            .when(self.busy, |d| d.opacity(0.45))
                            .child(t!("Bağlan"))
                            .on_click(cx.listener(|this, _, window, cx| this.connect(window, cx))),
                    ),
            )
            .child(div().h(px(1.)).w_full().bg(border))
            .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(theme.text_secondary).child(t!("Bağlı ağ sürücüleri")))
            .child(
                div()
                    .id("mapped-drives-list")
                    .flex_1()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(4.))
                    .when(self.mapped.is_empty(), |d| {
                        d.child(div().py_4().text_center().text_xs().text_color(theme.text_secondary).child(t!("Bağlı ağ sürücüsü yok")))
                    })
                    .children(self.mapped.clone().into_iter().enumerate().map(|(i, m)| {
                        let letter = m.letter;
                        h_flex()
                            .id(("mapped-row", i))
                            .h(px(36.))
                            .px_2p5()
                            .gap_2()
                            .rounded(px(8.))
                            .bg(wash)
                            .items_center()
                            .flex_shrink_0()
                            .child(div().w(px(28.)).text_sm().font_weight(FontWeight::BOLD).text_color(theme.accent).child(format!("{letter}:")))
                            .child(div().flex_1().min_w_0().text_xs().truncate().child(m.remote))
                            .child(
                                div()
                                    .id(("unmap-btn", i))
                                    .px_2p5()
                                    .py_1()
                                    .rounded(px(6.))
                                    .bg(with_alpha(theme.danger, 0.16))
                                    .border_1()
                                    .border_color(with_alpha(theme.danger, 0.45))
                                    .text_xs()
                                    .text_color(theme.danger)
                                    .cursor_pointer()
                                    .child(t!("Bağlantıyı kes"))
                                    .on_click(cx.listener(move |this, _, window, cx| this.disconnect(letter, window, cx))),
                            )
                    })),
            )
    }
}
