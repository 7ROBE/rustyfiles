//! Native HyperGlass Drive Dialogs (`rf-app`, Milestone 8):
//! - **Format Drive (`--format-drive=<letter>`):** Natively draggable live HyperGlass window with
//!   volume capacity bar, NTFS / exFAT / FAT32, allocation unit size, volume label, Quick Format,
//!   system-drive protection, and 2-step confirmation.
//! - **Map / Disconnect Network Drive (`--map-drive`):** Natively draggable live HyperGlass window
//!   with free drive-letter picker, UNC path input, live LAN SMB neighbor quick-fill chips,
//!   Reconnect at sign-in, optional credentials, and 1-click Disconnect for mapped drives.

use gpui::*;
use rf_ui::input::InputState;
use rf_ui::tokens::{caption, icon, space, typography};
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};
use rf_win::drive_tools::{
    self, FormatFs, FormatOptions, MappedDrive, VolumeInfo,
};

use crate::t;
use crate::theme::{self, Palette};

pub const FORMAT_ARG_PREFIX: &str = "--format-drive=";
pub const MAP_DRIVE_ARG: &str = "--map-drive";

fn fmt_bytes(b: u64) -> String {
    const GB: f64 = 1024.0 * 1024.0 * 1024.0;
    const MB: f64 = 1024.0 * 1024.0;
    const KB: f64 = 1024.0;
    let f = b as f64;
    if f >= GB {
        format!("{:.1} GB", f / GB)
    } else if f >= MB {
        format!("{:.0} MB", f / MB)
    } else if f >= KB {
        format!("{:.0} KB", f / KB)
    } else {
        format!("{b} B")
    }
}

fn title_bar_width(viewport_w: Pixels, rem: Pixels) -> Pixels {
    let controls = caption::START + caption::BUTTON * 3.;
    (viewport_w - controls - space::LG.to_pixels(rem)).max(caption::MIN_TITLE)
}

// ============================================================================ Format Drive Dialog

struct ActiveFormat {
    window: AnyWindowHandle,
}
impl Global for ActiveFormat {}

pub fn close_format(cx: &mut App) {
    let Some(win) = cx.try_global::<ActiveFormat>().map(|a| a.window) else { return };
    cx.remove_global::<ActiveFormat>();
    cx.defer(move |cx| {
        let _ = win.update(cx, |_, window, _| window.remove_window());
    });
}

/// Opens the natively draggable HyperGlass Format Drive window for drive `letter` (e.g. `'E'`).
pub fn open_format(letter: char, cx: &mut App) {
    close_format(cx);
    let display = cx
        .active_window()
        .and_then(|w| w.update(cx, |_, w, cx| w.display(cx).map(|d| d.id())).ok())
        .flatten()
        .or_else(|| cx.primary_display().map(|d| d.id()));
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(display, size(px(476.), px(512.)), cx))),
        display_id: display,
        is_resizable: false,
        window_background: crate::theme::properties_material(),
        ..rf_ui::title_bar::window_options()
    };
    match rf_ui::root::open(opts, cx, move |window, cx| {
        let hwnd = crate::look::window::hwnd_of(window);
        if hwnd != 0 {
            crate::glass::keep_out_of_capture(hwnd);
            rf_win::window::bring_to_front(hwnd);
        }
        cx.new(|cx| FormatDriveView::new(letter.to_ascii_uppercase(), window, cx))
    }) {
        Ok((win, _)) => {
            cx.set_global(ActiveFormat { window: win });
        }
        Err(e) => log::warn!("format drive dialog: could not open window: {e:#}"),
    }
}

const ALLOC_CHOICES: &[(Option<u32>, &str)] = &[
    (None, "Default"),
    (Some(4096), "4 KB"),
    (Some(16384), "16 KB"),
    (Some(65536), "64 KB"),
];

struct FormatDriveView {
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
    frame_dark: Option<bool>,
    acrylic_seen: bool,
    glass: crate::glass_watch::WindowGlass,
}

