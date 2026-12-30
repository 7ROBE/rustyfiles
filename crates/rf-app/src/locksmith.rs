//! Interactive HyperGlass File Locksmith ("Who's using this?").
//!
//! Replaces the legacy non-interactive notice for `show_lockers` with a dedicated HyperGlass
//! unlocker window backed by `rf_win::lockers::holdings`:
//! - Scans locked files and folder working-directory holders off the UI thread.
//! - Groups all held paths per process PID, marks protected OS processes (`!can_close`), and guards
//!   against PID reuse (`began_after`).
//! - Lets the user gracefully close (`WM_CLOSE`) or force-end (`TerminateProcess`) any unlocked
//!   process individually or in one click, then automatically re-scans until free.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use gpui::*;
use rf_ui::tokens::icon;
use rf_ui::{FluentBuilder as _, Icon, IconName as L, h_flex, v_flex};
use rf_win::lockers::Holdings;

use crate::t;
use crate::theme::Palette;

const WIN_W: f32 = 540.0;
const WIN_H: f32 = 460.0;

/// One locking process and all files / folder locks it holds on the inspected targets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LockerGroup {
    pub pid: u32,
    pub name: String,
    pub can_close: bool,
    pub files: Vec<PathBuf>,
    pub folder_lock: bool,
}

/// Groups a raw [`Holdings`] scan by PID, sorted alphabetically by process name. Pure.
pub(crate) fn group_holdings(h: &Holdings) -> Vec<LockerGroup> {
    let mut map: BTreeMap<u32, LockerGroup> = BTreeMap::new();
    for hf in &h.files {
        for l in &hf.lockers {
            let entry = map.entry(l.pid).or_insert_with(|| LockerGroup {
                pid: l.pid,
                name: if l.name.is_empty() { format!("PID {}", l.pid) } else { l.name.clone() },
                can_close: rf_win::lockers::can_close(l),
                files: Vec::new(),
                folder_lock: false,
            });
            if !entry.files.contains(&hf.path) {
                entry.files.push(hf.path.clone());
            }
        }
    }
    for l in &h.folder_lockers {
        let entry = map.entry(l.pid).or_insert_with(|| LockerGroup {
            pid: l.pid,
            name: if l.name.is_empty() { format!("PID {}", l.pid) } else { l.name.clone() },
            can_close: rf_win::lockers::can_close(l),
            files: Vec::new(),
            folder_lock: false,
        });
        entry.folder_lock = true;
    }
    let mut out: Vec<LockerGroup> = map.into_values().collect();
    out.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()).then(a.pid.cmp(&b.pid)));
    out
}

/// Formats a plain-text summary suitable for clipboard copy. Pure.
pub(crate) fn format_summary(targets: &[PathBuf], groups: &[LockerGroup]) -> String {
    let mut lines = Vec::new();
    for t in targets {
        lines.push(format!("Target: {}", t.display()));
    }
    if groups.is_empty() {
        lines.push("No locking processes found.".into());
    } else {
        for g in groups {
            lines.push(format!("{} (PID {})", g.name, g.pid));
            for f in &g.files {
                lines.push(format!("  - {}", f.display()));
            }
            if g.folder_lock {
                lines.push("  - [Folder handle / working directory]".into());
            }
        }
    }
    lines.join("\r\n")
}

/// Opens the standalone HyperGlass File Locksmith window inspecting `paths`.
pub fn open(paths: Vec<PathBuf>, cx: &mut App) {
    if paths.is_empty() {
        return;
    }
    let display = cx.primary_display().map(|d| d.id());
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(display, size(px(WIN_W), px(WIN_H)), cx))),
        display_id: display,
        window_min_size: Some(size(px(420.), px(320.))),
        window_background: crate::theme::properties_material(),
        ..rf_ui::title_bar::window_options()
    };
    if let Err(e) = rf_ui::root::open(opts, cx, move |window, cx| {
        let hwnd = crate::look::window::hwnd_of(window);
        if hwnd != 0 {
            crate::glass::keep_out_of_capture(hwnd);
        }
        cx.new(|cx| LocksmithView::new(hwnd, paths, cx))
    }) {
        log::warn!("locksmith: could not open window: {e:#}");
    }
}

