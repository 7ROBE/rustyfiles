//! Pure core for HyperSearch's PowerToys Command Palette-style extensions and customizable
//! aliases: prefix routing, browsable extension matching, system command filtering, web alias
//! URL formatting, and an extended calculator / unit converter / number-base converter.
//!
//! Nothing here touches Win32, the registry, or disk.

use std::collections::HashMap;
use chrono::{DateTime, FixedOffset, Timelike, Utc};
use serde::{Deserialize, Serialize};

/// One user-editable web search alias (e.g. `gh` -> `https://github.com/search?q={q}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebAlias {
    pub alias: String,
    pub name: String,
    pub url: String,
}

/// Customizable prefix aliases for HyperSearch extensions.
/// Leaving an alias empty disables its direct prefix trigger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ExtensionAliases {
    pub everything: String,
    pub shell: String,
    pub windows: String,
    pub system: String,
    pub processes: String,
    pub calc: String,
    pub web: Vec<WebAlias>,
}

impl Default for ExtensionAliases {
    fn default() -> Self {
        Self {
            everything: "ev".into(),
            shell: ">".into(),
            windows: "<".into(),
            system: "sys".into(),
            processes: "kill".into(),
            calc: "=".into(),
            web: default_web_aliases(),
        }
    }
}

/// Default web search aliases shipped out of the box.
pub fn default_web_aliases() -> Vec<WebAlias> {
    vec![
        WebAlias { alias: "g".into(), name: "Google".into(), url: "https://www.google.com/search?q={q}".into() },
        WebAlias { alias: "yt".into(), name: "YouTube".into(), url: "https://www.youtube.com/results?search_query={q}".into() },
        WebAlias { alias: "gh".into(), name: "GitHub".into(), url: "https://github.com/search?q={q}".into() },
        WebAlias { alias: "w".into(), name: "Wikipedia".into(), url: "https://en.wikipedia.org/wiki/Special:Search?search={q}".into() },
    ]
}

/// Which extension is currently active for the query in HyperSearch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActiveKind {
    Everything,
    Shell,
    Windows,
    System,
    Processes,
    Calculator,
    Web { name: String, url: String },
}

/// Matched prefix alias and the remaining query text after it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveAlias {
    pub kind: ActiveKind,
    pub alias: String,
    pub rest: String,
}

/// True when `alias` is composed purely of non-alphanumeric symbols (like `>`, `<`, `=`, `!`, `?`),
/// which activate immediately without requiring a trailing space (`>cmd` and `> cmd` both work).
pub fn is_symbol_alias(alias: &str) -> bool {
    !alias.is_empty() && !alias.chars().any(char::is_alphanumeric)
}

/// Canonical prefix string inserted into the search box when choosing a browsable extension.
pub fn prefix_for(alias: &str) -> String {
    let a = alias.trim();
    if a.is_empty() { String::new() } else { format!("{a} ") }
}

/// Matches a configured alias at the start of `query`.
/// Symbol aliases (`>`, `<`, `=`) match immediately with optional following whitespace.
/// Word aliases (`ev`, `sys`, `kill`, `g`, `gh`) match case-insensitively when followed by whitespace.
/// When multiple aliases could match, the longest alias wins.
pub fn match_alias(query: &str, aliases: &ExtensionAliases) -> Option<ActiveAlias> {
    let trimmed = query.trim_start();
    if trimmed.is_empty() {
        return None;
    }

    let mut candidates: Vec<(&str, ActiveKind)> = Vec::with_capacity(6 + aliases.web.len());
    for (alias, kind) in [
        (aliases.everything.as_str(), ActiveKind::Everything),
        (aliases.shell.as_str(), ActiveKind::Shell),
        (aliases.windows.as_str(), ActiveKind::Windows),
        (aliases.system.as_str(), ActiveKind::System),
        (aliases.processes.as_str(), ActiveKind::Processes),
        (aliases.calc.as_str(), ActiveKind::Calculator),
    ] {
        let a = alias.trim();
        if !a.is_empty() {
            candidates.push((a, kind));
        }
    }
    for w in &aliases.web {
        let a = w.alias.trim();
        if !a.is_empty() && !w.url.trim().is_empty() {
            candidates.push((a, ActiveKind::Web { name: w.name.clone(), url: w.url.clone() }));
        }
    }

    // Longest alias first so e.g. `gh` wins over `g` or `>>` over `>`.
    candidates.sort_by(|a, b| b.0.len().cmp(&a.0.len()));

    for (alias, kind) in candidates {
        if is_symbol_alias(alias) {
            if let Some(rest) = trimmed.strip_prefix(alias) {
                // Avoid hijacking `==` or `>=` if a user typed a comparison unless `alias` itself matched.
                return Some(ActiveAlias {
                    kind,
                    alias: alias.to_string(),
                    rest: rest.trim_start().to_string(),
                });
            }
        } else {
            let Some(head) = trimmed.get(..alias.len()) else { continue };
            if head.eq_ignore_ascii_case(alias) {
                let after = &trimmed[alias.len()..];
                if let Some(first) = after.chars().next()
                    && first.is_whitespace()
                {
                    return Some(ActiveAlias {
                        kind,
                        alias: alias.to_string(),
                        rest: after.trim_start().to_string(),
                    });
                }
            }
        }
    }
    None
}

/// A browsable top-level extension entry offered when the user searches by extension name
/// (e.g. typing `everything`, `windows`, `kill`, `github`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowsableExtension {
    pub kind: ActiveKind,
    pub alias: String,
    pub prefix: String,
    pub title: String,
    pub score: i32,
}

/// Finds extensions whose name, alias, or keywords match `query` (case-insensitive).
pub fn match_browsable_extensions(query: &str, aliases: &ExtensionAliases) -> Vec<BrowsableExtension> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }

    let mut out = Vec::new();
    let score_entry = |alias: &str, title: &str, keywords: &[&str]| -> Option<i32> {
        let a = alias.trim().to_lowercase();
        let t = title.to_lowercase();
        if !a.is_empty() && a == q {
            return Some(960);
        }
        if t.starts_with(&q) {
            return Some(900);
        }
        if keywords.iter().any(|k| k.starts_with(&q)) {
            return Some(840);
        }
        if t.contains(&q) || keywords.iter().any(|k| k.contains(&q)) {
            return Some(760);
        }
        None
    };

    let builtins: [(&str, ActiveKind, &str, &[&str]); 6] = [
        (&aliases.everything, ActiveKind::Everything, "Everything", &["everything", "ev", "voidtools", "search files", "dosya ara"]),
        (&aliases.shell, ActiveKind::Shell, "Shell / Run", &["shell", "run", "command", "terminal", "cmd", "çalıştır", "komut"]),
        (&aliases.windows, ActiveKind::Windows, "Window Walker", &["window", "windows", "walker", "switch", "pencere", "açık pencereler"]),
        (&aliases.system, ActiveKind::System, "System Commands", &["system", "power", "lock", "sleep", "shutdown", "restart", "sistem", "güç"]),
        (&aliases.processes, ActiveKind::Processes, "Kill Process", &["kill", "process", "task", "terminate", "end", "işlem", "sonlandır"]),
        (&aliases.calc, ActiveKind::Calculator, "Calculator & Converter", &["calculator", "calc", "convert", "unit", "hex", "binary", "hesap", "dönüştür"]),
    ];

    for (alias, kind, title, keywords) in builtins {
        let a = alias.trim();
        if a.is_empty() {
            continue;
        }
        if let Some(score) = score_entry(a, title, keywords) {
            out.push(BrowsableExtension {
                kind,
                alias: a.to_string(),
                prefix: prefix_for(a),
                title: title.to_string(),
                score,
            });
        }
    }

    for w in &aliases.web {
        let a = w.alias.trim();
        if a.is_empty() || w.url.trim().is_empty() {
            continue;
        }
        let name = if w.name.trim().is_empty() { a } else { w.name.trim() };
        if let Some(score) = score_entry(a, name, &["web", "search"]) {
            out.push(BrowsableExtension {
                kind: ActiveKind::Web { name: name.to_string(), url: w.url.clone() },
                alias: a.to_string(),
                prefix: prefix_for(a),
                title: name.to_string(),
                score,
            });
        }
    }

    out.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| a.title.cmp(&b.title)));
    out
}

/// Formats a web search alias URL by replacing `{q}` (or `%s`) with percent-encoded `query`.
pub fn format_web_alias_url(template: &str, query: &str) -> String {
    let encoded: String = query
        .trim()
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
            b' ' => "+".to_string(),
            _ => format!("%{b:02X}"),
        })
        .collect();
    if template.contains("{q}") {
        template.replace("{q}", &encoded)
    } else if template.contains("%s") {
        template.replace("%s", &encoded)
    } else {
        format!("{template}{encoded}")
    }
}

// ---------------------------------------------------------------- System Commands

/// Built-in PowerToys Command Palette system actions (`sys `).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemAction {
    Lock,
    Sleep,
    Hibernate,
    SignOut,
    Restart,
    Shutdown,
    EmptyRecycleBin,
    ToggleDarkMode,
    RunDialog,
    TaskManager,
    WindowsSettings,
}

impl SystemAction {
    pub const ALL: [SystemAction; 11] = [
        SystemAction::Lock,
        SystemAction::Sleep,
        SystemAction::Hibernate,
        SystemAction::SignOut,
        SystemAction::Restart,
        SystemAction::Shutdown,
        SystemAction::EmptyRecycleBin,
        SystemAction::ToggleDarkMode,
        SystemAction::RunDialog,
        SystemAction::TaskManager,
        SystemAction::WindowsSettings,
    ];

    /// Search keywords in both English and Turkish so `sys lock`, `sys kilitle`, `sys dark`,
    /// `sys recycle`, etc. all match seamlessly.
    pub fn keywords(self) -> &'static [&'static str] {
        match self {
            SystemAction::Lock => &["lock", "kilitle", "screen", "ekran"],
            SystemAction::Sleep => &["sleep", "uyku", "suspend", "standby"],
            SystemAction::Hibernate => &["hibernate", "hazırda beklet", "hazirda"],
            SystemAction::SignOut => &["sign out", "signout", "logout", "log off", "oturumu kapat"],
            SystemAction::Restart => &["restart", "reboot", "yeniden başlat", "yeniden baslat"],
            SystemAction::Shutdown => &["shut down", "shutdown", "power off", "bilgisayarı kapat", "kapat"],
            SystemAction::EmptyRecycleBin => &["empty recycle bin", "recycle bin", "trash", "geri dönüşüm", "çöp", "boşalt"],
            SystemAction::ToggleDarkMode => &["dark mode", "light mode", "theme", "koyu mod", "açık mod", "tema"],
            SystemAction::RunDialog => &["run", "çalıştır", "calistir", "win+r"],
            SystemAction::TaskManager => &["task manager", "taskmgr", "görev yöneticisi", "gorev"],
            SystemAction::WindowsSettings => &["windows settings", "settings", "ayarlar", "ms-settings"],
        }
    }
}