impl FormatDriveView {
    fn new(letter: char, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let label_input = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Birim etiketi")));
        let focus = cx.focus_handle();
        window.on_window_should_close(cx, |_, cx| {
            if cx.has_global::<ActiveFormat>() {
                cx.remove_global::<ActiveFormat>();
            }
            true
        });
        window.focus(&focus, cx);
        window.activate_window();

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
            frame_dark: None,
            acrylic_seen: crate::theme::properties_acrylic(),
            glass: Default::default(),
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

        let letter = self.letter;
        cx.spawn(async move |this, cx| {
            let (res, refreshed) = cx
                .background_executor()
                .spawn(async move {
                    let res = drive_tools::format_volume(&opts);
                    let refreshed = if res.is_ok() {
                        rf_win::shell::notify_updated(std::path::Path::new(&format!("{letter}:\\")));
                        drive_tools::inspect_volume(letter)
                    } else {
                        None
                    };
                    (res, refreshed)
                })
                .await;
            let _ = this.update(cx, |me, cx| {
                me.running = false;
                if let Some(info) = refreshed {
                    me.info = Some(info);
                }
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
            |v: &mut FormatDriveView| &mut v.glass,
        );

        let title = format!("{} ({}:)", t!("Sürücüyü biçimlendir"), self.letter);
        window.set_window_title(&title);
        let bar_w = title_bar_width(window.viewport_size().width, window.rem_size());

        let protected = self.info.as_ref().is_some_and(|i| i.protected);
        let danger: Hsla = rgb(0xDC2626).into();
        let (used_frac, cap_summary) = match &self.info {
            Some(v) if v.total_bytes > 0 => {
                let used = v.total_bytes.saturating_sub(v.free_bytes);
                let frac = (used as f32 / v.total_bytes as f32).clamp(0.0, 1.0);
                let fs_s = if v.filesystem.is_empty() { "RAW" } else { v.filesystem.as_str() };
                (frac, format!("{} / {} · {fs_s}", fmt_bytes(used), fmt_bytes(v.total_bytes)))
            }
            Some(v) => (0.0, format!("{}: · {}", v.letter, if v.filesystem.is_empty() { "RAW" } else { v.filesystem.as_str() })),
            None if self.loading => (0.0, t!("Yükleniyor…").to_string()),
            None => (0.0, format!("{}:", self.letter)),
        };

        v_flex()
            .id("hyperglass-format-drive")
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
                            .child(Icon::new(L::HardDrive).size(icon::SM).text_color(p.accent))
                            .child(div().flex_1().min_w_0().truncate().child(title.clone())),
                    ),
                ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .px_4()
                    .pt_2()
                    .pb_3()
                    .gap_3()
                    // Volume overview card with live capacity bar
                    .child(
                        v_flex()
                            .p_3()
                            .gap_2()
                            .rounded(theme::RADIUS)
                            .bg(p.card_bg)
                            .border_1()
                            .border_color(p.border)
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(format!("{}:", self.letter)))
                                    .child(div().text_xs().text_color(p.text_secondary).child(cap_summary)),
                            )
                            .child(
                                div()
                                    .w_full()
                                    .h(px(6.))
                                    .rounded_full()
                                    .bg(p.border)
                                    .overflow_hidden()
                                    .child(div().h_full().w(relative(used_frac)).rounded_full().bg(p.accent)),
                            ),
                    )
                    .when(protected, |d| {
                        d.child(
                            h_flex()
                                .p_2p5()
                                .gap_2()
                                .rounded(theme::RADIUS_SM)
                                .bg(danger.opacity(0.16))
                                .border_1()
                                .border_color(danger)
                                .items_center()
                                .child(div().flex_shrink_0().child(Icon::new(L::ShieldAlert).size(px(16.)).text_color(danger)))
                                .child(div().flex_1().min_w_0().text_xs().child(t!("Sistem sürücüsü biçimlendirilemez."))),
                        )
                    })
                    .child(
                        v_flex()
                            .gap_1p5()
                            .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(p.text_secondary).child(t!("Dosya sistemi")))
                            .child(
                                h_flex().gap_2().children(FormatFs::ALL.iter().copied().enumerate().map(|(i, fs)| {
                                    let on = self.fs == fs;
                                    div()
                                        .id(("fmt-fs", i))
                                        .flex_1()
                                        .h(px(32.))
                                        .rounded(theme::RADIUS_SM)
                                        .border_1()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_xs()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .cursor_pointer()
                                        .when(on, |d| d.bg(p.accent.opacity(0.22)).border_color(p.accent).text_color(p.text))
                                        .when(!on, |d| d.bg(p.card_bg).border_color(p.border).text_color(p.text_secondary).hover(|s| s.bg(p.hover).text_color(p.text)))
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
                            .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(p.text_secondary).child(t!("Ayırma birimi boyutu")))
                            .child(
                                h_flex().gap_1p5().children(ALLOC_CHOICES.iter().enumerate().map(|(i, &(_, lbl))| {
                                    let on = self.alloc_idx == i;
                                    div()
                                        .id(("fmt-alloc", i))
                                        .flex_1()
                                        .h(px(30.))
                                        .rounded(theme::RADIUS_SM)
                                        .border_1()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_xs()
                                        .cursor_pointer()
                                        .when(on, |d| d.bg(p.accent.opacity(0.22)).border_color(p.accent).font_weight(FontWeight::SEMIBOLD).text_color(p.text))
                                        .when(!on, |d| d.bg(p.card_bg).border_color(p.border).text_color(p.text_secondary).hover(|s| s.bg(p.hover).text_color(p.text)))
                                        .child(lbl)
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
                            .child(div().text_xs().font_weight(FontWeight::MEDIUM).text_color(p.text_secondary).child(t!("Birim etiketi")))
                            .child(crate::text_menu::input(&self.label_input)),
                    )
                    .child(
                        h_flex()
                            .id("fmt-quick")
                            .gap_2()
                            .items_center()
                            .cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.quick = !this.quick;
                                cx.notify();
                            }))
                            .child(
                                div()
                                    .size(px(18.))
                                    .rounded(px(5.))
                                    .border_1()
                                    .border_color(if self.quick { p.accent } else { p.border })
                                    .bg(if self.quick { p.accent } else { p.card_bg })
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .when(self.quick, |d| d.child(Icon::new(L::Check).size(px(12.)).text_color(p.accent_text))),
                            )
                            .child(div().text_sm().child(t!("Hızlı biçimlendir"))),
                    )
                    .when(self.confirming, |d| {
                        d.child(
                            h_flex()
                                .w_full()
                                .p_2p5()
                                .gap_2()
                                .rounded(theme::RADIUS_SM)
                                .bg(danger.opacity(0.16))
                                .border_1()
                                .border_color(danger)
                                .items_start()
                                .child(div().pt_0p5().flex_shrink_0().child(Icon::new(L::TriangleAlert).size(px(15.)).text_color(danger)))
                                .child(
                                    div()
                                        .flex_1()
                                        .min_w_0()
                                        .text_xs()
                                        .child(t!("UYARI: Bu sürücüdeki TÜM veriler kalıcı olarak silinecek. Devam etmek için Biçimlendirmeyi onayla düğmesine tıklayın.")),
                                ),
                        )
                    })
                    .when_some(self.status.clone(), |d, (ok, msg)| {
                        let c: Hsla = if ok { rgb(0x22C55E).into() } else { danger };
                        d.child(div().w_full().min_w_0().text_xs().text_color(c).child(msg))
                    }),
            )
            .child(
                h_flex()
                    .px_4()
                    .py_3()
                    .justify_end()
                    .gap_2()
                    .border_t_1()
                    .border_color(p.divider)
                    .child(
                        div()
                            .id("fmt-cancel")
                            .min_w(px(84.))
                            .h(px(32.))
                            .px_3()
                            .rounded(theme::RADIUS_SM)
                            .bg(p.hover)
                            .border_1()
                            .border_color(p.border)
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_sm()
                            .cursor_pointer()
                            .hover(|s| s.bg(p.dialog_button_hover()))
                            .child(t!("Kapat"))
                            .on_click(|_, window, _| window.remove_window()),
                    )
                    .child(
                        div()
                            .id("fmt-start")
                            .min_w(px(100.))
                            .h(px(32.))
                            .px_4()
                            .rounded(theme::RADIUS_SM)
                            .bg(if self.confirming { danger } else { p.accent })
                            .text_color(if self.confirming { gpui::white() } else { p.accent_text })
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .when(protected || self.running, |d| d.opacity(0.45))
                            .when(!protected && !self.running, |d| {
                                d.cursor_pointer()
                                    .when(!self.confirming, |b| b.hover(|s| p.dialog_primary_hover(s)))
                                    .when(self.confirming, |b| b.hover(move |s| s.bg(danger.opacity(0.88))))
                                    .on_click(cx.listener(|this, _, _, cx| this.start_format(cx)))
                            })
                            .child(if self.running {
                                t!("Biçimlendiriliyor…")
                            } else if self.confirming {
                                t!("Biçimlendirmeyi onayla")
                            } else {
                                t!("Başlat")
                            }),
                    ),
            )
    }
}

// ============================================================================ Map / Disconnect Network Drive

struct ActiveMapDrive {
    window: AnyWindowHandle,
}
impl Global for ActiveMapDrive {}

pub fn close_map_drive(cx: &mut App) {
    let Some(win) = cx.try_global::<ActiveMapDrive>().map(|a| a.window) else { return };
    cx.remove_global::<ActiveMapDrive>();
    cx.defer(move |cx| {
        let _ = win.update(cx, |_, window, _| window.remove_window());
    });
}

/// Opens the natively draggable HyperGlass Map / Disconnect Network Drive window.
pub fn open_map_drive(cx: &mut App) {
    close_map_drive(cx);
    let display = cx
        .active_window()
        .and_then(|w| w.update(cx, |_, w, cx| w.display(cx).map(|d| d.id())).ok())
        .flatten()
        .or_else(|| cx.primary_display().map(|d| d.id()));
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(display, size(px(560.), px(448.)), cx))),
        display_id: display,
        window_min_size: Some(size(px(480.), px(380.))),
        window_background: crate::theme::properties_material(),
        ..rf_ui::title_bar::window_options()
    };
    match rf_ui::root::open(opts, cx, move |window, cx| {
        let hwnd = crate::look::window::hwnd_of(window);
        if hwnd != 0 {
            crate::glass::keep_out_of_capture(hwnd);
            rf_win::window::bring_to_front(hwnd);
        }
        cx.new(|cx| MapDriveView::new(window, cx))
    }) {
        Ok((win, _)) => {
            cx.set_global(ActiveMapDrive { window: win });
        }
        Err(e) => log::warn!("map drive dialog: could not open window: {e:#}"),
    }
}

