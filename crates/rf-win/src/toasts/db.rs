//! Zero-write read-only reader for Windows' notification database (`wpndatabase.db`) via
//! Windows' built-in `winsqlite3.dll`.
//!
//! WHY: Calling WinRT's `UserNotificationListener::GetNotificationsAsync(Toast)` on Windows 11
//! builds 26200 / 26300 makes Windows' notification service synchronously rewrite `wpndatabase.db`
//! and `wpndatabase.db-wal` (issue #824), forcing multi-second echo blackouts that swallow rapid
//! notifications. Opening `wpndatabase.db` in `SQLITE_OPEN_READONLY` mode never triggers that
//! rewrite loop, detects genuinely new toasts (`Id > last_max_id`) in < 1 ms, and gives direct
//! access to rich toast XML elements that `UserNotificationListener` omits: inline/hero preview
//! images (`<image src="..."/>`), `appLogoOverride`, action buttons (`<actions>`), `<audio silent="true"/>`,
//! `<toast duration="long"/>`, and `<header title="..."/>`.
//!
//! PRIVACY: Notification titles, bodies, action arguments, and image paths belong to the user and
//! are never written to logs (custom `Debug` prints only IDs and lengths).

use std::collections::HashMap;
use std::ffi::{CString, c_char, c_int, c_void};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use windows::Win32::Foundation::FreeLibrary;
use windows::Win32::System::LibraryLoader::GetProcAddress;
use windows::core::{PCSTR, s, w};

use super::activate::ActivationType;
use super::hint::notifications_dir;
use super::{toast_texts, unix_from_ticks};

const SQLITE_OK: c_int = 0;
const SQLITE_ROW: c_int = 100;
const SQLITE_OPEN_READONLY: c_int = 1;
const BUSY_TIMEOUT_MS: c_int = 150;
/// Maximum newly arrived toasts fetched in one burst so a backlog never stalls the watcher.
const MAX_NEW_PER_POLL: usize = 16;
/// Maximum inline action buttons rendered on a single Fluent toast banner.
const MAX_ACTIONS: usize = 2;

/// One clickable action button parsed from `<actions><action .../></actions>`.
#[derive(Clone, PartialEq, Eq)]
pub struct ToastAction {
    pub content: String,
    pub arguments: String,
    pub activation_type: ActivationType,
}

impl fmt::Debug for ToastAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "ToastAction {{ content_len: {}, args_len: {}, activation_type: {:?} }}",
            self.content.chars().count(),
            self.arguments.len(),
            self.activation_type
        )
    }
}

/// One newly arrived Windows toast parsed directly from `wpndatabase.db`, including rich visual
/// metadata (hero/inline preview image, app logo override, action buttons, audio silence, duration).
#[derive(Clone, PartialEq, Eq)]
pub struct RichToast {
    pub id: u32,
    pub app_id: String,
    pub app: String,
    pub title: String,
    pub body: String,
    pub created: i64,
    pub hero_image: Option<PathBuf>,
    pub app_logo: Option<PathBuf>,
    pub actions: Vec<ToastAction>,
    pub silent: bool,
    pub long_duration: bool,
}

impl fmt::Debug for RichToast {
    /// Never prints notification texts, arguments, or local file paths into logs.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "RichToast #{} (title {} chars, body {} chars, hero={}, logo={}, actions={}, silent={})",
            self.id,
            self.title.chars().count(),
            self.body.chars().count(),
            self.hero_image.is_some(),
            self.app_logo.is_some(),
            self.actions.len(),
            self.silent
        )
    }
}

/// Rich per-toast extras (inline/hero preview image & inline action buttons) read from
/// `wpndatabase.db` to enrich WinRT `UserNotificationListener` snapshots in the Notifications panel.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct ToastExtras {
    pub hero_image: Option<PathBuf>,
    pub actions: Vec<ToastAction>,
}

impl fmt::Debug for ToastExtras {
    /// Never prints local file paths, action labels, or launch arguments into logs.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ToastExtras {{ hero={}, actions={} }}", self.hero_image.is_some(), self.actions.len())
    }
}

/// High-water-mark status of `Notification` rows in `wpndatabase.db` (contains zero user text).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DbStatus {
    pub max_id: u32,
    pub count: usize,
}

/// Result of one zero-write poll of `wpndatabase.db` for toasts newer than a known `max_id`.
#[derive(Clone, Debug)]
pub struct PollResult {
    pub status: DbStatus,
    pub arrived: Vec<RichToast>,
}

// ------------------------------------------------------------------ winsqlite3.dll dynamic bindings