/// Filters system actions for `query`, omitting Hibernate when the PC does not offer it.
pub fn filter_system_actions(query: &str, hibernate_offered: bool) -> Vec<SystemAction> {
    let q = query.trim().to_lowercase();
    let mut scored: Vec<(i32, SystemAction)> = SystemAction::ALL
        .into_iter()
        .filter(|a| hibernate_offered || *a != SystemAction::Hibernate)
        .filter_map(|action| {
            if q.is_empty() {
                return Some((100, action));
            }
            let kws = action.keywords();
            if kws.iter().any(|k| *k == q) {
                Some((1000, action))
            } else if kws.iter().any(|k| k.starts_with(&q)) {
                Some((800, action))
            } else if kws.iter().any(|k| k.contains(&q)) {
                Some((600, action))
            } else {
                None
            }
        })
        .collect();
    scored.sort_by(|a, b| b.0.cmp(&a.0));
    scored.into_iter().map(|(_, a)| a).collect()
}

// ---------------------------------------------------------------- Extended Calculator, Unit & Base Converter

/// One answer row produced by the extended calculator (`= `).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalcResult {
    /// Text copied to clipboard when selected.
    pub value: String,
    /// Secondary label describing what this row represents (e.g. `"Hexadecimal"`, `"100 km -> mi"`).
    pub label: String,
}

/// Evaluates an extended calculator expression, currency conversion (`250 SAR to USD`),
/// timezone conversion (`3pm EST to Riyadh`), dev utilities (`uuid`, `b64`, `sha256`, `md5`,
/// `#3b82f6`, `epoch`), unit conversion (`100 km to mi`), or number base conversion (`255 to hex`).
pub fn eval_calc_ext(raw: &str) -> Vec<CalcResult> {
    eval_calc_ext_with(raw, None, Utc::now())
}

/// Same as [`eval_calc_ext`] with optional live USD-base currency rates and explicit UTC clock (for tests).
pub fn eval_calc_ext_with(raw: &str, custom_rates: Option<&HashMap<String, f64>>, now_utc: DateTime<Utc>) -> Vec<CalcResult> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 240 {
        return Vec::new();
    }

    // 0. Dev utilities & color / timestamp / hash / base64 / uuid
    let dev = eval_dev_util(trimmed, now_utc);
    if !dev.is_empty() {
        return dev;
    }

    // 0.5. Timezone conversion (`3pm EST to Riyadh`, `now in Tokyo`, `14:30 UTC in London`)
    let tz = eval_timezone(trimmed, now_utc);
    if !tz.is_empty() {
        return tz;
    }

    // 1. Explicit base, currency, or unit conversion: `<expr> to <target>` or `<expr> in <target>`
    if let Some(results) = try_conversion(trimmed, custom_rates) {
        return results;
    }

    // 2. Percentage phrase: `<p>% of <n>`
    if let Some(val) = try_percent_of(trimmed) {
        if let Some(s) = format_num(val) {
            return vec![CalcResult { value: s, label: trimmed.to_string() }];
        }
    }

    // 3. Mathematical expression (supporting functions, constants, ^, %, !, 0x/0b/0o literals)
    let Some(val) = eval_math(trimmed) else {
        return Vec::new();
    };
    let Some(primary) = format_num(val) else {
        return Vec::new();
    };

    let mut out = vec![CalcResult { value: primary.clone(), label: trimmed.to_string() }];

    // Offer alternate radix representations for non-negative exact integers (up to 48-bit).
    let is_radix_input = trimmed.contains("0x") || trimmed.contains("0X") || trimmed.contains("0b") || trimmed.contains("0B") || trimmed.contains("0o") || trimmed.contains("0O");
    if val >= 0.0 && val.fract() == 0.0 && val <= (1u64 << 48) as f64 {
        let n = val as u64;
        if is_radix_input || n > 9 {
            out.push(CalcResult { value: format!("0x{n:X}"), label: "Hex".into() });
            if n <= u32::MAX as u64 {
                out.push(CalcResult { value: format!("0b{n:b}"), label: "Binary".into() });
            }
            out.push(CalcResult { value: format!("0o{n:o}"), label: "Octal".into() });
        }
    }
    out
}

/// Evaluates instant inline utilities for HyperSearch without requiring the `=` prefix:
/// currency (`250 SAR to USD`, plus smart live partial suggestions like `250 Sa` -> SAR -> USD/EUR/GBP),
/// units (`100 km to mi`, plus instant unit conversion suggestions like `100 km` or `72 f`),
/// timezone (`3pm EST in Riyadh`, `now in tokyo`, plus partial city matches like `time riy`),
/// percent (`15% of 250`), and dev utils (`uuid`, `sha256 ...`, `md5 ...`, `b64 ...`, `#3b82f6`, `rgb(1,2,3)`, `epoch`, `ts 1700000000`).
pub fn eval_inline_util(raw: &str, custom_rates: Option<&HashMap<String, f64>>, now_utc: DateTime<Utc>) -> Vec<CalcResult> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 240 {
        return Vec::new();
    }
    let dev = eval_dev_util(trimmed, now_utc);
    if !dev.is_empty() {
        return dev;
    }
    let tz = eval_timezone(trimmed, now_utc);
    if !tz.is_empty() {
        return tz;
    }
    if let Some(val) = try_percent_of(trimmed)
        && let Some(s) = format_num(val)
    {
        return vec![CalcResult { value: s, label: trimmed.to_string() }];
    }
    if let Some(conv) = try_conversion(trimmed, custom_rates) {
        return conv;
    }
    if let Some(conv) = try_currency_conversion(trimmed, custom_rates) {
        return conv;
    }
    // Smart live partial suggestions while typing (e.g. `250 Sa`, `250 SAR`, `250 SAR to eu`, `100 km`, `72 F`, `time riy`).
    let smart = suggest_inline_conversions(trimmed, custom_rates, now_utc);
    if !smart.is_empty() {
        return smart;
    }
    Vec::new()
}

fn try_percent_of(s: &str) -> Option<f64> {
    let low = s.to_ascii_lowercase();
    let (left, right) = low.split_once("% of ")?;
    let pct = eval_math(left.trim())?;
    let base = eval_math(right.trim())?;
    Some(base * pct / 100.0)
}

fn try_conversion(s: &str, custom_rates: Option<&HashMap<String, f64>>) -> Option<Vec<CalcResult>> {
    // Split on the LAST ` to ` or ` in ` (case-insensitive).
    let low = s.to_ascii_lowercase();
    let sep = low
        .rfind(" to ")
        .map(|i| (i, 4usize))
        .or_else(|| low.rfind(" in ").map(|i| (i, 4usize)))?;
    let lhs = s[..sep.0].trim();
    let rhs = s[sep.0 + sep.1..].trim();
    if lhs.is_empty() || rhs.is_empty() {
        return None;
    }

    // A) Number base target (`255 to hex`, `0xff to bin`, `0b1010 to dec`, `755 to oct`)
    let rhs_low = rhs.to_ascii_lowercase();
    if matches!(rhs_low.as_str(), "hex" | "hexadecimal" | "bin" | "binary" | "oct" | "octal" | "dec" | "decimal") {
        let v = eval_math(lhs)?;
        if v.is_finite() && v.fract() == 0.0 && v >= 0.0 && v <= (1u64 << 52) as f64 {
            let n = v as u64;
            let (formatted, label) = match rhs_low.as_str() {
                "hex" | "hexadecimal" => (format!("0x{n:X}"), "Hex"),
                "bin" | "binary" => (format!("0b{n:b}"), "Binary"),
                "oct" | "octal" => (format!("0o{n:o}"), "Octal"),
                _ => (n.to_string(), "Decimal"),
            };
            return Some(vec![CalcResult { value: formatted, label: format!("{lhs} -> {label}") }]);
        }
    }

    // B) Currency conversion (`250 SAR to USD`, `$49.99 in EUR`, `100 eur to try`)
    if let Some(res) = try_currency_pair(lhs, rhs, custom_rates) {
        return Some(res);
    }

    // C) Unit conversion: split `lhs` into numeric expression + source unit (`100 km`, `(5+5) mb`, `32f`, `-40 c`)
    let (num_str, from_unit) = split_number_and_unit(lhs)?;
    let amount = eval_math(num_str)?;
    let (converted, to_canon) = convert_unit(amount, from_unit, rhs)?;
    let formatted = format_num(converted)?;
    Some(vec![CalcResult {
        value: format!("{formatted} {to_canon}"),
        label: format!("{lhs} -> {to_canon}"),
    }])
}

// ---------------------------------------------------------------- Currency Conversion

/// Baseline approximate exchange rates per 1 USD (used offline or before live rates refresh).
fn baseline_usd_rate(code: &str) -> Option<f64> {
    Some(match code {
        "USD" => 1.0,
        "EUR" => 0.92,
        "GBP" => 0.79,
        "SAR" => 3.75,
        "AED" => 3.6725,
        "QAR" => 3.64,
        "KWD" => 0.307,
        "BHD" => 0.376,
        "OMR" => 0.385,
        "JOD" => 0.709,
        "EGP" => 49.5,
        "TRY" => 35.5,
        "JPY" => 154.0,
        "CNY" => 7.25,
        "KRW" => 1430.0,
        "INR" => 85.0,
        "PKR" => 278.0,
        "CAD" => 1.41,
        "AUD" => 1.56,
        "NZD" => 1.71,
        "CHF" => 0.88,
        "SEK" => 10.9,
        "NOK" => 11.1,
        "DKK" => 6.86,
        "PLN" => 4.05,
        "BRL" => 6.0,
        "MXN" => 20.2,
        "RUB" => 99.0,
        "SGD" => 1.34,
        "HKD" => 7.78,
        "MYR" => 4.45,
        "IDR" => 16000.0,
        "ZAR" => 18.2,
        _ => return None,
    })
}

fn currency_code(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "$" | "usd" | "dollar" | "dollars" => Some("USD"),
        "€" | "eur" | "euro" | "euros" => Some("EUR"),
        "£" | "gbp" | "pound" | "pounds" | "sterling" => Some("GBP"),
        "sar" | "riyal" | "riyals" | "sr" => Some("SAR"),
        "aed" | "dirham" | "dirhams" => Some("AED"),
        "qar" => Some("QAR"),
        "kwd" | "dinar" => Some("KWD"),
        "bhd" => Some("BHD"),
        "omr" => Some("OMR"),
        "jod" => Some("JOD"),
        "egp" => Some("EGP"),
        "₺" | "try" | "tl" | "lira" => Some("TRY"),
        "¥" | "jpy" | "yen" => Some("JPY"),
        "cny" | "rmb" | "yuan" => Some("CNY"),
        "₩" | "krw" | "won" => Some("KRW"),
        "₹" | "inr" | "rupee" | "rupees" => Some("INR"),
        "pkr" => Some("PKR"),
        "cad" => Some("CAD"),
        "aud" => Some("AUD"),
        "nzd" => Some("NZD"),
        "chf" | "franc" => Some("CHF"),
        "sek" => Some("SEK"),
        "nok" => Some("NOK"),
        "dkk" => Some("DKK"),
        "pln" => Some("PLN"),
        "brl" => Some("BRL"),
        "mxn" => Some("MXN"),
        "rub" => Some("RUB"),
        "sgd" => Some("SGD"),
        "hkd" => Some("HKD"),
        "myr" => Some("MYR"),
        "idr" => Some("IDR"),
        "zar" => Some("ZAR"),
        _ => None,
    }
}

