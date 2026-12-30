//! PowerToys Command Palette-style extensions inside HyperSearch:
//! Everything search (`ev `), Shell/Run (`> `), Window Walker (`< `), System commands (`sys `),
//! Process killer (`kill `), Extended calculator & unit/base converter (`= `), and custom Web
//! search aliases (`g `, `yt `, `gh `, `w `).
//!
//! All provider searches run off the UI thread inside `quick_search::search`.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rf_core::cmdpal::{self, ActiveAlias, ActiveKind, ExtensionAliases, Snippet, SnippetCommand, SystemAction};
use rf_ui::IconName as L;

use super::{Found, Item, Section, Target, file_name};
use crate::t;

/// Display name and icon for an active extension chip in the HyperSearch search bar.
pub(super) fn chip_face(kind: &ActiveKind) -> (String, L) {
    match kind {
        ActiveKind::Everything => ("Everything".to_string(), L::Search),
        ActiveKind::Shell => (t!("Komut çalıştır").to_string(), L::Terminal),
        ActiveKind::Windows => (t!("Açık pencereler").to_string(), L::AppWindow),
        ActiveKind::System => (t!("Sistem komutları").to_string(), L::Zap),
        ActiveKind::Processes => (t!("İşlemi sonlandır").to_string(), L::Activity),
        ActiveKind::Calculator => (t!("Hesap ve dönüştürücü").to_string(), L::Hash),
        ActiveKind::Web { name, .. } => (name.clone(), L::Globe),
    }
}

/// Icon for a system action row.
pub(super) fn system_action_icon(action: SystemAction) -> L {
    match action {
        SystemAction::Lock => L::Lock,
        SystemAction::Sleep => L::Moon,
        SystemAction::Hibernate => L::Moon,
        SystemAction::SignOut => L::LogOut,
        SystemAction::Restart => L::RotateCw,
        SystemAction::Shutdown => L::Power,
        SystemAction::EmptyRecycleBin => L::Trash,
        SystemAction::ToggleDarkMode => L::SunMoon,
        SystemAction::RunDialog => L::Terminal,
        SystemAction::TaskManager => L::Activity,
        SystemAction::WindowsSettings => L::Settings,
    }
}

/// Localized label and short description for a system action row.
pub(super) fn system_action_text(action: SystemAction, is_dark: bool) -> (&'static str, &'static str) {
    match action {
        SystemAction::Lock => (t!("Kilitle"), t!("Oturumu kilitle")),
        SystemAction::Sleep => (t!("Uyku"), t!("Bilgisayarı uyku moduna al")),
        SystemAction::Hibernate => (t!("Hazırda beklet"), t!("Oturumu diske kaydedip kapat")),
        SystemAction::SignOut => (t!("Oturumu kapat"), t!("Geçerli kullanıcı oturumundan çık")),
        SystemAction::Restart => (t!("Yeniden başlat"), t!("Tüm uygulamaları kapatıp bilgisayarı yeniden başlat")),
        SystemAction::Shutdown => (t!("Bilgisayarı kapat"), t!("Tüm uygulamaları kapatıp bilgisayarı kapat")),
        SystemAction::EmptyRecycleBin => (t!("Geri Dönüşüm Kutusunu boşalt"), t!("Silinen dosyaları kalıcı olarak temizle")),
        SystemAction::ToggleDarkMode => {
            if is_dark {
                (t!("Açık moda geç"), t!("Windows açık temasına geç"))
            } else {
                (t!("Koyu moda geç"), t!("Windows koyu temasına geç"))
            }
        }
        SystemAction::RunDialog => (t!("Çalıştır"), t!("Çalıştır penceresini aç")),
        SystemAction::TaskManager => (t!("Görev Yöneticisi"), t!("Görev Yöneticisini aç")),
        SystemAction::WindowsSettings => (t!("Windows Ayarları"), t!("Windows Ayarlarını aç")),
    }
}