type FnOpenV2 = unsafe extern "system" fn(*const c_char, *mut *mut c_void, c_int, *const c_char) -> c_int;
type FnClose = unsafe extern "system" fn(*mut c_void) -> c_int;
type FnBusyTimeout = unsafe extern "system" fn(*mut c_void, c_int) -> c_int;
type FnPrepareV2 = unsafe extern "system" fn(*mut c_void, *const c_char, c_int, *mut *mut c_void, *mut *const c_char) -> c_int;
type FnBindInt64 = unsafe extern "system" fn(*mut c_void, c_int, i64) -> c_int;
type FnStep = unsafe extern "system" fn(*mut c_void) -> c_int;
type FnColumnInt64 = unsafe extern "system" fn(*mut c_void, c_int) -> i64;
type FnColumnBlob = unsafe extern "system" fn(*mut c_void, c_int) -> *const c_void;
type FnColumnBytes = unsafe extern "system" fn(*mut c_void, c_int) -> c_int;
type FnFinalize = unsafe extern "system" fn(*mut c_void) -> c_int;

struct SqliteApi {
    open_v2: FnOpenV2,
    close: FnClose,
    busy_timeout: FnBusyTimeout,
    prepare_v2: FnPrepareV2,
    bind_int64: FnBindInt64,
    step: FnStep,
    column_int64: FnColumnInt64,
    column_blob: FnColumnBlob,
    column_bytes: FnColumnBytes,
    finalize: FnFinalize,
}

fn sqlite_api() -> Option<&'static SqliteApi> {
    static API: OnceLock<Option<SqliteApi>> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let dll = crate::load_system_dll(w!("winsqlite3.dll")).ok()?;
        let sym = |name: PCSTR| GetProcAddress(dll, name);
        let api = (|| {
            Some(SqliteApi {
                open_v2: std::mem::transmute::<_, FnOpenV2>(sym(s!("sqlite3_open_v2"))?),
                close: std::mem::transmute::<_, FnClose>(sym(s!("sqlite3_close_v2")).or_else(|| sym(s!("sqlite3_close")))?),
                busy_timeout: std::mem::transmute::<_, FnBusyTimeout>(sym(s!("sqlite3_busy_timeout"))?),
                prepare_v2: std::mem::transmute::<_, FnPrepareV2>(sym(s!("sqlite3_prepare_v2"))?),
                bind_int64: std::mem::transmute::<_, FnBindInt64>(sym(s!("sqlite3_bind_int64"))?),
                step: std::mem::transmute::<_, FnStep>(sym(s!("sqlite3_step"))?),
                column_int64: std::mem::transmute::<_, FnColumnInt64>(sym(s!("sqlite3_column_int64"))?),
                column_blob: std::mem::transmute::<_, FnColumnBlob>(sym(s!("sqlite3_column_blob"))?),
                column_bytes: std::mem::transmute::<_, FnColumnBytes>(sym(s!("sqlite3_column_bytes"))?),
                finalize: std::mem::transmute::<_, FnFinalize>(sym(s!("sqlite3_finalize"))?),
            })
        })();
        if api.is_none() {
            let _ = FreeLibrary(dll);
        }
        api
    })
    .as_ref()
}

struct DbGuard {
    api: &'static SqliteApi,
    db: *mut c_void,
}

impl Drop for DbGuard {
    fn drop(&mut self) {
        if !self.db.is_null() {
            unsafe {
                (self.api.close)(self.db);
            }
        }
    }
}

struct StmtGuard {
    api: &'static SqliteApi,
    stmt: *mut c_void,
}

impl Drop for StmtGuard {
    fn drop(&mut self) {
        if !self.stmt.is_null() {
            unsafe {
                (self.api.finalize)(self.stmt);
            }
        }
    }
}

fn open_readonly(db_path: &Path) -> Option<DbGuard> {
    let api = sqlite_api()?;
    let path_c = CString::new(db_path.to_str()?).ok()?;
    let mut db = std::ptr::null_mut();
    // SAFETY: `path_c` is NUL-terminated UTF-8; `DbGuard` closes `db` even on open failure.
    let rc = unsafe { (api.open_v2)(path_c.as_ptr(), &mut db, SQLITE_OPEN_READONLY, std::ptr::null()) };
    let guard = DbGuard { api, db };
    if rc != SQLITE_OK || guard.db.is_null() {
        return None;
    }
    unsafe {
        (api.busy_timeout)(guard.db, BUSY_TIMEOUT_MS);
    }
    Some(guard)
}