struct MapDriveView {
    free_letters: Vec<char>,
    selected_letter: usize,
    letter_picker_open: bool,
    mapped: Vec<MappedDrive>,
    lan_hosts: Vec<String>,
    reconnect: bool,
    use_creds: bool,
    busy: bool,
    status: Option<(bool, String)>,
    unc_input: Entity<InputState>,
    user_input: Entity<InputState>,
    pass_input: Entity<InputState>,
    focus: FocusHandle,
    frame_dark: Option<bool>,
    acrylic_seen: bool,
    glass: crate::glass_watch::WindowGlass,
}

impl MapDriveView {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let unc_input = cx.new(|cx| InputState::new(window, cx).placeholder(r"\\server\share"));
        let user_input = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Kullanıcı adı (isteğe bağlı)")));
        let pass_input = cx.new(|cx| InputState::new(window, cx).placeholder(t!("Parola")).masked(true));
        let focus = cx.focus_handle();
        window.on_window_should_close(cx, |_, cx| {
            if cx.has_global::<ActiveMapDrive>() {
                cx.remove_global::<ActiveMapDrive>();
            }
            true
        });
        unc_input.update(cx, |s, cx| s.focus(window, cx));
        window.activate_window();

        let mut view = Self {
            free_letters: Vec::new(),
            selected_letter: 0,
            letter_picker_open: false,
            mapped: Vec::new(),
            lan_hosts: Vec::new(),
            reconnect: true,
            use_creds: false,
            busy: false,
            status: None,
            unc_input,
            user_input,
            pass_input,
            focus,
            frame_dark: None,
            acrylic_seen: crate::theme::properties_acrylic(),
            glass: Default::default(),
        };
        view.refresh_drives(cx);
        view
    }

    fn browse_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let owner_hwnd = crate::look::window::hwnd_of(window);
        let title = t!("Klasör seç").to_string();
        let (tx, rx) = futures::channel::oneshot::channel::<Option<std::path::PathBuf>>();
        rf_win::sta::run(move |_| {
            let owner = windows::Win32::Foundation::HWND(owner_hwnd as *mut _);
            let picked = rf_win::dialogs::pick(owner, &title, rf_win::dialogs::Pick::Folder);
            let _ = tx.send(picked);
        });
        cx.spawn_in(window, async move |this, cx| {
            if let Ok(Some(path)) = rx.await {
                let s = path.to_string_lossy().into_owned();
                let _ = this.update_in(cx, |me, window, cx| {
                    me.unc_input.update(cx, |inp, cx| {
                        inp.set_value(s, window, cx);
                        inp.focus(window, cx);
                    });
                    cx.notify();
                });
            }
        })
        .detach();
    }

    fn select_letter_char(&mut self, ch: char, cx: &mut Context<Self>) -> bool {
        let up = ch.to_ascii_uppercase();
        if let Some(ix) = self.free_letters.iter().position(|&c| c == up) {
            self.selected_letter = ix;
            self.letter_picker_open = false;
            cx.notify();
            return true;
        }
        false
    }

    fn refresh_drives(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let (free, mapped) = cx
                .background_executor()
                .spawn(async { (drive_tools::free_drive_letters(), drive_tools::list_mapped_drives()) })
                .await;
            let _ = this.update(cx, |me, cx| {
                me.free_letters = free;
                if me.selected_letter >= me.free_letters.len() {
                    me.selected_letter = 0;
                }
                me.mapped = mapped;
                cx.notify();
            });
            let hosts = cx
                .background_executor()
                .spawn(async {
                    rf_win::network::discover_smb_neighbors(&|| false)
                        .into_iter()
                        .map(|(name, _)| name)
                        .take(8)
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

    fn connect(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(&letter) = self.free_letters.get(self.selected_letter) else {
            self.status = Some((false, t!("Kullanılabilir sürücü harfi yok.").to_string()));
            cx.notify();
            return;
        };
        let unc = self.unc_input.read(cx).value().trim().to_string();
        if let Err(e) = drive_tools::validate_unc_path(&unc) {
            self.status = Some((false, e.to_string()));
            cx.notify();
            return;
        }
        let user = self.use_creds.then(|| self.user_input.read(cx).value().trim().to_string()).filter(|s| !s.is_empty());
        let pass = self.use_creds.then(|| self.pass_input.read(cx).value().to_string()).filter(|s| !s.is_empty());
        let reconnect = self.reconnect;
        self.busy = true;
        self.status = None;
        cx.notify();

        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    drive_tools::map_network_drive(letter, &unc, user.as_deref(), pass.as_deref(), reconnect)
                })
                .await;
            let _ = this.update(cx, |me, cx| {
                me.busy = false;
                match res {
                    Ok(()) => {
                        me.status = Some((true, format!("{letter}: {}", t!("bağlandı."))));
                        me.refresh_drives(cx);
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

    fn disconnect(&mut self, letter: char, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.status = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move { drive_tools::disconnect_network_drive(letter, false) })
                .await;
            let _ = this.update(cx, |me, cx| {
                me.busy = false;
                match res {
                    Ok(()) => {
                        me.status = Some((true, format!("{letter}: {}", t!("bağlantısı kesildi."))));
                        me.refresh_drives(cx);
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
            |v: &mut MapDriveView| &mut v.glass,
        );
        let title = t!("Ağ sürücüsüne bağlan");
        window.set_window_title(title);
        let bar_w = title_bar_width(window.viewport_size().width, window.rem_size());
        let cur_letter = self.free_letters.get(self.selected_letter).copied().unwrap_or('Z');
        let picker_open = self.letter_picker_open;
        let danger: Hsla = rgb(0xDC2626).into();

        let letter_popover = picker_open.then(|| {
            let total_free = self.free_letters.len();
            div()
                .id("map-letter-backdrop")
                .absolute()
                .inset_0()
                .on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, cx| {
                    this.letter_picker_open = false;
                    cx.notify();
                }))
                .child(
                    v_flex()
                        .id("map-letter-popover")
                        .absolute()
                        .top(px(98.))
                        .left(px(16.))
                        .w(px(276.))
                        .p_2p5()
                        .gap_2()
                        .rounded(theme::RADIUS)
                        .bg(if p.dark { hsla(0., 0., 0.12, 0.97) } else { hsla(0., 0., 0.99, 0.98) })
                        .border_1()
                        .border_color(p.border)
                        .shadow_lg()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .child(
                            h_flex()
                                .justify_between()
                                .items_center()
                                .px_1()
                                .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(p.text_secondary).child(t!("Sürücü harfi seç")))
                                .child(div().text_xs().text_color(p.text_tertiary).child(format!("{total_free}"))),
                        )
                        .child(if self.free_letters.is_empty() {
                            div()
                                .py_3()
                                .text_center()
                                .text_xs()
                                .text_color(p.text_secondary)
                                .child(t!("Kullanılabilir sürücü harfi yok."))
                                .into_any_element()
                        } else {
                            div()
                                .grid()
                                .grid_cols(6)
                                .gap_1()
                                .children(self.free_letters.iter().enumerate().map(|(ix, &ch)| {
                                    let active = ix == self.selected_letter;
                                    div()
                                        .id(("map-letter-opt", ix))
                                        .h(px(30.))
                                        .rounded(theme::RADIUS_SM)
                                        .border_1()
                                        .flex()
                                        .items_center()
                                        .justify_center()
                                        .text_xs()
                                        .font_weight(if active { FontWeight::BOLD } else { FontWeight::MEDIUM })
                                        .cursor_pointer()
                                        .when(active, |d| d.bg(p.accent).border_color(p.accent).text_color(p.accent_text))
                                        .when(!active, |d| {
                                            d.bg(p.card_bg)
                                                .border_color(p.border)
                                                .text_color(p.text)
                                                .hover(|s| s.bg(p.selection).border_color(p.accent))
                                        })
                                        .child(format!("{ch}:"))
                                        .on_click(cx.listener(move |this, _, _, cx| {
                                            this.selected_letter = ix;
                                            this.letter_picker_open = false;
                                            cx.notify();
                                        }))
                                }))
                                .into_any_element()
                        }),
                )
        });

        v_flex()
            .id("hyperglass-map-drive")
            .relative()
            .size_full()
            .bg(p.window_bg)
            .text_color(p.text)
            .track_focus(&self.focus)
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                if ev.keystroke.key == "escape" {
                    cx.stop_propagation();
                    if this.letter_picker_open {
                        this.letter_picker_open = false;
                        cx.notify();
                    } else {
                        window.remove_window();
                    }
                    return;
                }
                if this.letter_picker_open {
                    if let Some(ch) = ev.keystroke.key.chars().next().filter(|_| ev.keystroke.key.len() == 1 && !ev.keystroke.modifiers.control && !ev.keystroke.modifiers.alt)
                        && ch.is_ascii_alphabetic()
                        && this.select_letter_char(ch, cx)
                    {
                        cx.stop_propagation();
                        return;
                    }
                    if ev.keystroke.key == "up" && !this.free_letters.is_empty() {
                        this.selected_letter = (this.selected_letter + this.free_letters.len() - 1) % this.free_letters.len();
                        cx.stop_propagation();
                        cx.notify();
                    } else if ev.keystroke.key == "down" && !this.free_letters.is_empty() {
                        this.selected_letter = (this.selected_letter + 1) % this.free_letters.len();
                        cx.stop_propagation();
                        cx.notify();
                    } else if ev.keystroke.key == "enter" {
                        this.letter_picker_open = false;
                        cx.stop_propagation();
                        cx.notify();
                    }
                } else if ev.keystroke.key == "enter" && !ev.keystroke.modifiers.control && !ev.keystroke.modifiers.alt {
                    this.connect(cx);
                    cx.stop_propagation();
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
                            .child(Icon::new(L::Network).size(icon::SM).text_color(p.accent))
                            .child(div().flex_1().min_w_0().truncate().child(title)),
                    ),
                ),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .px_4()
                    .pt_2()
                    .pb_3()
                    .gap_3()
                    .child(
                        h_flex()
                            .gap_2()
                            .items_end()
                            .child(
                                v_flex()
                                    .gap_1()
                                    .child(div().text_xs().text_color(p.text_secondary).child(t!("Sürücü")))
                                    .child(
                                        h_flex()
                                            .id("map-letter-picker-btn")
                                            .w(px(78.))
                                            .h(px(34.))
                                            .px_2p5()
                                            .rounded(theme::RADIUS_SM)
                                            .bg(if picker_open { p.selection } else { p.card_bg })
                                            .border_1()
                                            .border_color(if picker_open { p.accent } else { p.border })
                                            .justify_between()
                                            .items_center()
                                            .cursor_pointer()
                                            .hover(|s| s.bg(p.hover).border_color(p.accent))
                                            .child(div().text_sm().font_weight(FontWeight::BOLD).child(format!("{cur_letter}:")))
                                            .child(Icon::new(if picker_open { L::ChevronUp } else { L::ChevronDown }).size(px(13.)).text_color(p.text_secondary))
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.letter_picker_open = !this.letter_picker_open;
                                                if this.letter_picker_open {
                                                    window.focus(&this.focus, cx);
                                                }
                                                cx.notify();
                                            })),
                                    ),
                            )
                            .child(
                                v_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_1()
                                    .child(div().text_xs().text_color(p.text_secondary).child(t!("Klasör (UNC yolu)")))
                                    .child(crate::text_menu::input(&self.unc_input)),
                            )
                            .child(
                                div()
                                    .id("map-browse-btn")
                                    .h(px(34.))
                                    .px_3()
                                    .rounded(theme::RADIUS_SM)
                                    .bg(p.card_bg)
                                    .border_1()
                                    .border_color(p.border)
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_xs()
                                    .font_weight(FontWeight::MEDIUM)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(p.hover).border_color(p.accent))
                                    .child(t!("Gözat…"))
                                    .on_click(cx.listener(|this, _, window, cx| this.browse_folder(window, cx))),
                            ),
                    )
                    .when(!self.lan_hosts.is_empty(), |d| {
                        d.child(
                            h_flex().gap_1p5().flex_wrap().items_center().children(self.lan_hosts.iter().enumerate().map(|(i, host)| {
                                let unc_prefix = format!("\\\\{host}\\");
                                let lbl = host.clone();
                                div()
                                    .id(("lan-chip", i))
                                    .px_2p5()
                                    .py(px(3.))
                                    .rounded_full()
                                    .bg(p.card_bg)
                                    .border_1()
                                    .border_color(p.border)
                                    .text_xs()
                                    .text_color(p.text_secondary)
                                    .cursor_pointer()
                                    .hover(|s| s.bg(p.hover).text_color(p.text))
                                    .child(lbl)
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        let v = unc_prefix.clone();
                                        this.unc_input.update(cx, |s, cx| {
                                            s.set_value(v, window, cx);
                                            s.focus(window, cx);
                                        });
                                        cx.notify();
                                    }))
                            })),
                        )
                    })
                    .child(
                        h_flex()
                            .gap_4()
                            .child(
                                h_flex()
                                    .id("map-reconnect")
                                    .gap_1p5()
                                    .items_center()
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.reconnect = !this.reconnect;
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .size(px(16.))
                                            .rounded(px(4.))
                                            .border_1()
                                            .border_color(if self.reconnect { p.accent } else { p.border })
                                            .bg(if self.reconnect { p.accent } else { p.card_bg })
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .when(self.reconnect, |d| d.child(Icon::new(L::Check).size(px(11.)).text_color(p.accent_text))),
                                    )
                                    .child(div().text_xs().child(t!("Oturum açılışında yeniden bağlan"))),
                            )
                            .child(
                                h_flex()
                                    .id("map-creds")
                                    .gap_1p5()
                                    .items_center()
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.use_creds = !this.use_creds;
                                        cx.notify();
                                    }))
                                    .child(
                                        div()
                                            .size(px(16.))
                                            .rounded(px(4.))
                                            .border_1()
                                            .border_color(if self.use_creds { p.accent } else { p.border })
                                            .bg(if self.use_creds { p.accent } else { p.card_bg })
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .when(self.use_creds, |d| d.child(Icon::new(L::Check).size(px(11.)).text_color(p.accent_text))),
                                    )
                                    .child(div().text_xs().child(t!("Farklı kimlik bilgileri kullan"))),
                            ),
                    )
                    .when(self.use_creds, |d| {
                        d.child(
                            h_flex()
                                .gap_2()
                                .child(div().flex_1().child(crate::text_menu::input(&self.user_input)))
                                .child(div().flex_1().child(crate::text_menu::input(&self.pass_input))),
                        )
                    })
                    .child(
                        v_flex()
                            .flex_1()
                            .min_h_0()
                            .gap_1p5()
                            .child(
                                h_flex()
                                    .justify_between()
                                    .items_center()
                                    .child(
                                        h_flex()
                                            .gap_1p5()
                                            .items_center()
                                            .child(div().text_xs().font_weight(FontWeight::SEMIBOLD).text_color(p.text_secondary).child(t!("Bağlı ağ sürücüleri")))
                                            .child(div().text_xs().text_color(p.text_tertiary).child(format!("({})", self.mapped.len()))),
                                    )
                                    .child(
                                        div()
                                            .id("map-refresh-btn")
                                            .size(px(22.))
                                            .rounded(theme::RADIUS_SM)
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .cursor_pointer()
                                            .hover(|s| s.bg(p.hover))
                                            .tooltip(|_, cx| rf_ui::tooltip::label(t!("Yenile"), cx))
                                            .child(Icon::new(L::RotateCw).size(px(12.)).text_color(p.text_secondary))
                                            .on_click(cx.listener(|this, _, _, cx| this.refresh_drives(cx))),
                                    ),
                            )
                            .child(
                                div()
                                    .id("mapped-list-scroll")
                                    .flex_1()
                                    .min_h_0()
                                    .overflow_y_scroll()
                                    .rounded(theme::RADIUS)
                                    .bg(p.card_bg)
                                    .border_1()
                                    .border_color(p.border)
                                    .p_2()
                                    .child(if self.mapped.is_empty() {
                                        div().py_5().text_center().text_xs().text_color(p.text_secondary).child(t!("Bağlı ağ sürücüsü yok.")).into_any_element()
                                    } else {
                                        v_flex()
                                            .gap_1p5()
                                            .children(self.mapped.iter().enumerate().map(|(i, m)| {
                                                let l = m.letter;
                                                let remote = m.remote.clone();
                                                let open_root = std::path::PathBuf::from(format!("{l}:\\"));
                                                h_flex()
                                                    .px_2p5()
                                                    .py_1p5()
                                                    .rounded(theme::RADIUS_SM)
                                                    .bg(p.hover)
                                                    .border_1()
                                                    .border_color(p.border)
                                                    .items_center()
                                                    .justify_between()
                                                    .gap_2()
                                                    .child(
                                                        h_flex()
                                                            .gap_2()
                                                            .min_w_0()
                                                            .items_center()
                                                            .child(Icon::new(L::Network).size(px(14.)).text_color(p.text_secondary))
                                                            .child(div().text_xs().font_weight(FontWeight::BOLD).text_color(p.accent).child(format!("{l}:")))
                                                            .child(div().text_xs().truncate().child(remote)),
                                                    )
                                                    .child(
                                                        h_flex()
                                                            .gap_1()
                                                            .flex_shrink_0()
                                                            .items_center()
                                                            .child(
                                                                div()
                                                                    .id(("open-mapped", i))
                                                                    .size(px(26.))
                                                                    .rounded(theme::RADIUS_SM)
                                                                    .bg(p.card_bg)
                                                                    .border_1()
                                                                    .border_color(p.border)
                                                                    .flex()
                                                                    .items_center()
                                                                    .justify_center()
                                                                    .cursor_pointer()
                                                                    .hover(|s| s.bg(p.selection).border_color(p.accent))
                                                                    .tooltip(|_, cx| rf_ui::tooltip::label(t!("Aç"), cx))
                                                                    .child(Icon::new(L::SquareArrowOutUpRight).size(px(12.)).text_color(p.text_secondary))
                                                                    .on_click(move |_, _, cx| {
                                                                        let root = open_root.clone();
                                                                        cx.defer(move |cx| {
                                                                            crate::open_main_window_in_front_at(Some(rf_core::Location::Path(root)), None, cx);
                                                                        });
                                                                    }),
                                                            )
                                                            .child(
                                                                div()
                                                                    .id(("unmap", i))
                                                                    .px_2p5()
                                                                    .py_1()
                                                                    .rounded(theme::RADIUS_SM)
                                                                    .bg(danger.opacity(0.16))
                                                                    .text_color(danger)
                                                                    .text_xs()
                                                                    .font_weight(FontWeight::MEDIUM)
                                                                    .cursor_pointer()
                                                                    .hover(move |s| s.bg(danger.opacity(0.28)))
                                                                    .child(t!("Bağlantıyı kes"))
                                                                    .on_click(cx.listener(move |this, _, _, cx| this.disconnect(l, cx))),
                                                            ),
                                                    )
                                            }))
                                            .into_any_element()
                                    }),
                            ),
                    )
                    .when_some(self.status.clone(), |d, (ok, msg)| {
                        let c: Hsla = if ok { rgb(0x22C55E).into() } else { danger };
                        d.child(div().text_xs().text_color(c).child(msg))
                    }),
            )
            .child(
                h_flex()
                    .px_4()
                    .py_3()
                    .justify_end()
                    .gap_2()
                    .border_t_1()
                    .border_color(p.divider)
                    .child(
                        div()
                            .id("map-close-btn")
                            .min_w(px(84.))
                            .h(px(32.))
                            .px_3()
                            .rounded(theme::RADIUS_SM)
                            .bg(p.hover)
                            .border_1()
                            .border_color(p.border)
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_sm()
                            .cursor_pointer()
                            .hover(|s| s.bg(p.dialog_button_hover()))
                            .child(t!("Kapat"))
                            .on_click(|_, window, _| window.remove_window()),
                    )
                    .child(
                        div()
                            .id("map-connect-btn")
                            .min_w(px(108.))
                            .h(px(32.))
                            .px_4()
                            .rounded(theme::RADIUS_SM)
                            .bg(p.accent)
                            .text_color(p.accent_text)
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_sm()
                            .font_weight(FontWeight::SEMIBOLD)
                            .when(self.busy, |d| d.opacity(0.45))
                            .when(!self.busy, |d| {
                                d.cursor_pointer()
                                    .hover(|s| p.dialog_primary_hover(s))
                                    .on_click(cx.listener(|this, _, _, cx| this.connect(cx)))
                            })
                            .child(if self.busy { t!("Bağlanıyor…") } else { t!("Bağlan") }),
                    ),
            )
            .children(letter_popover)
    }
}