/// Runs the active extension provider for `active` (blocking: call off the UI thread).
pub(super) fn search_active(active: &ActiveAlias, exclude_hwnd: isize) -> Found {
    let items = match &active.kind {
        ActiveKind::Everything => search_everything(&active.rest),
        ActiveKind::Shell => search_shell(&active.rest),
        ActiveKind::Windows => search_windows(&active.rest, exclude_hwnd),
        ActiveKind::System => search_system(&active.rest),
        ActiveKind::Processes => search_processes(&active.rest),
        ActiveKind::Calculator => search_calculator(&active.rest),
        ActiveKind::Web { name, url } => search_web(name, url, &active.rest),
    };
    Found { items, index_building: false, index_off: false }
}

/// Builds browsable extension entries matching `query` when no alias is active yet.
pub(super) fn browsable_items(query: &str, aliases: &ExtensionAliases) -> Vec<Item> {
    cmdpal::match_browsable_extensions(query, aliases)
        .into_iter()
        .take(4)
        .map(|ext| {
            let (label, _) = chip_face(&ext.kind);
            let detail = match &ext.kind {
                ActiveKind::Everything => format!("{} · {}", t!("Everything ile dosya ara"), ext.alias),
                ActiveKind::Shell => format!("{} · {}", t!("Komut veya program çalıştır"), ext.alias),
                ActiveKind::Windows => format!("{} · {}", t!("Açık pencereler arasında geç"), ext.alias),
                ActiveKind::System => format!("{} · {}", t!("Güç ve sistem komutları"), ext.alias),
                ActiveKind::Processes => format!("{} · {}", t!("Çalışan bir işlemi sonlandır"), ext.alias),
                ActiveKind::Calculator => format!("{} · {}", t!("Matematik, birim ve taban dönüştürme"), ext.alias),
                ActiveKind::Web { .. } => format!("{} · {}", t!("Web araması takma adı"), ext.alias),
            };
            Item {
                target: Target::Extension { prefix: ext.prefix, label: label.clone() },
                title: label,
                detail,
                section: Section::Extensions,
                score: ext.score,
            }
        })
        .collect()
}

fn info_item(section: Section, title: impl Into<String>, detail: impl Into<String>) -> Item {
    let title = title.into();
    Item {
        target: Target::Info { message: title.clone() },
        title,
        detail: detail.into(),
        section,
        score: 0,
    }
}

fn search_everything(query: &str) -> Vec<Item> {
    #[cfg(windows)]
    {
        if query.trim().is_empty() {
            if !rf_win::everything::available() {
                return vec![info_item(
                    Section::Everything,
                    t!("Everything çalışmıyor"),
                    t!("Voidtools Everything 1.4 veya 1.5a'yı başlatıp tekrar deneyin."),
                )];
            }
            return vec![info_item(
                Section::Everything,
                t!("Everything ile ara"),
                t!("Örnek: *.pdf, ext:mp4, size:>10mb, folder:proje"),
            )];
        }
        match rf_win::everything::search_raw(query, 30) {
            Ok(hits) if hits.is_empty() => vec![info_item(Section::Everything, t!("Sonuç bulunamadı"), query)],
            Ok(hits) => hits
                .into_iter()
                .map(|hit| {
                    let parent = hit.path.parent().map(|p| p.display().to_string()).unwrap_or_default();
                    let detail = match hit.size {
                        Some(sz) if !hit.dir => format!("{} · {parent}", rf_core::format::size(sz)),
                        _ => parent,
                    };
                    Item {
                        title: file_name(&hit.path),
                        detail,
                        target: Target::Path { path: hit.path, dir: hit.dir },
                        section: Section::Everything,
                        score: 0,
                    }
                })
                .collect(),
            Err(_) => vec![info_item(
                Section::Everything,
                t!("Everything çalışmıyor"),
                t!("Voidtools Everything 1.4 veya 1.5a'yı başlatıp tekrar deneyin."),
            )],
        }
    }
    #[cfg(not(windows))]
    {
        let _ = query;
        vec![info_item(Section::Everything, "Everything", "Windows only")]
    }
}