fn query_status_on(db: &DbGuard) -> Option<DbStatus> {
    const SQL: &[u8] = b"SELECT COALESCE(MAX(Id), 0), COUNT(*) FROM Notification WHERE Type = 'toast'\0";
    let mut stmt = std::ptr::null_mut();
    let rc = unsafe { (db.api.prepare_v2)(db.db, SQL.as_ptr() as *const c_char, -1, &mut stmt, std::ptr::null_mut()) };
    let stmt_guard = StmtGuard { api: db.api, stmt };
    if rc != SQLITE_OK || stmt_guard.stmt.is_null() {
        return None;
    }
    unsafe {
        if (db.api.step)(stmt_guard.stmt) != SQLITE_ROW {
            return None;
        }
        let max_id = (db.api.column_int64)(stmt_guard.stmt, 0).max(0) as u32;
        let count = (db.api.column_int64)(stmt_guard.stmt, 1).max(0) as usize;
        Some(DbStatus { max_id, count })
    }
}

/// Reads the current `(max_id, count)` of `wpndatabase.db` in read-only mode (no text read).
pub fn status_now() -> Option<DbStatus> {
    let db_path = notifications_dir()?.join("wpndatabase.db");
    let db = open_readonly(&db_path)?;
    query_status_on(&db)
}

/// Reads `(max_id, count)` and any newly arrived toasts with `Id > since_id` from `db_path` in read-only mode.
pub fn poll_from_db(db_path: &Path, since_id: u32) -> Option<PollResult> {
    let db = open_readonly(db_path)?;
    let status = query_status_on(&db)?;
    if status.max_id <= since_id {
        return Some(PollResult { status, arrived: Vec::new() });
    }
    const SQL: &[u8] = b"SELECT n.Id, n.ArrivalTime, COALESCE(h.PrimaryId, ''), n.Payload \
        FROM Notification n \
        LEFT JOIN NotificationHandler h ON h.RecordId = n.HandlerId \
        WHERE n.Type = 'toast' AND n.Id > ?1 \
        ORDER BY n.Id ASC LIMIT ?2\0";
    let mut stmt = std::ptr::null_mut();
    let rc = unsafe { (db.api.prepare_v2)(db.db, SQL.as_ptr() as *const c_char, -1, &mut stmt, std::ptr::null_mut()) };
    let stmt_guard = StmtGuard { api: db.api, stmt };
    if rc != SQLITE_OK || stmt_guard.stmt.is_null() {
        return Some(PollResult { status, arrived: Vec::new() });
    }
    let mut arrived = Vec::new();
    unsafe {
        if (db.api.bind_int64)(stmt_guard.stmt, 1, i64::from(since_id)) != SQLITE_OK
            || (db.api.bind_int64)(stmt_guard.stmt, 2, MAX_NEW_PER_POLL as i64) != SQLITE_OK
        {
            return Some(PollResult { status, arrived });
        }
        while (db.api.step)(stmt_guard.stmt) == SQLITE_ROW {
            let id = (db.api.column_int64)(stmt_guard.stmt, 0).max(0) as u32;
            let arrival_ticks = (db.api.column_int64)(stmt_guard.stmt, 1);
            let app_ptr = (db.api.column_blob)(stmt_guard.stmt, 2);
            let app_len = (db.api.column_bytes)(stmt_guard.stmt, 2);
            let primary_id = if !app_ptr.is_null() && app_len > 0 {
                let slice = std::slice::from_raw_parts(app_ptr as *const u8, app_len as usize);
                String::from_utf8_lossy(slice).trim().to_string()
            } else {
                String::new()
            };
            let payload_ptr = (db.api.column_blob)(stmt_guard.stmt, 3);
            let payload_len = (db.api.column_bytes)(stmt_guard.stmt, 3);
            if payload_ptr.is_null() || payload_len <= 0 {
                continue;
            }
            let payload = std::slice::from_raw_parts(payload_ptr as *const u8, payload_len as usize);
            if let Some(toast) = parse_rich_toast_xml(id, arrival_ticks, &primary_id, payload) {
                arrived.push(toast);
            }
        }
    }
    Some(PollResult { status, arrived })
}

/// Polls Windows' live `wpndatabase.db` in read-only mode for toasts newer than `since_id`.
pub fn poll_since(since_id: u32) -> Option<PollResult> {
    let db_path = notifications_dir()?.join("wpndatabase.db");
    poll_from_db(&db_path, since_id)
}

/// Maximum active toast rows scanned for inline preview images & actions when opening Notifications.
const MAX_EXTRAS_ROWS: i64 = 200;