fn rate_for(code: &str, custom: Option<&HashMap<String, f64>>) -> Option<(f64, bool)> {
    if let Some(map) = custom
        && let Some(&r) = map.get(code)
        && r.is_finite()
        && r > 0.0
    {
        return Some((r, true));
    }
    baseline_usd_rate(code).map(|r| (r, false))
}

fn split_currency_lhs(lhs: &str) -> Option<(f64, &'static str)> {
    let t = lhs.trim();
    // Prefix currency symbol: `$250`, `€99.5`, `£40`, `₺1000`, `¥5000`, `₹500`
    for sym in ["$", "€", "£", "₺", "¥", "₩", "₹"] {
        if let Some(rest) = t.strip_prefix(sym) {
            let code = currency_code(sym)?;
            let amt = eval_math(rest.trim())?;
            return Some((amt, code));
        }
    }
    let (num_str, unit_str) = split_number_and_unit(t)?;
    let code = currency_code(unit_str)?;
    let amt = eval_math(num_str)?;
    Some((amt, code))
}

fn format_currency_row(amount: f64, from_code: &str, to_code: &str, custom: Option<&HashMap<String, f64>>) -> Option<CalcResult> {
    let (from_r, from_live) = rate_for(from_code, custom)?;
    let (to_r, to_live) = rate_for(to_code, custom)?;
    let result = amount * (to_r / from_r);
    if !result.is_finite() {
        return None;
    }
    let decimals = if matches!(to_code, "JPY" | "KRW" | "IDR") { 0 } else if matches!(to_code, "KWD" | "BHD" | "OMR" | "JOD") { 3 } else { 2 };
    let val_str = format!("{result:.decimals$} {to_code}");
    let tag = if from_live && to_live { "live" } else { "offline est." };
    let amt_fmt = format_num(amount).unwrap_or_else(|| format!("{amount:.2}"));
    Some(CalcResult {
        value: val_str,
        label: format!("{amt_fmt} {from_code} -> {to_code} ({tag})"),
    })
}

fn try_currency_pair(lhs: &str, rhs: &str, custom: Option<&HashMap<String, f64>>) -> Option<Vec<CalcResult>> {
    let (amount, from_code) = split_currency_lhs(lhs)?;
    let to_code = currency_code(rhs)?;
    Some(vec![format_currency_row(amount, from_code, to_code, custom)?])
}

/// All supported ISO currency codes for prefix matching during live partial typing (`250 Sa` -> `SAR`).
const ALL_CURRENCY_CODES: &[&str] = &[
    "USD", "EUR", "GBP", "SAR", "AED", "QAR", "KWD", "BHD", "OMR", "JOD", "EGP", "TRY", "JPY",
    "CNY", "KRW", "INR", "PKR", "CAD", "AUD", "NZD", "CHF", "SEK", "NOK", "DKK", "PLN", "BRL",
    "MXN", "RUB", "SGD", "HKD", "MYR", "IDR", "ZAR",
];

fn match_currency_prefix(raw: &str) -> Option<&'static str> {
    if let Some(exact) = currency_code(raw) {
        return Some(exact);
    }
    let low = raw.trim().to_ascii_lowercase();
    if low.len() < 2 {
        return None;
    }
    // Check common aliases first (`riyal` -> SAR, `dirham` -> AED, `dollar` -> USD, `euro` -> EUR, `pound` -> GBP, `lira` -> TRY).
    for (alias, code) in [
        ("saudi", "SAR"),
        ("riyal", "SAR"),
        ("dirham", "AED"),
        ("dollar", "USD"),
        ("euro", "EUR"),
        ("pound", "GBP"),
        ("sterling", "GBP"),
        ("lira", "TRY"),
        ("dinar", "KWD"),
        ("rupee", "INR"),
        ("yen", "JPY"),
        ("yuan", "CNY"),
        ("franc", "CHF"),
    ] {
        if alias.starts_with(&low) {
            return Some(code);
        }
    }
    let up = low.to_ascii_uppercase();
    ALL_CURRENCY_CODES.iter().copied().find(|c| c.starts_with(&up))
}

fn match_currency_targets(raw: &str, exclude: &str) -> Vec<&'static str> {
    if let Some(exact) = currency_code(raw) {
        return if exact == exclude { Vec::new() } else { vec![exact] };
    }
    let up = raw.trim().to_ascii_uppercase();
    if up.is_empty() {
        return Vec::new();
    }
    let mut matches: Vec<&'static str> = ALL_CURRENCY_CODES
        .iter()
        .copied()
        .filter(|&c| c != exclude && c.starts_with(&up))
        .collect();
    if matches.is_empty()
        && let Some(c) = match_currency_prefix(raw)
        && c != exclude
    {
        matches.push(c);
    }
    matches.truncate(4);
    matches
}

fn default_currency_targets(from: &str) -> &'static [&'static str] {
    match from {
        "USD" => &["EUR", "SAR", "GBP", "TRY"],
        "EUR" => &["USD", "GBP", "SAR", "TRY"],
        "GBP" => &["USD", "EUR", "SAR"],
        "SAR" => &["USD", "EUR", "GBP", "AED"],
        "AED" => &["USD", "SAR", "EUR"],
        "TRY" => &["USD", "EUR", "GBP"],
        _ => &["USD", "EUR", "GBP"],
    }
}

/// Smart live conversion suggestions for partial queries while the user is still typing:
/// - `250 Sa` / `250 SAR` / `$250` -> instant conversions to popular target currencies
/// - `250 SAR to u` / `250 sar in eu` -> matching target currencies
/// - `100 km` / `72 f` / `500 mb` / `10 kg` -> instant common unit conversions
/// - `time riy` / `now in tok` -> live city clock preview
fn suggest_inline_conversions(s: &str, custom: Option<&HashMap<String, f64>>, now_utc: DateTime<Utc>) -> Vec<CalcResult> {
    let low = s.to_ascii_lowercase();

    // 1) Partial `<amount> <from> to/in <partial_to>` (currency prefix on RHS or LHS)
    let sep = low
        .rfind(" to ")
        .map(|i| (i, 4usize))
        .or_else(|| low.rfind(" in ").map(|i| (i, 4usize)))
        .or_else(|| low.ends_with(" to").then(|| (low.len() - 3, 3usize)))
        .or_else(|| low.ends_with(" in").then(|| (low.len() - 3, 3usize)));
    if let Some((at, slen)) = sep {
        let lhs = s[..at].trim();
        let rhs = s[at + slen..].trim();
        if let Some((amount, from_code)) = split_currency_lhs_fuzzy(lhs) {
            let targets: Vec<&'static str> = if rhs.is_empty() {
                default_currency_targets(from_code).to_vec()
            } else {
                match_currency_targets(rhs, from_code)
            };
            let rows: Vec<CalcResult> = targets
                .into_iter()
                .filter_map(|to| format_currency_row(amount, from_code, to, custom))
                .collect();
            if !rows.is_empty() {
                return rows;
            }
        }
        // Also handle `<amount> <unit> to` (no target typed yet)
        if rhs.is_empty()
            && let Some(rows) = suggest_unit_defaults(lhs)
        {
            return rows;
        }
    }

    // 2) Partial timezone lookup (`time riy`, `now in tok`)
    for prefix in ["now in ", "time in ", "time "] {
        if let Some(rest) = low.strip_prefix(prefix) {
            let r = rest.trim();
            if r.len() >= 2
                && let Some((off_min, label)) = tz_prefix_match(r)
                && let Some(off) = FixedOffset::east_opt(off_min * 60)
            {
                let dt = now_utc.with_timezone(&off);
                let (h, m) = (dt.hour(), dt.minute());
                return vec![CalcResult {
                    value: format!("{} ({h:02}:{m:02})", fmt_12h(h, m)),
                    label: format!("{label} · {}", dt.format("%a, %d %b %Y")),
                }];
            }
        }
    }

    // 3) Standalone `<amount> <currency_or_prefix>` (e.g. `250 Sa`, `250 SAR`, `$250`, `€49.99`, `250 riy`)
    if let Some((amount, from_code)) = split_currency_lhs_fuzzy(s) {
        let rows: Vec<CalcResult> = default_currency_targets(from_code)
            .iter()
            .filter_map(|&to| format_currency_row(amount, from_code, to, custom))
            .collect();
        if !rows.is_empty() {
            return rows;
        }
    }

    // 4) Standalone `<amount> <unit>` (e.g. `100 km`, `72 f`, `25 c`, `500 mb`, `10 kg`, `6 ft`)
    if let Some(rows) = suggest_unit_defaults(s) {
        return rows;
    }

    Vec::new()
}