fn search_shell(query: &str) -> Vec<Item> {
    let q = query.trim();
    let mut out = Vec::new();
    if !q.is_empty() {
        out.push(Item {
            target: Target::ShellCmd { command: q.to_string() },
            title: q.to_string(),
            detail: t!("Enter: çalıştır · Ctrl+Shift+Enter: yönetici").to_string(),
            section: Section::Shell,
            score: 1000,
        });
    }
    #[cfg(windows)]
    {
        let mru = rf_win::cmdpal::read_run_mru();
        let q_low = q.to_lowercase();
        for cmd in mru {
            if !q.is_empty() && (cmd.eq_ignore_ascii_case(q) || !cmd.to_lowercase().contains(&q_low)) {
                continue;
            }
            out.push(Item {
                target: Target::ShellCmd { command: cmd.clone() },
                title: cmd,
                detail: t!("Çalıştır geçmişi · Ctrl+Shift+Enter: yönetici").to_string(),
                section: Section::Shell,
                score: 500,
            });
            if out.len() >= 10 {
                break;
            }
        }
    }
    if out.is_empty() {
        out.push(info_item(
            Section::Shell,
            t!("Komut çalıştır"),
            t!("Bir program, komut veya yol yazın (ör. cmd, wt, services.msc, %temp%)"),
        ));
    }
    out
}

fn search_windows(query: &str, exclude_hwnd: isize) -> Vec<Item> {
    #[cfg(windows)]
    {
        let q = query.trim().to_lowercase();
        let words: Vec<&str> = q.split_whitespace().collect();
        let windows = rf_win::cmdpal::list_open_windows(exclude_hwnd);
        let mut items: Vec<Item> = windows
            .into_iter()
            .filter(|w| {
                if words.is_empty() {
                    return true;
                }
                let title_low = w.title.to_lowercase();
                let app_low = w.app.to_lowercase();
                words.iter().all(|word| title_low.contains(word) || app_low.contains(word))
            })
            .take(20)
            .map(|w| {
                let detail = match (w.app.is_empty(), w.minimized) {
                    (false, true) => format!("{} · {}", w.app, t!("Simge durumunda")),
                    (false, false) => w.app.clone(),
                    (true, true) => t!("Simge durumunda").to_string(),
                    (true, false) => format!("PID {}", w.pid),
                };
                Item {
                    title: w.title.clone(),
                    detail,
                    target: Target::Window { hwnd: w.hwnd, pid: w.pid, title: w.title, app: w.app, exe: w.exe },
                    section: Section::Windows,
                    score: 0,
                }
            })
            .collect();
        if items.is_empty() {
            items.push(info_item(Section::Windows, t!("Açık pencere bulunamadı"), query));
        }
        items
    }
    #[cfg(not(windows))]
    {
        let _ = (query, exclude_hwnd);
        Vec::new()
    }
}

fn search_system(query: &str) -> Vec<Item> {
    #[cfg(windows)]
    let (hibernate, is_dark) = (rf_win::cmdpal::hibernate_offered(), rf_win::cmdpal::is_dark_mode());
    #[cfg(not(windows))]
    let (hibernate, is_dark) = (false, true);

    let actions = cmdpal::filter_system_actions(query, hibernate);
    if actions.is_empty() {
        return vec![info_item(Section::System, t!("Sistem komutu bulunamadı"), query)];
    }
    actions
        .into_iter()
        .map(|action| {
            let (title, detail) = system_action_text(action, is_dark);
            Item {
                target: Target::SystemCmd { action },
                title: title.to_string(),
                detail: detail.to_string(),
                section: Section::System,
                score: 0,
            }
        })
        .collect()
}