/// Reads inline/hero preview image paths and action buttons for active toast rows in `db_path`
/// in a single read-only query (< 1 ms, zero writes). Only returns entries that have a local
/// existing preview image file or at least one inline action button.
pub fn read_extras_from_db(db_path: &Path) -> HashMap<u32, ToastExtras> {
    let mut out = HashMap::new();
    let Some(db) = open_readonly(db_path) else {
        return out;
    };
    const SQL: &[u8] = b"SELECT Id, Payload FROM Notification WHERE Type = 'toast' ORDER BY Id DESC LIMIT ?1\0";
    let mut stmt = std::ptr::null_mut();
    let rc = unsafe { (db.api.prepare_v2)(db.db, SQL.as_ptr() as *const c_char, -1, &mut stmt, std::ptr::null_mut()) };
    let stmt_guard = StmtGuard { api: db.api, stmt };
    if rc != SQLITE_OK || stmt_guard.stmt.is_null() {
        return out;
    }
    unsafe {
        if (db.api.bind_int64)(stmt_guard.stmt, 1, MAX_EXTRAS_ROWS) != SQLITE_OK {
            return out;
        }
        while (db.api.step)(stmt_guard.stmt) == SQLITE_ROW {
            let id = (db.api.column_int64)(stmt_guard.stmt, 0).max(0) as u32;
            let payload_ptr = (db.api.column_blob)(stmt_guard.stmt, 1);
            let payload_len = (db.api.column_bytes)(stmt_guard.stmt, 1);
            if payload_ptr.is_null() || payload_len <= 0 {
                continue;
            }
            let payload = std::slice::from_raw_parts(payload_ptr as *const u8, payload_len as usize);
            if let Some(mut extras) = parse_toast_extras_xml(payload) {
                extras.hero_image = extras.hero_image.filter(|p| p.is_file());
                if extras.hero_image.is_some() || !extras.actions.is_empty() {
                    out.insert(id, extras);
                }
            }
        }
    }
    out
}

/// Reads inline preview images & action buttons from Windows' live `wpndatabase.db` (read-only).
pub fn read_extras_map() -> HashMap<u32, ToastExtras> {
    let Some(db_path) = notifications_dir().map(|d| d.join("wpndatabase.db")) else {
        return HashMap::new();
    };
    read_extras_from_db(&db_path)
}

// ------------------------------------------------------------------ XML & metadata parsing (pure)

fn parse_activation_type(raw: Option<&str>) -> ActivationType {
    match raw.map(str::trim) {
        None | Some("") => ActivationType::Foreground,
        Some(s) if s.eq_ignore_ascii_case("foreground") => ActivationType::Foreground,
        Some(s) if s.eq_ignore_ascii_case("protocol") => ActivationType::Protocol,
        Some(s) if s.eq_ignore_ascii_case("background") => ActivationType::Background,
        Some(s) if s.eq_ignore_ascii_case("system") => ActivationType::System,
        Some(_) => ActivationType::Other,
    }
}