struct LocksmithView {
    hwnd: isize,
    paths: Vec<PathBuf>,
    scanning: bool,
    partial: bool,
    error: Option<String>,
    status: Option<String>,
    scan_time: SystemTime,
    groups: Vec<LockerGroup>,
    copied: bool,
    frame_dark: Option<bool>,
    acrylic_seen: bool,
    glass: crate::glass_watch::WindowGlass,
    _scan_task: Option<Task<()>>,
}

impl LocksmithView {
    fn new(hwnd: isize, paths: Vec<PathBuf>, cx: &mut Context<Self>) -> Self {
        let mut me = Self {
            hwnd,
            paths,
            scanning: true,
            partial: false,
            error: None,
            status: None,
            scan_time: SystemTime::now(),
            groups: Vec::new(),
            copied: false,
            frame_dark: None,
            acrylic_seen: crate::theme::properties_acrylic(),
            glass: Default::default(),
            _scan_task: None,
        };
        me.rescan(cx);
        me
    }

    fn rescan(&mut self, cx: &mut Context<Self>) {
        self.scanning = true;
        self.error = None;
        self.copied = false;
        let targets = self.paths.clone();
        self._scan_task = Some(cx.spawn(async move |this, cx| {
            let started = SystemTime::now();
            let result = cx
                .background_executor()
                .spawn(async move { rf_win::lockers::holdings(&targets) })
                .await;
            let _ = this.update(cx, |me, cx| {
                me.scanning = false;
                me.scan_time = started;
                match result {
                    Ok(h) => {
                        me.partial = h.partial;
                        me.groups = group_holdings(&h);
                    }
                    Err(e) => {
                        log::warn!("locksmith: scan failed: {e:#}");
                        me.error = Some(t!("Windows bunu şu anda söyleyemedi.").to_string());
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn close_graceful(&mut self, pid: u32, name: String, cx: &mut Context<Self>) {
        let scan_time = self.scan_time;
        self.status = Some(format!("{}…", t!("Kapatma isteği gönderiliyor")));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let msg = cx
                .background_executor()
                .spawn(async move {
                    if rf_win::lockers::began_after(pid, scan_time) {
                        return format!("{name} (PID {pid}): {}", t!("İşlem zaten değişmiş"));
                    }
                    let sent = rf_win::lockers::ask_to_close(pid);
                    if sent == 0 {
                        format!("{name}: {}", t!("Görünür pencere yok — Zorla sonlandır deneyin"))
                    } else {
                        format!("{name}: {}", t!("Kapatma isteği gönderildi"))
                    }
                })
                .await;
            cx.background_executor().timer(Duration::from_millis(400)).await;
            let _ = this.update(cx, |me, cx| {
                me.status = Some(msg);
                me.rescan(cx);
            });
        })
        .detach();
    }

    fn force_end(&mut self, pid: u32, name: String, cx: &mut Context<Self>) {
        let scan_time = self.scan_time;
        self.status = Some(format!("{}…", t!("Sonlandırılıyor")));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let msg = cx
                .background_executor()
                .spawn(async move {
                    if rf_win::lockers::began_after(pid, scan_time) {
                        return format!("{name} (PID {pid}): {}", t!("İşlem zaten değişmiş"));
                    }
                    match rf_win::lockers::end(pid) {
                        Ok(()) => format!("{name} (PID {pid}): {}", t!("Sonlandırıldı")),
                        Err(e) => format!("{name}: {}", e),
                    }
                })
                .await;
            cx.background_executor().timer(Duration::from_millis(240)).await;
            let _ = this.update(cx, |me, cx| {
                me.status = Some(msg);
                me.rescan(cx);
            });
        })
        .detach();
    }

    fn close_all_safe(&mut self, cx: &mut Context<Self>) {
        let pids: Vec<u32> = self.groups.iter().filter(|g| g.can_close).map(|g| g.pid).collect();
        if pids.is_empty() {
            return;
        }
        let scan_time = self.scan_time;
        self.status = Some(format!("{}…", t!("Kapatma isteği gönderiliyor")));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let count = cx
                .background_executor()
                .spawn(async move {
                    let mut closed = 0usize;
                    for pid in pids {
                        if !rf_win::lockers::began_after(pid, scan_time) && rf_win::lockers::ask_to_close(pid) > 0 {
                            closed += 1;
                        }
                    }
                    closed
                })
                .await;
            cx.background_executor().timer(Duration::from_millis(500)).await;
            let _ = this.update(cx, |me, cx| {
                me.status = Some(format!("{count} {}", t!("uygulamaya kapatma isteği gönderildi")));
                me.rescan(cx);
            });
        })
        .detach();
    }
}

impl Render for LocksmithView {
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
            |v: &mut LocksmithView| &mut v.glass,
        );
        window.set_window_title(t!("Dosya Kilidi Açıcı"));

        let target_label = if self.paths.len() == 1 {
            self.paths[0].display().to_string()
        } else {
            format!("{} {}", self.paths.len(), t!("öğe seçili"))
        };
        let has_closeable = self.groups.iter().any(|g| g.can_close);

        v_flex()
            .id("locksmith-root")
            .size_full()
            .bg(p.window_bg)
            .text_color(p.text)
            // Title bar
            .child(
                h_flex()
                    .h(px(40.))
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
                            .child(Icon::new(L::LockOpen).size(icon::SM).text_color(p.accent))
                            .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(t!("Dosya Kilidi Açıcı"))),
                    )
                    .child(
                        div()
                            .id("locksmith-close")
                            .size(px(24.))
                            .rounded(px(6.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_color(p.text_secondary)
                            .hover(|s| s.bg(p.danger).text_color(gpui::white()))
                            .cursor_pointer()
                            .child(Icon::new(L::X).size(px(13.)))
                            .on_click(|_, window, _| window.remove_window()),
                    ),
            )
            // Target strip
            .child(
                h_flex()
                    .px_3p5()
                    .py_2()
                    .gap_2()
                    .items_center()
                    .border_b_1()
                    .border_color(p.border)
                    .bg(p.tile_bg)
                    .child(Icon::new(L::FileText).size(icon::XS).text_color(p.text_secondary))
                    .child(div().flex_1().min_w_0().truncate().text_xs().text_color(p.text_secondary).child(target_label)),
            )
            // Main body
            .child(if self.scanning {
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .child(Icon::new(L::RotateCw).size(px(24.)).text_color(p.accent))
                    .child(div().text_xs().text_color(p.text_secondary).child(t!("Kilitli tutamaçlar taranıyor…")))
                    .into_any_element()
            } else if let Some(err) = &self.error {
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .p_4()
                    .child(Icon::new(L::CircleAlert).size(px(26.)).text_color(p.danger))
                    .child(div().text_xs().text_color(p.text).child(err.clone()))
                    .into_any_element()
            } else if self.groups.is_empty() {
                v_flex()
                    .flex_1()
                    .items_center()
                    .justify_center()
                    .gap_2()
                    .p_5()
                    .child(Icon::new(L::CircleCheck).size(px(30.)).text_color(Hsla::from(rgb(0x10B981))))
                    .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child(t!("Kullanan program yok")))
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.text_secondary)
                            .text_center()
                            .child(t!("Bu öğeleri şu anda açık tutan bir program yok — güvenle taşıyabilir, yeniden adlandırabilir veya silebilirsiniz.")),
                    )
                    .into_any_element()
            } else {
                div()
                    .id("locksmith-list")
                    .flex_1()
                    .overflow_y_scroll()
                    .p_3()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .children(self.groups.iter().enumerate().map(|(ix, g)| {
                        let pid = g.pid;
                        let name_c = g.name.clone();
                        let name_f = g.name.clone();
                        let shown_files: Vec<String> = g
                            .files
                            .iter()
                            .take(4)
                            .map(|f| f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| f.display().to_string()))
                            .collect();
                        let more_files = g.files.len().saturating_sub(4);

                        v_flex()
                            .id(("lock-card", ix))
                            .p_2p5()
                            .rounded(px(9.))
                            .border_1()
                            .border_color(p.border)
                            .bg(p.tile_bg)
                            .gap_1p5()
                            .child(
                                h_flex()
                                    .items_center()
                                    .justify_between()
                                    .gap_2()
                                    .child(
                                        h_flex()
                                            .flex_1()
                                            .min_w_0()
                                            .items_center()
                                            .gap_2()
                                            .child(
                                                Icon::new(if g.can_close { L::AppWindow } else { L::ShieldAlert })
                                                    .size(icon::SM)
                                                    .text_color(if g.can_close { p.accent } else { Hsla::from(rgb(0xF59E0B)) }),
                                            )
                                            .child(div().min_w_0().truncate().text_sm().font_weight(FontWeight::SEMIBOLD).child(g.name.clone()))
                                            .child(
                                                div()
                                                    .px_1p5()
                                                    .py_0p5()
                                                    .rounded(px(4.))
                                                    .bg(p.hover)
                                                    .text_xs()
                                                    .text_color(p.text_secondary)
                                                    .child(format!("PID {pid}")),
                                            ),
                                    )
                                    .child(if g.can_close {
                                        h_flex()
                                            .gap_1()
                                            .child(
                                                div()
                                                    .id(("lock-close", ix))
                                                    .px_2()
                                                    .py_1()
                                                    .rounded(px(6.))
                                                    .border_1()
                                                    .border_color(p.border)
                                                    .bg(p.card_bg)
                                                    .hover(|s| s.bg(p.hover))
                                                    .text_xs()
                                                    .cursor_pointer()
                                                    .child(t!("Kapat"))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.close_graceful(pid, name_c.clone(), cx);
                                                    })),
                                            )
                                            .child(
                                                div()
                                                    .id(("lock-kill", ix))
                                                    .px_2()
                                                    .py_1()
                                                    .rounded(px(6.))
                                                    .bg(p.danger)
                                                    .text_xs()
                                                    .font_weight(FontWeight::SEMIBOLD)
                                                    .text_color(gpui::white())
                                                    .cursor_pointer()
                                                    .child(t!("Zorla sonlandır"))
                                                    .on_click(cx.listener(move |this, _, _, cx| {
                                                        this.force_end(pid, name_f.clone(), cx);
                                                    })),
                                            )
                                            .into_any_element()
                                    } else {
                                        div()
                                            .px_2()
                                            .py_0p5()
                                            .rounded(px(5.))
                                            .bg(p.hover)
                                            .text_xs()
                                            .text_color(p.text_secondary)
                                            .child(t!("Korumalı sistem süreci"))
                                            .into_any_element()
                                    }),
                            )
                            .when(!shown_files.is_empty() || g.folder_lock, |d| {
                                d.child(
                                    v_flex()
                                        .pl_6()
                                        .gap_0p5()
                                        .children(shown_files.into_iter().map(|f| {
                                            div().text_xs().text_color(p.text_secondary).truncate().child(format!("• {f}"))
                                        }))
                                        .when(more_files > 0, |d| {
                                            d.child(div().text_xs().text_color(p.text_secondary).child(format!("+{more_files} {}", t!("dosya daha"))))
                                        })
                                        .when(g.folder_lock, |d| {
                                            d.child(div().text_xs().text_color(p.text_secondary).child(format!("• {}", t!("Klasör çalışma dizini / tutamacı"))))
                                        }),
                                )
                            })
                    }))
                    .when(self.partial, |d| {
                        d.child(
                            div()
                                .px_2()
                                .py_1()
                                .text_xs()
                                .text_color(p.text_secondary)
                                .child(t!("Not: Büyük klasörlerde tarama ilk 2000 dosya ile sınırlandırılır.")),
                        )
                    })
                    .into_any_element()
            })
            // Status line (optional)
            .when_some(self.status.clone(), |d, st| {
                d.child(
                    div()
                        .px_3p5()
                        .py_1()
                        .border_t_1()
                        .border_color(p.border)
                        .text_xs()
                        .text_color(p.text_secondary)
                        .truncate()
                        .child(st),
                )
            })
            // Footer buttons
            .child(
                h_flex()
                    .px_3()
                    .py_2()
                    .gap_2()
                    .border_t_1()
                    .border_color(p.border)
                    .justify_between()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(
                                div()
                                    .id("locksmith-refresh")
                                    .px_2p5()
                                    .py_1()
                                    .rounded(px(6.))
                                    .border_1()
                                    .border_color(p.border)
                                    .bg(p.tile_bg)
                                    .hover(|s| s.bg(p.hover))
                                    .text_xs()
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(Icon::new(L::RotateCw).size(px(12.)))
                                    .child(t!("Yenile"))
                                    .on_click(cx.listener(|this, _, _, cx| this.rescan(cx))),
                            )
                            .child(
                                div()
                                    .id("locksmith-copy")
                                    .px_2p5()
                                    .py_1()
                                    .rounded(px(6.))
                                    .border_1()
                                    .border_color(p.border)
                                    .bg(p.tile_bg)
                                    .hover(|s| s.bg(p.hover))
                                    .text_xs()
                                    .cursor_pointer()
                                    .flex()
                                    .items_center()
                                    .gap_1()
                                    .child(Icon::new(L::Copy).size(px(12.)))
                                    .child(if self.copied { t!("Kopyalandı") } else { t!("Ayrıntıları kopyala") })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        let txt = format_summary(&this.paths, &this.groups);
                                        cx.write_to_clipboard(ClipboardItem::new_string(txt));
                                        this.copied = true;
                                        cx.notify();
                                    })),
                            ),
                    )
                    .when(has_closeable, |d| {
                        d.child(
                            div()
                                .id("locksmith-close-all")
                                .px_2p5()
                                .py_1()
                                .rounded(px(6.))
                                .bg(p.accent)
                                .text_xs()
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(gpui::white())
                                .cursor_pointer()
                                .child(t!("Tümünü kapat"))
                                .on_click(cx.listener(|this, _, _, cx| this.close_all_safe(cx))),
                        )
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use rf_win::lockers::{HeldFile, Holdings, Locker};
    use super::{format_summary, group_holdings};

    #[test]
    fn groups_files_and_folder_lockers_by_pid() {
        let h = Holdings {
            files: vec![
                HeldFile {
                    path: PathBuf::from(r"C:\test\a.txt"),
                    lockers: vec![Locker { pid: 99999, name: "notepad.exe".into() }],
                },
                HeldFile {
                    path: PathBuf::from(r"C:\test\b.txt"),
                    lockers: vec![Locker { pid: 99999, name: "notepad.exe".into() }],
                },
            ],
            folder_lockers: vec![Locker { pid: 88888, name: "pwsh.exe".into() }],
            partial: false,
        };
        let groups = group_holdings(&h);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].name, "notepad.exe");
        assert_eq!(groups[0].files.len(), 2);
        assert!(!groups[0].folder_lock);
        assert_eq!(groups[1].name, "pwsh.exe");
        assert!(groups[1].folder_lock);
        let txt = format_summary(&[PathBuf::from(r"C:\test")], &groups);
        assert!(txt.contains("notepad.exe (PID 99999)"));
        assert!(txt.contains("pwsh.exe (PID 88888)"));
    }
}