fn search_processes(query: &str) -> Vec<Item> {
    #[cfg(windows)]
    {
        let q = query.trim().to_lowercase();
        let procs = rf_win::cmdpal::list_processes();
        let mut items: Vec<Item> = procs
            .into_iter()
            .filter(|p| {
                if q.is_empty() {
                    return true;
                }
                p.name.to_lowercase().contains(&q)
                    || p.pid.to_string().contains(&q)
                    || p.exe.as_ref().is_some_and(|e| e.to_string_lossy().to_lowercase().contains(&q))
            })
            .take(20)
            .map(|p| {
                let mut detail = format!("PID {} · {} MB", p.pid, p.memory_mb);
                if let Some(ref exe) = p.exe
                    && let Some(parent) = exe.parent()
                {
                    detail.push_str(" · ");
                    detail.push_str(&parent.display().to_string());
                }
                Item {
                    title: p.name.clone(),
                    detail,
                    target: Target::Process { pid: p.pid, name: p.name, exe: p.exe, memory_mb: p.memory_mb },
                    section: Section::Processes,
                    score: 0,
                }
            })
            .collect();
        if items.is_empty() {
            items.push(info_item(Section::Processes, t!("Eşleşen işlem bulunamadı"), query));
        }
        items
    }
    #[cfg(not(windows))]
    {
        let _ = query;
        Vec::new()
    }
}

fn search_calculator(query: &str) -> Vec<Item> {
    if query.trim().is_empty() {
        return vec![info_item(
            Section::Calc,
            t!("Hesap ve dönüştürücü"),
            t!("Örnek: sqrt(144), 100 km to mi, 32 f to c, 255 to hex, 20% of 250"),
        )];
    }
    let rates = cached_fx_rates();
    let results = cmdpal::eval_calc_ext_with(query, rates.as_ref(), chrono::Utc::now());
    if results.is_empty() {
        return vec![info_item(Section::Calc, t!("İfade çözümlenemedi"), query)];
    }
    results
        .into_iter()
        .map(|r| Item {
            title: r.value.clone(),
            detail: format!("{} · {}", r.label, t!("Panoya kopyala")),
            target: Target::Calc { result: r.value },
            section: Section::Calc,
            score: 0,
        })
        .collect()
}

// ---------------------------------------------------------------- Live FX Rates (Disk + Background Refresh)

#[derive(serde::Serialize, serde::Deserialize)]
struct FxCacheFile {
    fetched_at: u64,
    rates: HashMap<String, f64>,
}

const FX_TTL_SECS: u64 = 12 * 3600;

fn fx_cache_path() -> Option<PathBuf> {
    crate::settings::app_dir().map(|d| d.join("fx-rates.json"))
}