/// Percent-decodes UTF-8 `%XX` sequences in a `file:///` URI path.
fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = ((bytes[i + 1] as char).to_digit(16), (bytes[i + 2] as char).to_digit(16))
        {
            out.push(((hi << 4) | lo) as u8);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Parses a toast `<image src="..."/>` into a safe local Windows file path (`C:\...`).
/// Rejects remote URLs, UNC network paths, control characters, and non-local schemes (`ms-appx:`).
pub fn parse_local_image_src(src: &str) -> Option<PathBuf> {
    let s = src.trim();
    if s.is_empty() || s.chars().any(char::is_control) {
        return None;
    }
    let path_str = if let Some(rest) = s.strip_prefix("file:///").or_else(|| s.strip_prefix("FILE:///")) {
        percent_decode(rest).replace('/', "\\")
    } else if let Some(rest) = s.strip_prefix("file://").or_else(|| s.strip_prefix("FILE://")) {
        // Only allow `file://localhost/C:/...` or `file://C:/...`; reject UNC hostnames (`file://server/share`).
        let rest = rest.strip_prefix("localhost/").or_else(|| rest.strip_prefix("LOCALHOST/")).unwrap_or(rest);
        let decoded = percent_decode(rest).replace('/', "\\");
        let bytes = decoded.as_bytes();
        if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'\\' {
            return None;
        }
        decoded
    } else {
        let normalized = s.replace('/', "\\");
        let bytes = normalized.as_bytes();
        if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'\\' {
            return None;
        }
        normalized
    };
    // Final drive-letter local path guard: must be `X:\...` and must never traverse UNC or device namespaces.
    let bytes = path_str.as_bytes();
    if bytes.len() < 4 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || bytes[2] != b'\\' {
        return None;
    }
    Some(PathBuf::from(path_str))
}

/// Resolves a clean human-readable app display name from `<header title="..."/>` or `NotificationHandler.PrimaryId`.
pub fn resolve_app_name(primary_id: &str, header_title: Option<&str>) -> String {
    if let Some(title) = header_title.map(str::trim).filter(|s| !s.is_empty()) {
        return title.to_string();
    }
    let id = primary_id.trim();
    if id.is_empty() {
        return String::new();
    }
    // Check AppUserModelId registry DisplayName first for desktop apps that register one (e.g., HyperSnip, Electron apps).
    if let Some(reg_name) = registry_aumid_display_name(id) {
        return reg_name;
    }
    // Known-folder or full-path executable PrimaryId (e.g. `{7C5A40EF-...}/FanControl/FanControl.exe`).
    if id.contains('\\') || id.contains('/') {
        let leaf = id.rsplit(['\\', '/']).next().unwrap_or(id);
        let stem = leaf
            .strip_suffix(".exe")
            .or_else(|| leaf.strip_suffix(".EXE"))
            .unwrap_or(leaf)
            .trim();
        if !stem.is_empty() {
            return stem.to_string();
        }
    }
    // Packaged AUMID (`FamilyName!AppId`) or system ID -> reuse media app-name resolver.
    let from_media = crate::sysstatus::media::app_name(id);
    if !from_media.trim().is_empty() {
        return from_media;
    }
    id.to_string()
}

fn registry_aumid_display_name(app_id: &str) -> Option<String> {
    let trimmed = app_id.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    let subkey = trimmed.replace('\\', "/");
    let read_from = |root: &windows_registry::Key, prefix: &str| -> Option<String> {
        let key = root.open(&format!(r"{prefix}\{subkey}")).ok()?;
        let raw = key.get_string("DisplayName").ok()?;
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if trimmed.starts_with('@') {
            return crate::pkgverbs::load_indirect_string(trimmed).filter(|s| !s.trim().is_empty());
        }
        Some(trimmed.to_string())
    };
    read_from(windows_registry::CURRENT_USER, r"Software\Classes\AppUserModelId")
        .or_else(|| read_from(windows_registry::LOCAL_MACHINE, r"SOFTWARE\Classes\AppUserModelId"))
}

/// Extracts only the local hero/inline image path and inline action buttons from a raw toast XML
/// payload (used to enrich `UserNotificationListener` items in the Notifications panel).
pub fn parse_toast_extras_xml(payload: &[u8]) -> Option<ToastExtras> {
    let end = payload.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    let text = std::str::from_utf8(&payload[..end]).ok()?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text).trim();
    if text.is_empty() {
        return None;
    }
    let doc = roxmltree::Document::parse(text).ok()?;
    let root = doc.root_element();
    if !root.has_tag_name("toast") {
        return None;
    }
    let mut hero_image = None;
    if let Some(visual) = root.children().find(|n| n.is_element() && n.has_tag_name("visual")) {
        let bindings: Vec<_> = visual.children().filter(|n| n.is_element() && n.has_tag_name("binding")).collect();
        let binding = bindings
            .iter()
            .copied()
            .find(|b| b.attribute("template").is_some_and(|t| t.eq_ignore_ascii_case("ToastGeneric")))
            .or_else(|| bindings.first().copied());
        if let Some(binding) = binding {
            for node in binding.descendants().filter(|n| n.is_element() && n.has_tag_name("image")) {
                if node.attribute("placement").is_some_and(|p| p.trim().eq_ignore_ascii_case("appLogoOverride")) {
                    continue;
                }
                if let Some(src) = node.attribute("src")
                    && let Some(path) = parse_local_image_src(src)
                {
                    hero_image = Some(path);
                    break;
                }
            }
        }
    }
    let mut actions = Vec::new();
    if let Some(actions_el) = root.children().find(|n| n.is_element() && n.has_tag_name("actions")) {
        for act in actions_el.children().filter(|n| n.is_element() && n.has_tag_name("action")) {
            if actions.len() >= MAX_ACTIONS {
                break;
            }
            if act.attribute("placement").is_some_and(|p| p.eq_ignore_ascii_case("contextMenu")) {
                continue;
            }
            let content = act.attribute("content").unwrap_or_default().trim();
            if content.is_empty() || super::restext::is_reference(content) {
                continue;
            }
            let arguments = act.attribute("arguments").unwrap_or_default().to_string();
            let activation_type = parse_activation_type(act.attribute("activationType"));
            if activation_type == ActivationType::System && arguments.eq_ignore_ascii_case("dismiss") {
                continue;
            }
            actions.push(ToastAction {
                content: content.chars().take(40).collect(),
                arguments,
                activation_type,
            });
        }
    }
    (hero_image.is_some() || !actions.is_empty()).then_some(ToastExtras { hero_image, actions })
}