fn split_currency_lhs_fuzzy(lhs: &str) -> Option<(f64, &'static str)> {
    if let Some(exact) = split_currency_lhs(lhs) {
        return Some(exact);
    }
    let (num_str, unit_str) = split_number_and_unit(lhs.trim())?;
    // Require a pure numeric LHS (or simple expression starting with a digit) so ordinary
    // filenames like `250_something` don't misfire unless the unit cleanly matches a currency prefix.
    if !num_str.chars().next().is_some_and(|c| c.is_ascii_digit() || c == '(') {
        return None;
    }
    let u = unit_str.trim();
    if !u.chars().all(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    let code = match_currency_prefix(u)?;
    let amt = eval_math(num_str)?;
    Some((amt, code))
}

fn suggest_unit_defaults(lhs: &str) -> Option<Vec<CalcResult>> {
    let (num_str, unit_str) = split_number_and_unit(lhs.trim())?;
    if !num_str.chars().next().is_some_and(|c| c.is_ascii_digit() || c == '-' || c == '(') {
        return None;
    }
    let amount = eval_math(num_str)?;
    let u = unit_str.trim().trim_start_matches('°').to_ascii_lowercase();
    let targets: &[&str] = match u.as_str() {
        "c" | "celsius" => &["f", "k"],
        "f" | "fahrenheit" => &["c", "k"],
        "k" | "kelvin" => &["c", "f"],
        "km" | "kilometer" | "kilometers" => &["mi", "m"],
        "mi" | "mile" | "miles" => &["km", "m"],
        "cm" | "centimeter" | "centimeters" => &["in", "m"],
        "in" | "inch" | "inches" => &["cm", "mm"],
        "ft" | "foot" | "feet" => &["m", "cm"],
        "kg" | "kilogram" | "kilograms" => &["lb", "g"],
        "lb" | "lbs" | "pound" | "pounds" => &["kg", "oz"],
        "gb" => &["mb", "gib"],
        "gib" => &["gb", "mib"],
        "mb" => &["gb", "mib"],
        "tb" => &["gb", "tib"],
        "km/h" | "kph" | "kmh" => &["mph", "m/s"],
        "mph" => &["km/h", "m/s"],
        "px" => &["rem"],
        "rem" => &["px"],
        "l" | "liter" | "liters" => &["gal", "ml"],
        "gal" | "gallon" | "gallons" => &["l"],
        _ => return None,
    };
    let rows: Vec<CalcResult> = targets
        .iter()
        .filter_map(|&to| {
            let (converted, to_canon) = convert_unit(amount, unit_str, to)?;
            let formatted = format_num(converted)?;
            Some(CalcResult {
                value: format!("{formatted} {to_canon}"),
                label: format!("{} -> {to_canon}", lhs.trim()),
            })
        })
        .collect();
    (!rows.is_empty()).then_some(rows)
}

fn tz_prefix_match(raw: &str) -> Option<(i32, String)> {
    let q = raw.trim().to_ascii_lowercase();
    if let Some(exact) = tz_offset_min(&q) {
        return Some(exact);
    }
    const CITIES: &[(&str, i32, &str)] = &[
        ("riyadh", 180, "Riyadh (UTC+3)"),
        ("makkah", 180, "Riyadh (UTC+3)"),
        ("jeddah", 180, "Riyadh (UTC+3)"),
        ("istanbul", 180, "Istanbul (UTC+3)"),
        ("ankara", 180, "Istanbul (UTC+3)"),
        ("dubai", 240, "Dubai (UTC+4)"),
        ("cairo", 120, "Cairo / EET (UTC+2)"),
        ("london", 0, "London / UTC"),
        ("paris", 60, "CET (UTC+1)"),
        ("berlin", 60, "CET (UTC+1)"),
        ("madrid", 60, "CET (UTC+1)"),
        ("tokyo", 540, "Tokyo / JST (UTC+9)"),
        ("seoul", 540, "Tokyo / JST (UTC+9)"),
        ("singapore", 480, "Singapore / CST (UTC+8)"),
        ("sydney", 600, "Sydney / AEST (UTC+10)"),
        ("new york", -300, "New York / EST (UTC-5)"),
        ("los angeles", -480, "Los Angeles / PST (UTC-8)"),
        ("chicago", -360, "Chicago / CST (UTC-6)"),
        ("mumbai", 330, "India / IST (UTC+5:30)"),
        ("karachi", 300, "PKT (UTC+5)"),
    ];
    CITIES
        .iter()
        .find(|(k, _, _)| k.starts_with(&q))
        .map(|(_, off, lbl)| (*off, (*lbl).to_string()))
}

fn try_currency_conversion(s: &str, custom: Option<&HashMap<String, f64>>) -> Option<Vec<CalcResult>> {
    let low = s.to_ascii_lowercase();
    let sep = low
        .rfind(" to ")
        .map(|i| (i, 4usize))
        .or_else(|| low.rfind(" in ").map(|i| (i, 4usize)))?;
    try_currency_pair(s[..sep.0].trim(), s[sep.0 + sep.1..].trim(), custom)
}

// ---------------------------------------------------------------- Timezone Conversion

/// Returns `(offset_minutes_east_of_utc, canonical_label)` for common cities & timezone codes.
fn tz_offset_min(raw: &str) -> Option<(i32, String)> {
    let clean = raw.trim().to_ascii_lowercase();
    // Numeric UTC/GMT offset: `utc+3`, `gmt-5`, `utc+5:30`
    if let Some(rest) = clean.strip_prefix("utc").or_else(|| clean.strip_prefix("gmt")) {
        if rest.is_empty() {
            return Some((0, "UTC".into()));
        }
        let sign = if rest.starts_with('+') { 1 } else if rest.starts_with('-') { -1 } else { return None };
        let body = &rest[1..];
        let (h, m): (i32, i32) = if let Some((hs, ms)) = body.split_once(':') {
            (hs.parse().ok()?, ms.parse().ok()?)
        } else {
            (body.parse().ok()?, 0)
        };
        if h <= 14 && m < 60 {
            let mins = sign * (h * 60 + m);
            let label = if m == 0 { format!("UTC{}{h}", if sign > 0 { '+' } else { '-' }) } else { format!("UTC{}{h}:{m:02}", if sign > 0 { '+' } else { '-' }) };
            return Some((mins, label));
        }
        return None;
    }
    let (mins, name): (i32, &str) = match clean.as_str() {
        "utc" | "gmt" | "z" | "london" | "uk" | "dublin" | "lisbon" => (0, "London / UTC"),
        "bst" | "wet" => (60, "BST (UTC+1)"),
        "cet" | "paris" | "berlin" | "madrid" | "rome" | "amsterdam" | "zurich" | "vienna" | "stockholm" | "warsaw" | "prague" | "brussels" => (60, "CET (UTC+1)"),
        "cest" => (120, "CEST (UTC+2)"),
        "eet" | "cairo" | "athens" | "helsinki" | "bucharest" | "amman" | "beirut" | "jerusalem" => (120, "Cairo / EET (UTC+2)"),
        "eest" => (180, "EEST (UTC+3)"),
        "riyadh" | "makkah" | "mecca" | "madinah" | "medina" | "jeddah" | "dammam" | "ksa" | "saudi" | "ast" | "doha" | "qatar" | "kuwait" | "bahrain" | "baghdad" | "nairobi" => (180, "Riyadh (UTC+3)"),
        "istanbul" | "ankara" | "turkey" | "turkiye" | "trt" | "moscow" | "msk" => (180, "Istanbul (UTC+3)"),
        "dubai" | "abudhabi" | "abu dhabi" | "uae" | "muscat" | "gst" | "baku" => (240, "Dubai (UTC+4)"),
        "karachi" | "islamabad" | "pkt" | "tashkent" => (300, "PKT (UTC+5)"),
        "ist" | "mumbai" | "delhi" | "bangalore" | "bengaluru" | "india" | "kolkata" => (330, "India / IST (UTC+5:30)"),
        "dhaka" | "almaty" => (360, "UTC+6"),
        "bangkok" | "jakarta" | "hanoi" | "ict" => (420, "Bangkok (UTC+7)"),
        "singapore" | "sgt" | "beijing" | "shanghai" | "hong kong" | "hongkong" | "hk" | "taipei" | "kuala lumpur" | "manila" | "perth" => (480, "Singapore / CST (UTC+8)"),
        "tokyo" | "osaka" | "japan" | "jst" | "seoul" | "korea" | "kst" => (540, "Tokyo / JST (UTC+9)"),
        "sydney" | "melbourne" | "aest" => (600, "Sydney / AEST (UTC+10)"),
        "auckland" | "nzst" => (720, "Auckland (UTC+12)"),
        "est" | "new york" | "nyc" | "ny" | "boston" | "toronto" | "miami" | "washington" | "atlanta" => (-300, "New York / EST (UTC-5)"),
        "edt" => (-240, "EDT (UTC-4)"),
        "cst" | "chicago" | "dallas" | "houston" | "austin" | "mexico city" => (-360, "Chicago / CST (UTC-6)"),
        "cdt" => (-300, "CDT (UTC-5)"),
        "mst" | "denver" | "phoenix" | "salt lake" => (-420, "Denver / MST (UTC-7)"),
        "mdt" => (-360, "MDT (UTC-6)"),
        "pst" | "los angeles" | "la" | "san francisco" | "sf" | "seattle" | "vancouver" | "las vegas" => (-480, "Los Angeles / PST (UTC-8)"),
        "pdt" => (-420, "PDT (UTC-7)"),
        "hst" | "honolulu" | "hawaii" => (-600, "Honolulu (UTC-10)"),
        "sao paulo" | "rio" | "buenos aires" | "brt" => (-180, "BRT (UTC-3)"),
        _ => return None,
    };
    Some((mins, name.to_string()))
}

fn parse_clock_hm(raw: &str) -> Option<(u32, u32)> {
    let s = raw.trim().to_ascii_lowercase();
    let (body, ampm) = if let Some(b) = s.strip_suffix("am") {
        (b.trim(), Some(false))
    } else if let Some(b) = s.strip_suffix("pm") {
        (b.trim(), Some(true))
    } else {
        (s.as_str(), None)
    };
    let (h, m): (u32, u32) = if let Some((hs, ms)) = body.split_once(':') {
        (hs.trim().parse().ok()?, ms.trim().parse().ok()?)
    } else if ampm.is_some() {
        (body.parse().ok()?, 0)
    } else {
        return None;
    };
    if m >= 60 {
        return None;
    }
    let h24 = match ampm {
        Some(false) => {
            if h == 0 || h > 12 { return None; }
            if h == 12 { 0 } else { h }
        }
        Some(true) => {
            if h == 0 || h > 12 { return None; }
            if h == 12 { 12 } else { h + 12 }
        }
        None => {
            if h >= 24 { return None; }
            h
        }
    };
    Some((h24, m))
}

fn fmt_12h(h24: u32, m: u32) -> String {
    let (h12, ap) = match h24 {
        0 => (12, "AM"),
        1..=11 => (h24, "AM"),
        12 => (12, "PM"),
        _ => (h24 - 12, "PM"),
    };
    format!("{h12}:{m:02} {ap}")
}

/// Evaluates timezone queries: `now in Tokyo`, `time in Riyadh`, `3pm EST to Riyadh`, `14:30 UTC in London`.
pub fn eval_timezone(raw: &str, now_utc: DateTime<Utc>) -> Vec<CalcResult> {
    let trimmed = raw.trim();
    let low = trimmed.to_ascii_lowercase();

    // Form 1: `now in <tz>` / `time in <tz>` / `time <tz>`
    for prefix in ["now in ", "time in ", "time "] {
        if let Some(rest) = low.strip_prefix(prefix) {
            if let Some((off_min, label)) = tz_offset_min(rest) {
                let Some(off) = FixedOffset::east_opt(off_min * 60) else { return Vec::new() };
                let dt = now_utc.with_timezone(&off);
                let (h, m) = (dt.hour(), dt.minute());
                return vec![CalcResult {
                    value: format!("{} ({h:02}:{m:02})", fmt_12h(h, m)),
                    label: format!("{label} · {}", dt.format("%a, %d %b %Y")),
                }];
            }
        }
    }

    // Form 2: `<time> <from_tz> to/in <to_tz>`
    let sep = low
        .rfind(" to ")
        .map(|i| (i, 4usize))
        .or_else(|| low.rfind(" in ").map(|i| (i, 4usize)));
    let Some((at, slen)) = sep else { return Vec::new() };
    let lhs = trimmed[..at].trim();
    let rhs = trimmed[at + slen..].trim();
    let Some((to_off, to_label)) = tz_offset_min(rhs) else { return Vec::new() };

    let parts: Vec<&str> = lhs.split_whitespace().collect();
    if parts.is_empty() {
        return Vec::new();
    }
    // Try `<time> <from_tz...>` or `<time> am/pm <from_tz...>`
    let (h24, m, from_tz_str) = if parts.len() >= 2 && let Some((h, m)) = parse_clock_hm(parts[0]) {
        (h, m, parts[1..].join(" "))
    } else if parts.len() >= 3 && matches!(parts[1].to_ascii_lowercase().as_str(), "am" | "pm") {
        let joined = format!("{}{}", parts[0], parts[1]);
        let Some((h, m)) = parse_clock_hm(&joined) else { return Vec::new() };
        (h, m, parts[2..].join(" "))
    } else {
        return Vec::new();
    };

    let Some((from_off, from_label)) = tz_offset_min(&from_tz_str) else { return Vec::new() };
    let total_min = (h24 as i32) * 60 + (m as i32) + (to_off - from_off);
    let day_shift = total_min.div_euclid(1440);
    let mod_min = total_min.rem_euclid(1440) as u32;
    let (th, tm) = (mod_min / 60, mod_min % 60);
    let day_note = match day_shift {
        1 => " (+1d)",
        -1 => " (-1d)",
        _ => "",
    };
    vec![CalcResult {
        value: format!("{} ({th:02}:{tm:02}){day_note}", fmt_12h(th, tm)),
        label: format!("{} {from_label} -> {to_label}", fmt_12h(h24, m)),
    }]
}

// ---------------------------------------------------------------- Developer Utilities

/// Evaluates pure-Rust developer utilities (`uuid`, `epoch`, `ts <n>`, `b64 <txt>`, `b64d <txt>`,
/// `#rrggbb`, `rgb(r,g,b)`, `sha256 <txt>`, `md5 <txt>`, `url <txt>`, `urld <txt>`, `len <txt>`).
pub fn eval_dev_util(raw: &str, now_utc: DateTime<Utc>) -> Vec<CalcResult> {
    let t = raw.trim();
    let low = t.to_ascii_lowercase();

    // 1. UUID v4
    if matches!(low.as_str(), "uuid" | "guid" | "uuid4") {
        let u = generate_uuid_v4(now_utc);
        return vec![
            CalcResult { value: u.clone(), label: "UUID v4 (lowercase)".into() },
            CalcResult { value: u.to_ascii_uppercase(), label: "UUID v4 (UPPERCASE)".into() },
        ];
    }

    // 2. Current Unix epoch / ISO-8601
    if matches!(low.as_str(), "epoch" | "unix" | "timestamp") {
        let secs = now_utc.timestamp();
        let ms = now_utc.timestamp_millis();
        return vec![
            CalcResult { value: secs.to_string(), label: "Unix timestamp (seconds)".into() },
            CalcResult { value: ms.to_string(), label: "Unix timestamp (milliseconds)".into() },
            CalcResult { value: now_utc.to_rfc3339(), label: "ISO-8601 UTC".into() },
        ];
    }

    // 3. Timestamp decode: `ts <num>` / `epoch <num>` / `unix <num>`
    for pfx in ["ts ", "epoch ", "unix "] {
        if let Some(rest) = low.strip_prefix(pfx) {
            if let Ok(n) = rest.trim().parse::<i64>() {
                let dt = if n.abs() >= 100_000_000_000 {
                    DateTime::<Utc>::from_timestamp_millis(n)
                } else {
                    DateTime::<Utc>::from_timestamp(n, 0)
                };
                if let Some(dt) = dt {
                    return vec![
                        CalcResult { value: dt.format("%Y-%m-%d %H:%M:%S UTC").to_string(), label: "UTC datetime".into() },
                        CalcResult { value: dt.to_rfc3339(), label: "ISO-8601".into() },
                    ];
                }
            }
        }
    }

    // 4. Color conversion: `#RGB`, `#RRGGBB`, `rgb(r, g, b)`
    if let Some((r, g, b)) = parse_color(t) {
        let hex = format!("#{r:02X}{g:02X}{b:02X}");
        let rgb_str = format!("rgb({r}, {g}, {b})");
        let (h, s, l) = rgb_to_hsl(r, g, b);
        let hsl_str = format!("hsl({h}, {s}%, {l}%)");
        return vec![
            CalcResult { value: hex, label: "HEX color".into() },
            CalcResult { value: rgb_str, label: "RGB color".into() },
            CalcResult { value: hsl_str, label: "HSL color".into() },
            CalcResult { value: format!("0x{r:02X}{g:02X}{b:02X}"), label: "Hex literal".into() },
        ];
    }

    // 5. Prefix-based text tools (preserve exact case of payload!)
    if let Some(arg) = strip_prefix_ci(t, "b64 ").or_else(|| strip_prefix_ci(t, "base64 ")) {
        if !arg.is_empty() {
            return vec![CalcResult { value: b64_encode(arg.as_bytes()), label: "Base64 encoded".into() }];
        }
    }
    if let Some(arg) = strip_prefix_ci(t, "b64d ").or_else(|| strip_prefix_ci(t, "unbase64 ")) {
        if let Some(bytes) = b64_decode(arg.trim()) {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            return vec![CalcResult { value: text, label: "Base64 decoded".into() }];
        }
    }
    if let Some(arg) = strip_prefix_ci(t, "sha256 ") {
        if !arg.is_empty() {
            return vec![CalcResult { value: sha256_hex(arg.as_bytes()), label: "SHA-256 hex digest".into() }];
        }
    }
    if let Some(arg) = strip_prefix_ci(t, "md5 ") {
        if !arg.is_empty() {
            return vec![CalcResult { value: md5_hex(arg.as_bytes()), label: "MD5 hex digest".into() }];
        }
    }
    if let Some(arg) = strip_prefix_ci(t, "url ") {
        if !arg.is_empty() {
            let enc: String = arg
                .bytes()
                .map(|b| match b {
                    b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
                    _ => format!("%{b:02X}"),
                })
                .collect();
            return vec![CalcResult { value: enc, label: "URL encoded".into() }];
        }
    }
    if let Some(arg) = strip_prefix_ci(t, "urld ") {
        if !arg.is_empty() {
            return vec![CalcResult { value: url_decode(arg), label: "URL decoded".into() }];
        }
    }
    if let Some(arg) = strip_prefix_ci(t, "len ") {
        let chars = arg.chars().count();
        let bytes = arg.len();
        let words = arg.split_whitespace().count();
        return vec![CalcResult {
            value: format!("{chars} chars · {words} words · {bytes} bytes"),
            label: "Text length".into(),
        }];
    }

    Vec::new()
}

fn strip_prefix_ci<'a>(s: &'a str, pfx: &str) -> Option<&'a str> {
    let head = s.get(..pfx.len())?;
    head.eq_ignore_ascii_case(pfx).then(|| &s[pfx.len()..])
}