/// Returns cached USD-base currency rates immediately without blocking on network; spawns a single
/// background refresh when stale (>12 h).
fn cached_fx_rates() -> Option<HashMap<String, f64>> {
    static CACHE: OnceLock<Mutex<Option<(u64, HashMap<String, f64>)>>> = OnceLock::new();
    static FETCHING: AtomicBool = AtomicBool::new(false);
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let lock = CACHE.get_or_init(|| {
        let from_disk = fx_cache_path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice::<FxCacheFile>(&b).ok())
            .map(|c| (c.fetched_at, c.rates));
        Mutex::new(from_disk)
    });
    let (stale, existing) = {
        let g = lock.lock().unwrap_or_else(|e| e.into_inner());
        match g.as_ref() {
            Some((ts, rates)) => (now.saturating_sub(*ts) > FX_TTL_SECS, Some(rates.clone())),
            None => (true, None),
        }
    };
    if stale && FETCHING.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok() {
        std::thread::Builder::new()
            .name("rf-fx-refresh".into())
            .spawn(move || {
                let res = (|| -> Option<HashMap<String, f64>> {
                    let agent = ureq::Agent::config_builder()
                        .timeout_global(Some(Duration::from_secs(6)))
                        .build()
                        .new_agent();
                    let bytes = agent
                        .get("https://open.er-api.com/v6/latest/USD")
                        .call()
                        .ok()?
                        .body_mut()
                        .read_to_vec()
                        .ok()?;
                    let body: serde_json::Value = serde_json::from_slice(&bytes).ok()?;
                    let obj = body.get("rates")?.as_object()?;
                    let mut map = HashMap::with_capacity(obj.len());
                    for (k, v) in obj {
                        if let Some(f) = v.as_f64() && f.is_finite() && f > 0.0 {
                            map.insert(k.to_ascii_uppercase(), f);
                        }
                    }
                    (!map.is_empty()).then_some(map)
                })();
                if let Some(rates) = res {
                    let ts = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
                    if let Some(path) = fx_cache_path()
                        && let Ok(bytes) = serde_json::to_vec(&FxCacheFile { fetched_at: ts, rates: rates.clone() })
                    {
                        let tmp = path.with_extension("json.tmp");
                        if std::fs::write(&tmp, bytes).is_ok() {
                            let _ = std::fs::rename(&tmp, &path);
                        }
                    }
                    if let Some(c) = CACHE.get() {
                        *c.lock().unwrap_or_else(|e| e.into_inner()) = Some((ts, rates));
                    }
                }
                FETCHING.store(false, Ordering::Release);
            })
            .ok();
    }
    existing
}

// ---------------------------------------------------------------- Text Snippets Store

fn snippets_path() -> Option<PathBuf> {
    crate::settings::app_dir().map(|d| d.join("snippets.json"))
}

fn load_snippets() -> Vec<Snippet> {
    snippets_path()
        .and_then(|p| std::fs::read(p).ok())
        .and_then(|b| serde_json::from_slice::<Vec<Snippet>>(&b).ok())
        .unwrap_or_default()
}

fn save_snippets(list: &[Snippet]) {
    let Some(path) = snippets_path() else { return };
    if let Ok(bytes) = serde_json::to_vec_pretty(list) {
        let tmp = path.with_extension("json.tmp");
        if std::fs::write(&tmp, bytes).is_ok() {
            let _ = std::fs::rename(&tmp, &path);
        }
    }
}

/// Adds/updates (`body: Some`) or removes (`body: None`) a HyperSearch text snippet on disk.
pub(crate) fn apply_snippet_action(key: &str, body: Option<&str>) {
    static LOCK: Mutex<()> = Mutex::new(());
    let _g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut list = load_snippets();
    list.retain(|s| !s.key.eq_ignore_ascii_case(key));
    if let Some(b) = body {
        list.push(Snippet { key: key.to_string(), body: b.to_string() });
        list.sort_by(|a, b| a.key.to_lowercase().cmp(&b.key.to_lowercase()));
    }
    save_snippets(&list);
}

// ---------------------------------------------------------------- Inline Utilities (Timers, Snippets, Currency, TZ, Dev)

fn fmt_timer_span(secs: u64) -> String {
    let h = secs / 3600;
    let m = (secs % 3600) / 60;
    let s = secs % 60;
    match (h, m, s) {
        (0, 0, s) => format!("{s}s"),
        (0, m, 0) => format!("{m}m"),
        (0, m, s) => format!("{m}m {s}s"),
        (h, 0, 0) => format!("{h}h"),
        (h, m, 0) => format!("{h}h {m}m"),
        (h, m, s) => format!("{h}h {m}m {s}s"),
    }
}