/// Parses a raw UTF-8 toast XML payload stored in `wpndatabase.db` into a [`RichToast`].
pub fn parse_rich_toast_xml(id: u32, arrival_ticks: i64, primary_id: &str, payload: &[u8]) -> Option<RichToast> {
    let end = payload.iter().rposition(|&b| b != 0).map_or(0, |i| i + 1);
    let text = std::str::from_utf8(&payload[..end]).ok()?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text).trim();
    if text.is_empty() {
        return None;
    }
    let doc = roxmltree::Document::parse(text).ok()?;
    let root = doc.root_element();
    if !root.has_tag_name("toast") {
        return None;
    }

    let duration_long = root.attribute("duration").is_some_and(|d| d.eq_ignore_ascii_case("long"));
    let scenario_long = root
        .attribute("scenario")
        .is_some_and(|s| s.eq_ignore_ascii_case("alarm") || s.eq_ignore_ascii_case("reminder") || s.eq_ignore_ascii_case("incomingCall"));
    let long_duration = duration_long || scenario_long;

    let header_title = root
        .children()
        .find(|n| n.is_element() && n.has_tag_name("header"))
        .and_then(|h| h.attribute("title"))
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let silent = root
        .children()
        .find(|n| n.is_element() && n.has_tag_name("audio"))
        .and_then(|a| a.attribute("silent"))
        .is_some_and(|v| v.eq_ignore_ascii_case("true"));

    let visual = root.children().find(|n| n.is_element() && n.has_tag_name("visual"))?;
    let bindings: Vec<_> = visual.children().filter(|n| n.is_element() && n.has_tag_name("binding")).collect();
    let binding = bindings
        .iter()
        .copied()
        .find(|b| b.attribute("template").is_some_and(|t| t.eq_ignore_ascii_case("ToastGeneric")))
        .or_else(|| bindings.first().copied())?;

    let mut raw_texts = Vec::new();
    let mut hero_image = None;
    let mut app_logo = None;

    for node in binding.descendants().filter(|n| n.is_element()) {
        if node.has_tag_name("text") {
            if node.attribute("placement").is_some_and(|p| p.eq_ignore_ascii_case("attribution")) {
                continue;
            }
            let content: String = node.children().filter(|c| c.is_text()).filter_map(|c| c.text()).collect();
            let trimmed = content.trim();
            if !trimmed.is_empty() && !super::restext::is_reference(trimmed) {
                raw_texts.push(trimmed.to_string());
            }
        } else if node.has_tag_name("image")
            && let Some(src) = node.attribute("src")
            && let Some(path) = parse_local_image_src(src)
        {
            match node.attribute("placement").map(str::trim) {
                Some(p) if p.eq_ignore_ascii_case("appLogoOverride") => {
                    if app_logo.is_none() {
                        app_logo = Some(path);
                    }
                }
                _ => {
                    if hero_image.is_none() {
                        hero_image = Some(path);
                    }
                }
            }
        }
    }

    let (title, body) = toast_texts(raw_texts)?;

    let mut actions = Vec::new();
    if let Some(actions_el) = root.children().find(|n| n.is_element() && n.has_tag_name("actions")) {
        for act in actions_el.children().filter(|n| n.is_element() && n.has_tag_name("action")) {
            if actions.len() >= MAX_ACTIONS {
                break;
            }
            if act.attribute("placement").is_some_and(|p| p.eq_ignore_ascii_case("contextMenu")) {
                continue;
            }
            let content = act.attribute("content").unwrap_or_default().trim();
            if content.is_empty() || super::restext::is_reference(content) {
                continue;
            }
            let arguments = act.attribute("arguments").unwrap_or_default().to_string();
            let activation_type = parse_activation_type(act.attribute("activationType"));
            // Skip redundant pure-dismiss system buttons since every Fluent banner already has a close button.
            if activation_type == ActivationType::System && arguments.eq_ignore_ascii_case("dismiss") {
                continue;
            }
            actions.push(ToastAction {
                content: content.chars().take(40).collect(),
                arguments,
                activation_type,
            });
        }
    }

    let created = if arrival_ticks > 0 { unix_from_ticks(arrival_ticks).max(0) } else { 0 };
    let app = resolve_app_name(primary_id, header_title);

    Some(RichToast {
        id,
        app_id: primary_id.trim().to_string(),
        app,
        title,
        body,
        created,
        hero_image,
        app_logo,
        actions,
        silent,
        long_duration,
    })
}

#[cfg(test)]
mod tests {
    use std::ffi::{CString, c_char, c_int, c_void};
    use std::path::PathBuf;

    use windows::Win32::System::LibraryLoader::GetProcAddress;
    use windows::core::{s, w};