fn generate_uuid_v4(now_utc: DateTime<Utc>) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0x9E37_79B9_7F4A_7C15);
    let mix = |mut x: u64| -> u64 {
        x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^ (x >> 31)
    };
    let c = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = now_utc.timestamp_nanos_opt().unwrap_or(0) as u64;
    let pid = std::process::id() as u64;
    let a = mix(nanos ^ c.rotate_left(17) ^ pid.wrapping_mul(0x517C_C1B7_2722_0A95));
    let b = mix(a.wrapping_add(c.wrapping_mul(0x9E37_79B9_7F4A_7C15)) ^ (nanos.rotate_right(23)));
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&a.to_be_bytes());
    bytes[8..].copy_from_slice(&b.to_be_bytes());
    bytes[6] = (bytes[6] & 0x0F) | 0x40; // version 4
    bytes[8] = (bytes[8] & 0x3F) | 0x80; // variant 1
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        bytes[8], bytes[9], bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15]
    )
}

fn parse_color(s: &str) -> Option<(u8, u8, u8)> {
    let t = s.trim();
    if let Some(hex) = t.strip_prefix('#') {
        if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            let r = u8::from_str_radix(&hex[0..2], 16).ok()?;
            let g = u8::from_str_radix(&hex[2..4], 16).ok()?;
            let b = u8::from_str_radix(&hex[4..6], 16).ok()?;
            return Some((r, g, b));
        }
        if hex.len() == 3 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            let dup = |i| u8::from_str_radix(&hex[i..i + 1], 16).ok().map(|v| v * 17);
            return Some((dup(0)?, dup(1)?, dup(2)?));
        }
    }
    let low = t.to_ascii_lowercase();
    if let Some(inner) = low.strip_prefix("rgb(").and_then(|x| x.strip_suffix(')')) {
        let nums: Vec<u8> = inner.split(',').filter_map(|p| p.trim().parse::<u8>().ok()).collect();
        if nums.len() == 3 {
            return Some((nums[0], nums[1], nums[2]));
        }
    }
    None
}

fn rgb_to_hsl(r: u8, g: u8, b: u8) -> (u16, u8, u8) {
    let (rf, gf, bf) = (r as f64 / 255.0, g as f64 / 255.0, b as f64 / 255.0);
    let max = rf.max(gf).max(bf);
    let min = rf.min(gf).min(bf);
    let l = (max + min) / 2.0;
    let d = max - min;
    if d < 1e-9 {
        return (0, 0, (l * 100.0).round() as u8);
    }
    let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
    let h = if (max - rf).abs() < 1e-9 {
        ((gf - bf) / d + if gf < bf { 6.0 } else { 0.0 }) * 60.0
    } else if (max - gf).abs() < 1e-9 {
        ((bf - rf) / d + 2.0) * 60.0
    } else {
        ((rf - gf) / d + 4.0) * 60.0
    };
    ((h.round() as u16) % 360, (s * 100.0).round() as u8, (l * 100.0).round() as u8)
}

fn b64_encode(input: &[u8]) -> String {
    const TAB: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = *chunk.get(1).unwrap_or(&0) as u32;
        let b2 = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TAB[((n >> 18) & 63) as usize] as char);
        out.push(TAB[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { TAB[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TAB[(n & 63) as usize] as char } else { '=' });
    }
    out
}