/// Evaluates instant inline utilities (HyperIsland Timer/Pomodoro, Snippets, Currency, Timezone,
/// and Dev utils like `uuid`, `sha256`, `md5`, `b64`, `#hex`, `epoch`) without needing any prefix.
pub(super) fn inline_utility_items(query: &str) -> Vec<Item> {
    if let Some(spec) = cmdpal::parse_timer_command(query) {
        if spec.seconds == 0 {
            return vec![Item {
                title: t!("Zamanlayıcıyı durdur").to_string(),
                detail: t!("HyperIsland zamanlayıcısını durdur").to_string(),
                target: Target::Timer { secs: 0, label: String::new() },
                section: Section::Calc,
                score: 0,
            }];
        }
        return vec![Item {
            title: format!("{} · {}", spec.label, fmt_timer_span(spec.seconds)),
            detail: t!("HyperIsland zamanlayıcısını başlat").to_string(),
            target: Target::Timer { secs: spec.seconds, label: spec.label },
            section: Section::Calc,
            score: 0,
        }];
    }
    // Typing bare `timer`, `countdown`, or `zamanlayici` suggests ready-to-click HyperIsland presets.
    let q_low = query.trim().to_ascii_lowercase();
    if matches!(q_low.as_str(), "timer" | "countdown" | "zamanlayıcı" | "zamanlayici") {
        return vec![
            Item {
                title: "Timer · 5m".into(),
                detail: t!("HyperIsland zamanlayıcısını başlat").to_string(),
                target: Target::Timer { secs: 5 * 60, label: "Timer".into() },
                section: Section::Calc,
                score: 0,
            },
            Item {
                title: "Timer · 10m".into(),
                detail: t!("HyperIsland zamanlayıcısını başlat").to_string(),
                target: Target::Timer { secs: 10 * 60, label: "Timer".into() },
                section: Section::Calc,
                score: 0,
            },
            Item {
                title: "Pomodoro · 25m".into(),
                detail: t!("HyperIsland zamanlayıcısını başlat").to_string(),
                target: Target::Timer { secs: 25 * 60, label: "Pomodoro".into() },
                section: Section::Calc,
                score: 0,
            },
            Item {
                title: t!("Zamanlayıcıyı durdur").to_string(),
                detail: t!("HyperIsland zamanlayıcısını durdur").to_string(),
                target: Target::Timer { secs: 0, label: String::new() },
                section: Section::Calc,
                score: 0,
            },
        ];
    }

    if let Some(scmd) = cmdpal::parse_snippet_command(query) {
        match scmd {
            SnippetCommand::Add { key, body } => {
                return vec![Item {
                    title: format!("{}: ;{key}", t!("Kısaltma ekle")),
                    detail: body.clone(),
                    target: Target::SnippetAction { key, body: Some(body) },
                    section: Section::Calc,
                    score: 0,
                }];
            }
            SnippetCommand::Delete { key } => {
                return vec![Item {
                    title: format!("{}: ;{key}", t!("Kısaltmayı sil")),
                    detail: t!("Metin kısaltması").to_string(),
                    target: Target::SnippetAction { key, body: None },
                    section: Section::Calc,
                    score: 0,
                }];
            }
            SnippetCommand::Search(filter) => {
                let f = filter.to_lowercase();
                let mut rows: Vec<Item> = load_snippets()
                    .into_iter()
                    .filter(|s| f.is_empty() || s.key.to_lowercase().contains(&f) || s.body.to_lowercase().contains(&f))
                    .take(12)
                    .map(|s| Item {
                        title: s.body.clone(),
                        detail: format!(";{} · {}", s.key, t!("Panoya kopyala")),
                        target: Target::Calc { result: s.body },
                        section: Section::Calc,
                        score: 0,
                    })
                    .collect();
                if rows.is_empty() {
                    rows.push(info_item(
                        Section::Calc,
                        t!("Metin kısaltması"),
                        t!("Kısaltma bulunamadı — snip add <ad> <metin> ile ekleyin"),
                    ));
                }
                return rows;
            }
        }
    }

    let rates = cached_fx_rates();
    let results = cmdpal::eval_inline_util(query, rates.as_ref(), chrono::Utc::now());
    results
        .into_iter()
        .map(|r| Item {
            title: r.value.clone(),
            detail: format!("{} · {}", r.label, t!("Panoya kopyala")),
            target: Target::Calc { result: r.value },
            section: Section::Calc,
            score: 0,
        })
        .collect()
}