    use super::{
        DbGuard, SQLITE_OK, parse_local_image_src, parse_rich_toast_xml, poll_from_db, resolve_app_name, sqlite_api,
    };
    use crate::toasts::activate::ActivationType;

    #[test]
    fn parses_hypersnip_toast_with_hero_image_and_silent_audio() {
        let xml = br#"<toast launch="hypersnip:snip/1798385999738"><visual><binding template="ToastGeneric"><text>Copied to the clipboard</text><text>1920 x 1080</text><text>Click to draw on it or save it</text><image src="file:///C:/Users/DHO~1/AppData/Local/Temp/HyperSnip/snips/1798385999738.png"/></binding></visual><audio silent="true"/></toast>"#;
        let t = parse_rich_toast_xml(14365, 134428595997441237, "HyperSnip", xml).expect("valid HyperSnip toast");
        assert_eq!(t.id, 14365);
        assert_eq!(t.app_id, "HyperSnip");
        assert_eq!(t.title, "Copied to the clipboard");
        assert_eq!(t.body, "1920 x 1080\nClick to draw on it or save it");
        assert!(t.silent);
        assert!(!t.long_duration);
        assert_eq!(
            t.hero_image,
            Some(PathBuf::from(r"C:\Users\DHO~1\AppData\Local\Temp\HyperSnip\snips\1798385999738.png"))
        );
        assert_eq!(t.app_logo, None);
        // Privacy check: Debug formatting must not leak text or paths.
        let dbg = format!("{t:?}");
        assert!(!dbg.contains("Copied"), "{dbg}");
        assert!(!dbg.contains("HyperSnip"), "{dbg}");
    }

    #[test]
    fn parses_legacy_toast_text02_and_action_buttons_filtering_context_menu_and_dismiss() {
        let xml = br#"<toast><visual><binding template="ToastText02"><text id="1">Build complete</text><text id="2">Your script finished.</text></binding></visual></toast>"#;
        let t = parse_rich_toast_xml(14364, 0, "Windows PowerShell", xml).expect("ToastText02 supported");
        assert_eq!(t.app, "Windows PowerShell");
        assert_eq!(t.title, "Build complete");
        assert_eq!(t.body, "Your script finished.");
        assert!(!t.silent);

        let with_actions = br#"<toast duration="long"><header title="Windows Security"/><visual><binding template="ToastGeneric"><text>Threat found</text><text>Action needed</text><image placement="appLogoOverride" src="file:///C:/Icons/my%20shield.png"/></binding></visual><actions><action activationType="protocol" placement="contextMenu" arguments="windowsdefender://settings" content="Settings"/><action activationType="protocol" arguments="windowsdefender://threat" content="Review"/><action activationType="system" arguments="dismiss" content="Dismiss"/><action activationType="background" arguments="quarantine=1" content="Quarantine"/></actions></toast>"#;
        let t2 = parse_rich_toast_xml(14356, 0, "Windows.Defender.SecurityCenter", with_actions).unwrap();
        assert_eq!(t2.app, "Windows Security");
        assert!(t2.long_duration);
        assert_eq!(t2.app_logo, Some(PathBuf::from(r"C:\Icons\my shield.png")));
        assert_eq!(t2.actions.len(), 2);
        assert_eq!(t2.actions[0].content, "Review");
        assert_eq!(t2.actions[0].activation_type, ActivationType::Protocol);
        assert_eq!(t2.actions[1].content, "Quarantine");
        assert_eq!(t2.actions[1].activation_type, ActivationType::Background);
    }

    #[test]
    fn local_image_src_accepts_local_files_and_rejects_remote_or_unc() {
        assert_eq!(
            parse_local_image_src("file:///C:/Temp/shot%201.png"),
            Some(PathBuf::from(r"C:\Temp\shot 1.png"))
        );
        assert_eq!(parse_local_image_src(r"D:\shots\a.jpg"), Some(PathBuf::from(r"D:\shots\a.jpg")));
        assert_eq!(parse_local_image_src("https://evil.example/x.png"), None);
        assert_eq!(parse_local_image_src("ms-appx:///Assets/Logo.png"), None);
        assert_eq!(parse_local_image_src(r"\\server\share\x.png"), None);
        assert_eq!(parse_local_image_src("file://server/share/x.png"), None);
    }

    #[test]
    fn app_name_resolves_exe_paths_and_header_titles() {
        assert_eq!(resolve_app_name("Windows.Defender.SecurityCenter", Some("Windows Security")), "Windows Security");
        assert_eq!(
            resolve_app_name("{7C5A40EF-A0FB-4BFC-874A-C0F2E0B9FA8E}/FanControl/FanControl.exe", None),
            "FanControl"
        );
        assert_eq!(resolve_app_name("Windows PowerShell", None), "Windows PowerShell");
    }