fn b64_decode(input: &str) -> Option<Vec<u8>> {
    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if bytes.is_empty() || bytes.len() % 4 != 0 {
        return None;
    }
    let val = |b: u8| -> Option<u32> {
        match b {
            b'A'..=b'Z' => Some((b - b'A') as u32),
            b'a'..=b'z' => Some((b - b'a' + 26) as u32),
            b'0'..=b'9' => Some((b - b'0' + 52) as u32),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks_exact(4) {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push(((a << 2) | (b >> 4)) as u8);
        if chunk[2] != b'=' {
            let c = val(chunk[2])?;
            out.push((((b & 0xF) << 4) | (c >> 2)) as u8);
            if chunk[3] != b'=' {
                let d = val(chunk[3])?;
                out.push((((c & 3) << 6) | d) as u8);
            }
        }
    }
    Some(out)
}

fn url_decode(s: &str) -> String {
    let mut out = Vec::with_capacity(s.len());
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(hex) = std::str::from_utf8(&b[i + 1..i + 3])
                && let Ok(v) = u8::from_str_radix(hex, 16)
            {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Pure-Rust FIPS 180-4 SHA-256 hex digest.
pub fn sha256_hex(msg: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
        0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
        0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
        0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
        0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
        0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
        0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
    ];
    let mut data = msg.to_vec();
    let bit_len = (msg.len() as u64).wrapping_mul(8);
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend_from_slice(&bit_len.to_be_bytes());
    for block in data.chunks_exact(64) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([block[4 * i], block[4 * i + 1], block[4 * i + 2], block[4 * i + 3]]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, delta) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(delta);
        }
    }
    h.iter().map(|v| format!("{v:08x}")).collect()
}

/// Pure-Rust RFC 1321 MD5 hex digest.
pub fn md5_hex(msg: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22,
        5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20, 5, 9, 14, 20,
        4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23,
        6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613, 0xfd469501,
        0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193, 0xa679438e, 0x49b40821,
        0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d, 0x02441453, 0xd8a1e681, 0xe7d3fbc8,
        0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed, 0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a,
        0xfffa3942, 0x8771f681, 0x6d9d6122, 0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70,
        0x289b7ec6, 0xeaa127fa, 0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665,
        0xf4292244, 0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb, 0xeb86d391,
    ];
    let (mut a0, mut b0, mut c0, mut d0): (u32, u32, u32, u32) = (0x67452301, 0xefcdab89, 0x98badcfe, 0x10325476);
    let mut data = msg.to_vec();
    let bit_len = (msg.len() as u64).wrapping_mul(8);
    data.push(0x80);
    while data.len() % 64 != 56 {
        data.push(0);
    }
    data.extend_from_slice(&bit_len.to_le_bytes());
    for block in data.chunks_exact(64) {
        let mut m = [0u32; 16];
        for i in 0..16 {
            m[i] = u32::from_le_bytes([block[4 * i], block[4 * i + 1], block[4 * i + 2], block[4 * i + 3]]);
        }
        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let f = f.wrapping_add(a).wrapping_add(K[i]).wrapping_add(m[g]);
            a = d;
            d = c;
            c = b;
            b = b.wrapping_add(f.rotate_left(S[i]));
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }
    let mut out = String::with_capacity(32);
    for w in [a0, b0, c0, d0] {
        for byte in w.to_le_bytes() {
            out.push_str(&format!("{byte:02x}"));
        }
    }
    out
}

// ---------------------------------------------------------------- HyperIsland Timer & Pomodoro Parser

/// Parsed countdown timer request from HyperSearch (`timer 25m`, `pomodoro`, `timer stop`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimerSpec {
    /// Countdown length in seconds (`0` means cancel / stop active timer).
    pub seconds: u64,
    pub label: String,
}

/// Parses `timer 25m`, `timer 1h 30m Focus`, `timer 5:00`, `pomodoro`, `pomo 50m`, `timer stop`.
pub fn parse_timer_command(raw: &str) -> Option<TimerSpec> {
    let t = raw.trim();
    let low = t.to_ascii_lowercase();
    if low == "pomodoro" || low == "pomo" {
        return Some(TimerSpec { seconds: 25 * 60, label: "Pomodoro".into() });
    }
    if let Some(rest) = strip_prefix_ci(t, "pomodoro ").or_else(|| strip_prefix_ci(t, "pomo ")) {
        let (secs, label) = parse_duration_and_label(rest)?;
        return Some(TimerSpec {
            seconds: secs,
            label: if label.is_empty() { "Pomodoro".into() } else { label },
        });
    }
    let rest = strip_prefix_ci(t, "timer ")
        .or_else(|| strip_prefix_ci(t, "countdown "))
        .or_else(|| strip_prefix_ci(t, "zamanlayıcı "))
        .or_else(|| strip_prefix_ci(t, "zamanlayici "))?;
    let r = rest.trim();
    if matches!(r.to_ascii_lowercase().as_str(), "stop" | "cancel" | "off" | "durdur" | "iptal") {
        return Some(TimerSpec { seconds: 0, label: String::new() });
    }
    let (secs, label) = parse_duration_and_label(r)?;
    Some(TimerSpec {
        seconds: secs,
        label: if label.is_empty() { "Timer".into() } else { label },
    })
}

fn parse_duration_and_label(s: &str) -> Option<(u64, String)> {
    let mut total = 0u64;
    let mut label_parts: Vec<&str> = Vec::new();
    let mut saw_dur = false;
    for tok in s.split_whitespace() {
        if label_parts.is_empty() {
            if let Some(d) = parse_duration_token(tok) {
                total = total.saturating_add(d);
                saw_dur = true;
                continue;
            }
        }
        label_parts.push(tok);
    }
    if !saw_dur || total == 0 {
        return None;
    }
    Some((total.min(24 * 3600), label_parts.join(" ")))
}

fn parse_duration_token(tok: &str) -> Option<u64> {
    let t = tok.trim().to_ascii_lowercase();
    if let Some((a, b)) = t.split_once(':') {
        let mins: u64 = a.parse().ok()?;
        let secs: u64 = b.parse().ok()?;
        return (secs < 60).then_some(mins * 60 + secs);
    }
    // Bare number defaults to minutes (e.g. `timer 10`)
    if let Ok(n) = t.parse::<u64>() {
        return (n > 0).then_some(n * 60);
    }
    let idx = t.find(|c: char| !c.is_ascii_digit())?;
    let n: u64 = t[..idx].parse().ok()?;
    if n == 0 {
        return None;
    }
    match &t[idx..] {
        "s" | "sec" | "secs" | "sn" => Some(n),
        "m" | "min" | "mins" | "dk" => Some(n * 60),
        "h" | "hr" | "hrs" | "sa" => Some(n * 3600),
        _ => None,
    }
}

// ---------------------------------------------------------------- Text Snippets

/// One saved text snippet expanded inside HyperSearch (`;key` or `snip <filter>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Snippet {
    pub key: String,
    pub body: String,
}

/// Action parsed from a `snip ...` or `;key` HyperSearch query.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SnippetCommand {
    Add { key: String, body: String },
    Delete { key: String },
    Search(String),
}

pub fn parse_snippet_command(raw: &str) -> Option<SnippetCommand> {
    let t = raw.trim();
    if let Some(rest) = t.strip_prefix(';') {
        return Some(SnippetCommand::Search(rest.trim().to_string()));
    }
    if t.eq_ignore_ascii_case("snip") {
        return Some(SnippetCommand::Search(String::new()));
    }
    let rest = strip_prefix_ci(t, "snip ")?;
    let r = rest.trim();
    if let Some(add_rest) = strip_prefix_ci(r, "add ") {
        let mut parts = add_rest.trim().splitn(2, char::is_whitespace);
        let key = parts.next()?.trim().trim_start_matches(';').to_string();
        let body = parts.next()?.trim().to_string();
        if !key.is_empty() && !body.is_empty() {
            return Some(SnippetCommand::Add { key, body });
        }
    }
    if let Some(del_rest) = strip_prefix_ci(r, "del ").or_else(|| strip_prefix_ci(r, "rm ")) {
        let key = del_rest.trim().trim_start_matches(';').to_string();
        if !key.is_empty() {
            return Some(SnippetCommand::Delete { key });
        }
    }
    Some(SnippetCommand::Search(r.to_string()))
}