fn search_web(name: &str, url_template: &str, query: &str) -> Vec<Item> {
    let q = query.trim();
    if q.is_empty() {
        return vec![info_item(Section::Web, format!("{name} — {}", t!("Webde ara")), url_template)];
    }
    let url = cmdpal::format_web_alias_url(url_template, q);
    vec![Item {
        title: format!("{name}: {q}"),
        detail: url.clone(),
        target: Target::Url { url },
        section: Section::Web,
        score: 0,
    }]
}

/// Inline smart suggestions for open windows and system commands when typing a plain query
/// without memorized prefixes (`< ` or `sys `). Fast & strictly bounded so it never clutters results.
pub(super) fn inline_smart_suggestions(query: &str, exclude_hwnd: isize) -> Vec<Item> {
    let q = query.trim();
    if q.chars().count() < 2 {
        return Vec::new();
    }
    let mut out = Vec::new();

    // 1. Matching open desktop windows (up to 3, exact/prefix/fuzzy via quick_search::score_with)
    #[cfg(windows)]
    {
        let qf = super::fold(q);
        let mut wins: Vec<(i32, Item)> = rf_win::cmdpal::list_open_windows(exclude_hwnd)
            .into_iter()
            .filter_map(|w| {
                let s_title = super::score_with(&w.title, &qf, true);
                let s_app = if w.app.is_empty() { None } else { super::score_with(&w.app, &qf, true).map(|s| s - 40) };
                let s = s_title.max(s_app)?;
                // Only surface strong window matches inline so noisy partial matches stay in `< ` mode.
                if s < 350 {
                    return None;
                }
                let detail = match (w.app.is_empty(), w.minimized) {
                    (false, true) => format!("{} · {} · {}", t!("Açık pencere"), w.app, t!("Simge durumunda")),
                    (false, false) => format!("{} · {}", t!("Açık pencere"), w.app),
                    (true, true) => format!("{} · {}", t!("Açık pencere"), t!("Simge durumunda")),
                    (true, false) => t!("Açık pencere").to_string(),
                };
                Some((
                    s,
                    Item {
                        title: w.title.clone(),
                        detail,
                        target: Target::Window { hwnd: w.hwnd, pid: w.pid, title: w.title, app: w.app, exe: w.exe },
                        section: Section::Windows,
                        score: s,
                    },
                ))
            })
            .collect();
        wins.sort_by_key(|(s, _)| std::cmp::Reverse(*s));
        out.extend(wins.into_iter().take(3).map(|(_, it)| it));
    }
    #[cfg(not(windows))]
    let _ = exclude_hwnd;

    // 2. Direct system/power commands when query is >= 3 chars (e.g. `lock`, `sleep`, `dark mode`, `restart`, `empty recycle`)
    if q.chars().count() >= 3 {
        #[cfg(windows)]
        let (hibernate, is_dark) = (rf_win::cmdpal::hibernate_offered(), rf_win::cmdpal::is_dark_mode());
        #[cfg(not(windows))]
        let (hibernate, is_dark) = (false, true);

        let q_low = q.to_lowercase();
        let actions = cmdpal::filter_system_actions(&q_low, hibernate);
        for action in actions.into_iter().take(2) {
            // Only surface system commands inline when query matches a keyword prefix or exact keyword.
            if !action.keywords().iter().any(|k| *k == q_low || k.starts_with(&q_low)) {
                continue;
            }
            let (title, detail) = system_action_text(action, is_dark);
            out.push(Item {
                target: Target::SystemCmd { action },
                title: title.to_string(),
                detail: detail.to_string(),
                section: Section::System,
                score: 750,
            });
        }
    }

    out
}