    #[test]
    fn polls_only_toasts_newer_than_since_id_from_sqlite_readonly() {
        type FnExec = unsafe extern "system" fn(*mut c_void, *const c_char, *mut c_void, *mut c_void, *mut *mut c_char) -> c_int;
        const SQLITE_OPEN_READWRITE: c_int = 2;
        const SQLITE_OPEN_CREATE: c_int = 4;

        struct FileGuard(PathBuf);
        impl Drop for FileGuard {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }

        let api = sqlite_api().expect("winsqlite3.dll");
        let dll = unsafe { crate::load_system_dll(w!("winsqlite3.dll")).expect("winsqlite3.dll") };
        let exec: FnExec = unsafe { std::mem::transmute(GetProcAddress(dll, s!("sqlite3_exec")).expect("sqlite3_exec")) };

        let db_path = std::env::temp_dir().join(format!("rf-toast-db-poll-test-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&db_path);
        let _guard = FileGuard(db_path.clone());

        let path_c = CString::new(db_path.to_str().unwrap()).unwrap();
        let mut db = std::ptr::null_mut();
        assert_eq!(
            unsafe { (api.open_v2)(path_c.as_ptr(), &mut db, SQLITE_OPEN_READWRITE | SQLITE_OPEN_CREATE, std::ptr::null()) },
            SQLITE_OK
        );
        {
            let guard = DbGuard { api, db };
            let sql = CString::new(
                "CREATE TABLE NotificationHandler (RecordId INTEGER PRIMARY KEY, PrimaryId TEXT);\
                 CREATE TABLE Notification (Id INTEGER PRIMARY KEY, HandlerId INTEGER, Type TEXT, ArrivalTime INTEGER, Payload BLOB);\
                 INSERT INTO NotificationHandler VALUES (1, 'Windows PowerShell');\
                 INSERT INTO Notification VALUES (10, 1, 'toast', 0, CAST('<toast><visual><binding template=\"ToastText02\"><text id=\"1\">Old</text><text id=\"2\">Seen</text></binding></visual></toast>' AS BLOB));\
                 INSERT INTO Notification VALUES (11, 1, 'toast', 0, CAST('<toast><visual><binding template=\"ToastText02\"><text id=\"1\">New 1</text><text id=\"2\">Body 1</text></binding></visual></toast>' AS BLOB));\
                 INSERT INTO Notification VALUES (12, 1, 'tile', 0, CAST('<toast><visual><binding template=\"ToastGeneric\"><text>Ignored</text></binding></visual></toast>' AS BLOB));\
                 INSERT INTO Notification VALUES (13, 1, 'toast', 0, CAST('<toast><visual><binding template=\"ToastText02\"><text id=\"1\">New 2</text><text id=\"2\">Body 2</text></binding></visual></toast>' AS BLOB));",
            )
            .unwrap();
            assert_eq!(
                unsafe { exec(guard.db, sql.as_ptr(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) },
                SQLITE_OK
            );
        }

        let res = poll_from_db(&db_path, 10).expect("poll succeeded");
        assert_eq!(res.status.max_id, 13);
        assert_eq!(res.status.count, 3);
        assert_eq!(res.arrived.len(), 2);
        assert_eq!(res.arrived[0].id, 11);
        assert_eq!(res.arrived[0].title, "New 1");
        assert_eq!(res.arrived[1].id, 13);
        assert_eq!(res.arrived[1].title, "New 2");

        // Polling again at max_id returns empty arrived list immediately.
        let res2 = poll_from_db(&db_path, 13).expect("second poll");
        assert!(res2.arrived.is_empty());

        // Extras XML parsing extracts hero image and actions while ignoring appLogoOverride & dismiss.
        let xml = br#"<toast><visual><binding template="ToastGeneric"><text>Snip</text><image placement="appLogoOverride" src="file:///C:/Icons/a.png"/><image src="file:///C:/Temp/shot.png"/></binding></visual><actions><action activationType="protocol" arguments="app:open" content="Open"/><action activationType="system" arguments="dismiss" content="Dismiss"/></actions></toast>"#;
        let extras = super::parse_toast_extras_xml(xml).expect("extras parsed");
        assert_eq!(extras.hero_image, Some(PathBuf::from(r"C:\Temp\shot.png")));
        assert_eq!(extras.actions.len(), 1);
        assert_eq!(extras.actions[0].content, "Open");
        let dbg = format!("{extras:?}");
        assert!(!dbg.contains("shot.png") && !dbg.contains("Open"), "privacy: {dbg}");
    }
}