fn split_number_and_unit(lhs: &str) -> Option<(&str, &str)> {
    // First try whitespace separation (`100 km`, `(2+3) gb`).
    if let Some((num, unit)) = lhs.rsplit_once(char::is_whitespace) {
        let (num, unit) = (num.trim(), unit.trim());
        if !num.is_empty() && !unit.is_empty() {
            return Some((num, unit));
        }
    }
    // Also handle attached unit (`100km`, `32f`, `500mb`).
    let idx = lhs.find(|c: char| c.is_ascii_alphabetic() || c == '°')?;
    let (num, unit) = (lhs[..idx].trim(), lhs[idx..].trim());
    if !num.is_empty() && !unit.is_empty() {
        Some((num, unit))
    } else {
        None
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Dim {
    Length,
    Mass,
    Data,
    Time,
    Speed,
    Area,
    Volume,
    Angle,
    Css,
}

fn unit_info(raw: &str) -> Option<(Dim, f64, &'static str)> {
    let u = raw.trim().trim_start_matches('°');
    // Case-sensitive distinction for `b` (bits) vs `B` (bytes) when single letter.
    if u == "b" {
        return Some((Dim::Data, 0.125, "b"));
    }
    if u == "B" {
        return Some((Dim::Data, 1.0, "B"));
    }
    match u.to_ascii_lowercase().as_str() {
        // Length (base: meter)
        "mm" | "millimeter" | "millimeters" | "millimetre" => Some((Dim::Length, 0.001, "mm")),
        "cm" | "centimeter" | "centimeters" | "centimetre" => Some((Dim::Length, 0.01, "cm")),
        "m" | "meter" | "meters" | "metre" | "metres" => Some((Dim::Length, 1.0, "m")),
        "km" | "kilometer" | "kilometers" | "kilometre" => Some((Dim::Length, 1000.0, "km")),
        "in" | "inch" | "inches" => Some((Dim::Length, 0.0254, "in")),
        "ft" | "foot" | "feet" => Some((Dim::Length, 0.3048, "ft")),
        "yd" | "yard" | "yards" => Some((Dim::Length, 0.9144, "yd")),
        "mi" | "mile" | "miles" => Some((Dim::Length, 1609.344, "mi")),
        "nmi" => Some((Dim::Length, 1852.0, "nmi")),
        // Mass (base: kilogram)
        "mg" => Some((Dim::Mass, 1e-6, "mg")),
        "g" | "gram" | "grams" => Some((Dim::Mass, 0.001, "g")),
        "kg" | "kilogram" | "kilograms" => Some((Dim::Mass, 1.0, "kg")),
        "t" | "tonne" | "tonnes" => Some((Dim::Mass, 1000.0, "t")),
        "oz" | "ounce" | "ounces" => Some((Dim::Mass, 0.028349523125, "oz")),
        "lb" | "lbs" | "pound" | "pounds" => Some((Dim::Mass, 0.45359237, "lb")),
        "st" | "stone" => Some((Dim::Mass, 6.35029318, "st")),
        // Data (base: byte; SI decimal + IEC binary)
        "bit" | "bits" => Some((Dim::Data, 0.125, "bits")),
        "byte" | "bytes" => Some((Dim::Data, 1.0, "B")),
        "kb" => Some((Dim::Data, 1_000.0, "KB")),
        "mb" => Some((Dim::Data, 1_000_000.0, "MB")),
        "gb" => Some((Dim::Data, 1_000_000_000.0, "GB")),
        "tb" => Some((Dim::Data, 1_000_000_000_000.0, "TB")),
        "pb" => Some((Dim::Data, 1_000_000_000_000_000.0, "PB")),
        "kib" => Some((Dim::Data, 1024.0, "KiB")),
        "mib" => Some((Dim::Data, 1024.0 * 1024.0, "MiB")),
        "gib" => Some((Dim::Data, 1024.0 * 1024.0 * 1024.0, "GiB")),
        "tib" => Some((Dim::Data, 1024.0 * 1024.0 * 1024.0 * 1024.0, "TiB")),
        // Time (base: second)
        "ms" | "millisecond" | "milliseconds" => Some((Dim::Time, 0.001, "ms")),
        "s" | "sec" | "secs" | "second" | "seconds" => Some((Dim::Time, 1.0, "s")),
        "min" | "mins" | "minute" | "minutes" => Some((Dim::Time, 60.0, "min")),
        "h" | "hr" | "hrs" | "hour" | "hours" => Some((Dim::Time, 3600.0, "hr")),
        "d" | "day" | "days" => Some((Dim::Time, 86400.0, "d")),
        "wk" | "week" | "weeks" => Some((Dim::Time, 604800.0, "wk")),
        "yr" | "year" | "years" => Some((Dim::Time, 31_557_600.0, "yr")),
        // Speed (base: m/s)
        "m/s" | "mps" => Some((Dim::Speed, 1.0, "m/s")),
        "km/h" | "kph" | "kmh" => Some((Dim::Speed, 1.0 / 3.6, "km/h")),
        "mph" => Some((Dim::Speed, 0.44704, "mph")),
        "kn" | "kt" | "knot" | "knots" => Some((Dim::Speed, 1852.0 / 3600.0, "kn")),
        // Area (base: m^2)
        "mm2" | "sqmm" => Some((Dim::Area, 1e-6, "mm²")),
        "cm2" | "sqcm" => Some((Dim::Area, 1e-4, "cm²")),
        "m2" | "sqm" => Some((Dim::Area, 1.0, "m²")),
        "km2" | "sqkm" => Some((Dim::Area, 1e6, "km²")),
        "ha" | "hectare" | "hectares" => Some((Dim::Area, 10_000.0, "ha")),
        "ft2" | "sqft" => Some((Dim::Area, 0.09290304, "ft²")),
        "acre" | "acres" => Some((Dim::Area, 4046.8564224, "acre")),
        // Volume (base: liter)
        "ml" => Some((Dim::Volume, 0.001, "mL")),
        "l" | "liter" | "liters" | "litre" | "litres" => Some((Dim::Volume, 1.0, "L")),
        "gal" | "gallon" | "gallons" => Some((Dim::Volume, 3.785411784, "gal")),
        "qt" | "quart" => Some((Dim::Volume, 0.946352946, "qt")),
        "pt" | "pint" => Some((Dim::Volume, 0.473176473, "pt")),
        "cup" | "cups" => Some((Dim::Volume, 0.2365882365, "cup")),
        "floz" => Some((Dim::Volume, 0.0295735295625, "fl oz")),
        // Angle (base: radian)
        "rad" | "radian" | "radians" => Some((Dim::Angle, 1.0, "rad")),
        "deg" | "degree" | "degrees" => Some((Dim::Angle, std::f64::consts::PI / 180.0, "deg")),
        "grad" => Some((Dim::Angle, std::f64::consts::PI / 200.0, "grad")),
        // CSS / Typography (base: CSS px at 96dpi, 1rem = 16px)
        "px" => Some((Dim::Css, 1.0, "px")),
        "pt_css" => Some((Dim::Css, 96.0 / 72.0, "pt")),
        "rem" | "em" => Some((Dim::Css, 16.0, "rem")),
        _ => None,
    }
}

fn temp_unit(raw: &str) -> Option<(char, &'static str)> {
    match raw.trim().trim_start_matches('°').to_ascii_lowercase().as_str() {
        "c" | "celsius" => Some(('c', "°C")),
        "f" | "fahrenheit" => Some(('f', "°F")),
        "k" | "kelvin" => Some(('k', "K")),
        _ => None,
    }
}

fn convert_unit(value: f64, from: &str, to: &str) -> Option<(f64, &'static str)> {
    if let (Some((fc, _)), Some((tc, tlabel))) = (temp_unit(from), temp_unit(to)) {
        let celsius = match fc {
            'c' => value,
            'f' => (value - 32.0) * 5.0 / 9.0,
            'k' => value - 273.15,
            _ => return None,
        };
        let out = match tc {
            'c' => celsius,
            'f' => celsius * 9.0 / 5.0 + 32.0,
            'k' => celsius + 273.15,
            _ => return None,
        };
        return Some((out, tlabel));
    }
    // Disambiguate `pt` (point vs pint) when converting with `px`/`rem`.
    let from_norm = if from.eq_ignore_ascii_case("pt") && matches!(to.to_ascii_lowercase().as_str(), "px" | "rem" | "em") {
        "pt_css"
    } else {
        from
    };
    let to_norm = if to.eq_ignore_ascii_case("pt") && matches!(from.to_ascii_lowercase().as_str(), "px" | "rem" | "em") {
        "pt_css"
    } else {
        to
    };
    let (fd, ff, _) = unit_info(from_norm)?;
    let (td, tf, tlabel) = unit_info(to_norm)?;
    if fd != td {
        return None;
    }
    Some((value * ff / tf, tlabel))
}

fn format_num(v: f64) -> Option<String> {
    if !v.is_finite() || v.abs() >= 1e15 {
        return None;
    }
    if v == 0.0 || v.abs() < 1e-13 {
        return Some("0".into());
    }
    let decimals = (10 - v.abs().log10().floor() as i32).clamp(0, 12) as usize;
    let mut s = format!("{v:.decimals$}");
    if s.contains('.') {
        s.truncate(s.trim_end_matches('0').trim_end_matches('.').len());
    }
    Some(s)
}

// ---- Recursive-descent math expression evaluator

struct ExprParser<'a> {
    s: &'a [u8],
    pos: usize,
    depth: usize,
}

fn eval_math(input: &str) -> Option<f64> {
    let mut p = ExprParser { s: input.as_bytes(), pos: 0, depth: 0 };
    let v = p.parse_add()?;
    p.skip_ws();
    if p.pos != p.s.len() || !v.is_finite() {
        return None;
    }
    Some(v)
}

impl ExprParser<'_> {
    fn skip_ws(&mut self) {
        while self.pos < self.s.len() && self.s[self.pos].is_ascii_whitespace() {
            self.pos += 1;
        }
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_ws();
        self.s.get(self.pos).copied()
    }

    fn parse_add(&mut self) -> Option<f64> {
        let mut lhs = self.parse_mul()?;
        while let Some(op @ (b'+' | b'-')) = self.peek() {
            self.pos += 1;
            let rhs = self.parse_mul()?;
            let r = if op == b'+' { lhs + rhs } else { lhs - rhs };
            lhs = if r.abs() < 1e-12 * lhs.abs().max(rhs.abs()) { 0.0 } else { r };
        }
        Some(lhs)
    }

    fn parse_mul(&mut self) -> Option<f64> {
        let mut lhs = self.parse_pow()?;
        while let Some(op) = self.peek() {
            if op == b'*' {
                if self.s.get(self.pos + 1) == Some(&b'*') {
                    break;
                }
                self.pos += 1;
                lhs *= self.parse_pow()?;
            } else if op == b'/' {
                self.pos += 1;
                let rhs = self.parse_pow()?;
                if rhs == 0.0 {
                    return None;
                }
                lhs /= rhs;
            } else if op == b'%' {
                self.pos += 1;
                let rhs = self.parse_pow()?;
                if rhs == 0.0 {
                    return None;
                }
                lhs %= rhs;
            } else {
                break;
            }
        }
        Some(lhs)
    }

    fn parse_pow(&mut self) -> Option<f64> {
        let base = self.parse_unary()?;
        let op = self.peek();
        if op == Some(b'^') {
            self.pos += 1;
            let exp = self.parse_pow()?;
            return Some(base.powf(exp));
        }
        if op == Some(b'*') && self.s.get(self.pos + 1) == Some(&b'*') {
            self.pos += 2;
            let exp = self.parse_pow()?;
            return Some(base.powf(exp));
        }
        Some(base)
    }

    fn parse_unary(&mut self) -> Option<f64> {
        match self.peek()? {
            b'+' => {
                self.pos += 1;
                self.parse_unary()
            }
            b'-' => {
                self.pos += 1;
                Some(-self.parse_unary()?)
            }
            _ => self.parse_postfix(),
        }
    }

    fn parse_postfix(&mut self) -> Option<f64> {
        let mut v = self.parse_primary()?;
        while self.peek() == Some(b'!') {
            self.pos += 1;
            if v < 0.0 || v > 170.0 || v.fract() != 0.0 {
                return None;
            }
            let n = v as u64;
            let mut acc = 1.0f64;
            for i in 2..=n {
                acc *= i as f64;
            }
            v = acc;
        }
        Some(v)
    }

    fn parse_primary(&mut self) -> Option<f64> {
        self.depth += 1;
        if self.depth > 32 {
            return None;
        }
        let res = match self.peek()? {
            b'(' => {
                self.pos += 1;
                let v = self.parse_add()?;
                if self.peek() != Some(b')') {
                    return None;
                }
                self.pos += 1;
                Some(v)
            }
            b'0'..=b'9' | b'.' => self.parse_number(),
            c if c.is_ascii_alphabetic() => self.parse_ident(),
            _ => None,
        };
        self.depth -= 1;
        res
    }

    fn parse_number(&mut self) -> Option<f64> {
        self.skip_ws();
        let rest = std::str::from_utf8(&self.s[self.pos..]).ok()?;
        // 0x / 0b / 0o integer literals
        if let Some(hex) = rest.strip_prefix("0x").or_else(|| rest.strip_prefix("0X")) {
            let len = hex.bytes().take_while(|b| b.is_ascii_hexdigit() || *b == b'_').count();
            if len == 0 {
                return None;
            }
            let clean: String = hex[..len].chars().filter(|&c| c != '_').collect();
            self.pos += 2 + len;
            return u64::from_str_radix(&clean, 16).ok().map(|n| n as f64);
        }
        if let Some(bin) = rest.strip_prefix("0b").or_else(|| rest.strip_prefix("0B")) {
            let len = bin.bytes().take_while(|b| matches!(b, b'0' | b'1' | b'_')).count();
            if len == 0 {
                return None;
            }
            let clean: String = bin[..len].chars().filter(|&c| c != '_').collect();
            self.pos += 2 + len;
            return u64::from_str_radix(&clean, 2).ok().map(|n| n as f64);
        }
        if let Some(oct) = rest.strip_prefix("0o").or_else(|| rest.strip_prefix("0O")) {
            let len = oct.bytes().take_while(|b| matches!(b, b'0'..=b'7' | b'_')).count();
            if len == 0 {
                return None;
            }
            let clean: String = oct[..len].chars().filter(|&c| c != '_').collect();
            self.pos += 2 + len;
            return u64::from_str_radix(&clean, 8).ok().map(|n| n as f64);
        }
        let start = self.pos;
        while self.pos < self.s.len() && (self.s[self.pos].is_ascii_digit() || self.s[self.pos] == b'.') {
            self.pos += 1;
        }
        // Optional scientific notation (`1e6`, `2.5e-3`)
        if self.pos < self.s.len() && matches!(self.s[self.pos], b'e' | b'E') {
            let saved = self.pos;
            self.pos += 1;
            if self.pos < self.s.len() && matches!(self.s[self.pos], b'+' | b'-') {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while self.pos < self.s.len() && self.s[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
            if self.pos == exp_start {
                self.pos = saved;
            }
        }
        let slice = std::str::from_utf8(&self.s[start..self.pos]).ok()?;
        slice.parse::<f64>().ok()
    }

    fn parse_ident(&mut self) -> Option<f64> {
        self.skip_ws();
        let start = self.pos;
        while self.pos < self.s.len() && (self.s[self.pos].is_ascii_alphanumeric() || self.s[self.pos] == b'_') {
            self.pos += 1;
        }
        let name = std::str::from_utf8(&self.s[start..self.pos]).ok()?.to_ascii_lowercase();
        // Function call `name(a, b)`
        if self.peek() == Some(b'(') {
            self.pos += 1;
            let mut args = Vec::new();
            if self.peek() != Some(b')') {
                loop {
                    args.push(self.parse_add()?);
                    if self.peek() == Some(b',') {
                        self.pos += 1;
                    } else {
                        break;
                    }
                }
            }
            if self.peek() != Some(b')') {
                return None;
            }
            self.pos += 1;
            return eval_func(&name, &args);
        }
        match name.as_str() {
            "pi" => Some(std::f64::consts::PI),
            "e" => Some(std::f64::consts::E),
            "tau" => Some(std::f64::consts::TAU),
            "phi" => Some(1.618_033_988_749_895),
            _ => None,
        }
    }
}

fn eval_func(name: &str, args: &[f64]) -> Option<f64> {
    match (name, args) {
        ("sqrt", [x]) => (x >= &0.0).then(|| x.sqrt()),
        ("cbrt", [x]) => Some(x.cbrt()),
        ("abs", [x]) => Some(x.abs()),
        ("sin", [x]) => Some(x.sin()),
        ("cos", [x]) => Some(x.cos()),
        ("tan", [x]) => Some(x.tan()),
        ("asin", [x]) => Some(x.asin()),
        ("acos", [x]) => Some(x.acos()),
        ("atan", [x]) => Some(x.atan()),
        ("ln", [x]) => (*x > 0.0).then(|| x.ln()),
        ("log" | "log10", [x]) => (*x > 0.0).then(|| x.log10()),
        ("log2", [x]) => (*x > 0.0).then(|| x.log2()),
        ("exp", [x]) => Some(x.exp()),
        ("floor", [x]) => Some(x.floor()),
        ("ceil", [x]) => Some(x.ceil()),
        ("round", [x]) => Some(x.round()),
        ("trunc", [x]) => Some(x.trunc()),
        ("deg", [x]) => Some(x.to_degrees()),
        ("rad", [x]) => Some(x.to_radians()),
        ("pow", [a, b]) => Some(a.powf(*b)),
        ("min", [a, b]) => Some(a.min(*b)),
        ("max", [a, b]) => Some(a.max(*b)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_symbol_and_word_aliases_longest_first() {
        let a = ExtensionAliases::default();
        assert_eq!(match_alias("ev *.pdf", &a), Some(ActiveAlias { kind: ActiveKind::Everything, alias: "ev".into(), rest: "*.pdf".into() }));
        assert_eq!(match_alias("EV ", &a), Some(ActiveAlias { kind: ActiveKind::Everything, alias: "ev".into(), rest: "".into() }));
        assert_eq!(match_alias("everything", &a), None, "word alias needs whitespace");
        assert_eq!(match_alias(">ipconfig", &a), Some(ActiveAlias { kind: ActiveKind::Shell, alias: ">".into(), rest: "ipconfig".into() }));
        assert_eq!(match_alias("< chrome", &a), Some(ActiveAlias { kind: ActiveKind::Windows, alias: "<".into(), rest: "chrome".into() }));
        assert_eq!(match_alias("= 2^10", &a), Some(ActiveAlias { kind: ActiveKind::Calculator, alias: "=".into(), rest: "2^10".into() }));
        assert_eq!(match_alias("kill code", &a), Some(ActiveAlias { kind: ActiveKind::Processes, alias: "kill".into(), rest: "code".into() }));
        assert_eq!(match_alias("sys lock", &a), Some(ActiveAlias { kind: ActiveKind::System, alias: "sys".into(), rest: "lock".into() }));
        // Longest alias wins: `gh` over `g`
        let gh = match_alias("gh rustyfiles", &a).unwrap();
        assert_eq!(gh.alias, "gh");
        assert_eq!(gh.rest, "rustyfiles");
        let g = match_alias("g rust", &a).unwrap();
        assert_eq!(g.alias, "g");
    }

    #[test]
    fn blank_alias_disables_trigger_and_browsable_entry() {
        let mut a = ExtensionAliases::default();
        a.everything.clear();
        assert_eq!(match_alias("ev foo", &a), None);
        assert!(match_browsable_extensions("everything", &a).is_empty());
    }

    #[test]
    fn browsable_extensions_match_names_and_keywords() {
        let a = ExtensionAliases::default();
        let ev = match_browsable_extensions("everything", &a);
        assert_eq!(ev[0].kind, ActiveKind::Everything);
        assert_eq!(ev[0].prefix, "ev ");
        let win = match_browsable_extensions("pencere", &a);
        assert!(win.iter().any(|e| e.kind == ActiveKind::Windows && e.prefix == "< "));
        let gh = match_browsable_extensions("github", &a);
        assert!(gh.iter().any(|e| e.alias == "gh" && e.prefix == "gh "));
    }

    #[test]
    fn formats_web_alias_urls_with_encoding() {
        assert_eq!(format_web_alias_url("https://github.com/search?q={q}", "rusty files & more"), "https://github.com/search?q=rusty+files+%26+more");
    }

    #[test]
    fn evaluates_math_functions_bases_and_units() {
        assert_eq!(eval_calc_ext("sqrt(144) + 2^3")[0].value, "20");
        assert_eq!(eval_calc_ext("5!")[0].value, "120");
        assert_eq!(eval_calc_ext("20% of 250")[0].value, "50");
        let hex = eval_calc_ext("0xff + 1");
        assert_eq!(hex[0].value, "256");
        assert!(hex.iter().any(|r| r.value == "0x100"));
        assert_eq!(eval_calc_ext("255 to hex")[0].value, "0xFF");
        assert_eq!(eval_calc_ext("42 to bin")[0].value, "0b101010");
        assert_eq!(eval_calc_ext("32 f to c")[0].value, "0 °C");
        assert_eq!(eval_calc_ext("100 c to f")[0].value, "212 °F");
        assert_eq!(eval_calc_ext("1 gib to mib")[0].value, "1024 MiB");
        assert_eq!(eval_calc_ext("1000 mm to m")[0].value, "1 m");
        assert_eq!(eval_calc_ext("16 px to rem")[0].value, "1 rem");
    }

    #[test]
    fn filters_system_actions_in_english_and_turkish() {
        assert_eq!(filter_system_actions("lock", true), vec![SystemAction::Lock]);
        assert_eq!(filter_system_actions("kilitle", true), vec![SystemAction::Lock]);
        assert!(!filter_system_actions("", false).contains(&SystemAction::Hibernate));
        assert!(filter_system_actions("", true).contains(&SystemAction::Hibernate));
    }

    #[test]
    fn currency_timezone_dev_utils_timer_and_snippets_work() {
        let now = DateTime::from_timestamp(1_735_689_600, 0).unwrap(); // 2025-01-01 00:00:00 UTC

        // Currency (offline baseline + live custom override)
        let sar = eval_inline_util("100 USD to SAR", None, now);
        assert_eq!(sar[0].value, "375.00 SAR");
        let sym = eval_inline_util("$10 in SAR", None, now);
        assert_eq!(sym[0].value, "37.50 SAR");
        let mut live = HashMap::new();
        live.insert("USD".into(), 1.0);
        live.insert("EUR".into(), 0.90);
        let live_eur = eval_inline_util("100 USD to EUR", Some(&live), now);
        assert_eq!(live_eur[0].value, "90.00 EUR");
        assert!(live_eur[0].label.contains("live"));

        // Timezone
        let riyadh = eval_timezone("now in Riyadh", now);
        assert_eq!(riyadh[0].value, "3:00 AM (03:00)");
        let conv = eval_timezone("3pm EST to Riyadh", now);
        assert_eq!(conv[0].value, "11:00 PM (23:00)");

        // Dev utilities: SHA-256 & MD5 against RFC/NIST vectors, Base64, Color, UUID, Epoch
        assert_eq!(sha256_hex(b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(eval_dev_util("b64 hello", now)[0].value, "aGVsbG8=");
        assert_eq!(eval_dev_util("b64d aGVsbG8=", now)[0].value, "hello");
        let col = eval_dev_util("#3b82f6", now);
        assert_eq!(col[0].value, "#3B82F6");
        assert_eq!(col[1].value, "rgb(59, 130, 246)");
        assert_eq!(col[2].value, "hsl(217, 91%, 60%)");
        let uuid = eval_dev_util("uuid", now);
        assert_eq!(uuid[0].value.len(), 36);
        assert_eq!(&uuid[0].value[14..15], "4");
        let ts = eval_dev_util("ts 1735689600", now);
        assert_eq!(ts[0].value, "2025-01-01 00:00:00 UTC");

        // Timer & Pomodoro
        assert_eq!(parse_timer_command("pomodoro"), Some(TimerSpec { seconds: 1500, label: "Pomodoro".into() }));
        assert_eq!(parse_timer_command("timer 1h 30m Deep Work"), Some(TimerSpec { seconds: 5400, label: "Deep Work".into() }));
        assert_eq!(parse_timer_command("timer 5:30"), Some(TimerSpec { seconds: 330, label: "Timer".into() }));
        assert_eq!(parse_timer_command("timer stop"), Some(TimerSpec { seconds: 0, label: String::new() }));

        // Snippets
        assert_eq!(parse_snippet_command("snip add email me@example.com"), Some(SnippetCommand::Add { key: "email".into(), body: "me@example.com".into() }));
        assert_eq!(parse_snippet_command(";em"), Some(SnippetCommand::Search("em".into())));
        assert_eq!(parse_snippet_command("snip del email"), Some(SnippetCommand::Delete { key: "email".into() }));

        // Smart partial inline suggestions (e.g. `250 Sa`, `250 SAR`, `250 SAR to eu`, `100 km`, `time riy`)
        let partial_sar = eval_inline_util("250 Sa", None, now);
        assert!(partial_sar.len() >= 2, "250 Sa should suggest live SAR conversions: {partial_sar:?}");
        assert!(partial_sar[0].value.ends_with("USD") && partial_sar[0].label.contains("250 SAR -> USD"));
        let partial_target = eval_inline_util("250 SAR to eu", None, now);
        assert_eq!(partial_target.len(), 1);
        assert!(partial_target[0].value.ends_with("EUR"));
        let partial_unit = eval_inline_util("100 km", None, now);
        assert!(partial_unit.iter().any(|r| r.value.ends_with("mi")));
        let partial_tz = eval_inline_util("time riy", None, now);
        assert_eq!(partial_tz[0].value, "3:00 AM (03:00)");
    }
}