/// Optional Everything fallback when RustyFiles' own file index finds too few hits (e.g. unindexed drive or typo fallback).
#[cfg(windows)]
pub(super) fn everything_fallback_paths(query: &str, max: usize) -> Vec<(PathBuf, bool)> {
    if !rf_win::everything::available() {
        return Vec::new();
    }
    rf_win::everything::search_raw(query, max)
        .unwrap_or_default()
        .into_iter()
        .map(|h| (h.path, h.dir))
        .collect()
}

/// Runs a Shell command target off the UI thread (normal or elevated) and records it in RunMRU.
#[cfg(windows)]
pub(super) fn run_shell_command(command: String, as_admin: bool, cx: &mut gpui::App) {
    let shell_mode = crate::shell::live::current() == Some(rf_win::shellhost::ShellMode::Shell);
    cx.spawn(async move |cx| {
        let cmd = command.clone();
        let outcome = cx
            .background_executor()
            .spawn(async move {
                let out = rf_win::cmdpal::execute_shell_command(&cmd, as_admin);
                match out {
                    rf_win::cmdpal::ShellOutcome::OpenFolder(ref dir) => {
                        let use_rf = shell_mode || rf_win::default_fm::is_enabled(rf_win::default_fm::CLASSES);
                        if use_rf {
                            rf_win::cmdpal::record_run_mru(&cmd);
                            rf_win::cmdpal::ShellOutcome::OpenFolder(dir.clone())
                        } else {
                            let shell_out = rf_win::cmdpal::open_folder_via_shell(dir);
                            if matches!(shell_out, rf_win::cmdpal::ShellOutcome::Launched | rf_win::cmdpal::ShellOutcome::Pending) {
                                rf_win::cmdpal::record_run_mru(&cmd);
                            }
                            shell_out
                        }
                    }
                    rf_win::cmdpal::ShellOutcome::Launched | rf_win::cmdpal::ShellOutcome::Pending => {
                        rf_win::cmdpal::record_run_mru(&cmd);
                        out
                    }
                    other => other,
                }
            })
            .await;
        if let rf_win::cmdpal::ShellOutcome::OpenFolder(dir) = outcome {
            let path_str = dir.to_string_lossy().into_owned();
            let _ = cx.update(|cx| crate::workspace::route_ipc_shown(path_str, cx));
        } else if let rf_win::cmdpal::ShellOutcome::Failed(msg) = outcome {
            log::warn!("quick search shell command '{command}' failed: {msg}");
        }
    })
    .detach();
}

#[cfg(not(windows))]
pub(super) fn run_shell_command(_command: String, _as_admin: bool, _cx: &mut gpui::App) {}

/// Executes a SystemCmd target (handling RunDialog and TaskManager inside `rf-app`).
pub(super) fn run_system_action(action: SystemAction, cx: &mut gpui::App) {
    match action {
        #[cfg(windows)]
        SystemAction::RunDialog => {
            if cx.try_global::<crate::settings::Settings>().is_some_and(|s| s.shell_run_dialog) {
                cx.defer(crate::run_dialog::open);
            } else {
                std::thread::spawn(|| {
                    let _ = rf_win::shell::open_run_dialog();
                });
            }
        }
        #[cfg(not(windows))]
        SystemAction::RunDialog => {}
        SystemAction::TaskManager => {
            crate::dock::actions::open_task_manager();
        }
        #[cfg(windows)]
        other => {
            std::thread::spawn(move || {
                if let Err(e) = rf_win::cmdpal::execute_system_action(other) {
                    log::warn!("quick search system action {other:?}: {e}");
                }
            });
        }
        #[cfg(not(windows))]
        _ => {}
    }
}

/// Optional exe path used to load an icon for Window Walker or Process Killer rows.
pub(super) fn target_exe(target: &Target) -> Option<&PathBuf> {
    match target {
        Target::Window { exe, .. } | Target::Process { exe, .. } => exe.as_ref(),
        _ => None,
    }
}
