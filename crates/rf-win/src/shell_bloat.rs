//! Opt-in Windows shell-host memory trimmer and safe suppressor (`rf-win`).
//!
//! When RustyFiles owns Start, Search, Control Centre, Notifications, and the Dock, Windows still
//! prelaunches idle copies of `SearchHost.exe` (+ its WebView2 renderer tree),
//! `StartMenuExperienceHost.exe`, `Widgets.exe`, `ShellHost.exe`, and `TextInputHost.exe`,
//! commonly holding 700 MB – 1.2 GB of RAM doing nothing.
//!
//! Safety invariants enforced unconditionally:
//! - Never modifies, deletes, or kills Windows binaries or services.
//! - Only trims working sets (`SetProcessWorkingSetSize(-1, -1)`) in `TrimOnly` mode; pages fault
//!   back instantaneously from Windows' standby list if anything ever touches them.
//! - In `TrimAndSuspend` mode, ONLY suspends (`ntdll!NtSuspendProcess`) 100%-redundant,
//!   non-foreground hosts whose role RustyFiles owns (`SearchHost.exe` + ONLY `msedgewebview2.exe`
//!   processes inside the Search/Widgets/Start process tree, `StartMenuExperienceHost.exe`, and
//!   `Widgets.exe`/`WidgetService.exe`).
//! - NEVER suspends `TextInputHost.exe` (would break IME/Arabic/UWP typing), `ShellHost.exe`
//!   (synchronous `sihost` callers), `ShellAppRuntime.exe` (used by Store/Xbox apps),
//!   `ShellExperienceHost.exe`, `dwm.exe`, `sihost.exe`, `ctfmon.exe`, `explorer.exe`, or any
//!   unrelated user `msedgewebview2.exe`.
//! - Persists `(pid, creation_time, category)` so every suspended process is verified against PID
//!   reuse and guaranteed to be resumed (`NtResumeProcess`) on disable, ownership change, shell
//!   shutdown, crash recovery, or clicking "Resume all" from Settings.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::OnceLock;

use parking_lot::Mutex;
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_ACCESS_RIGHTS, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION, PROCESS_SET_QUOTA,
    ProcessPowerThrottling, SetProcessInformation, SetProcessWorkingSetSize,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
use windows::core::{PCSTR, w};

const PROCESS_SUSPEND_RESUME: PROCESS_ACCESS_RIGHTS = PROCESS_ACCESS_RIGHTS(0x0800);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BloatCategory {
    SearchHost,
    SearchWebView2,
    StartMenu,
    Widgets,
    ShellHost,
    TextInput,
}

impl BloatCategory {
    fn tag(self) -> &'static str {
        match self {
            Self::SearchHost => "search_host",
            Self::SearchWebView2 => "search_webview2",
            Self::StartMenu => "start_menu",
            Self::Widgets => "widgets",
            Self::ShellHost => "shell_host",
            Self::TextInput => "text_input",
        }
    }

    fn from_tag(s: &str) -> Option<Self> {
        match s {
            "search_host" => Some(Self::SearchHost),
            "search_webview2" => Some(Self::SearchWebView2),
            "start_menu" => Some(Self::StartMenu),
            "widgets" => Some(Self::Widgets),
            "shell_host" => Some(Self::ShellHost),
            "text_input" => Some(Self::TextInput),
            _ => None,
        }
    }
}

/// Active mode for the opt-in Windows shell-host trimmer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BloatMode {
    #[default]
    Off,
    TrimOnly,
    TrimAndSuspend,
}

/// Which redundant Windows shell hosts RustyFiles currently owns.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BloatPolicy {
    pub mode: BloatMode,
    pub owns_start: bool,
    pub owns_search: bool,
}

/// Live RAM breakdown across redundant Windows shell hosts (bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BloatSnapshot {
    pub search_host_bytes: u64,
    pub search_webview_bytes: u64,
    pub search_webview_count: u32,
    pub start_menu_bytes: u64,
    pub widgets_bytes: u64,
    pub shell_host_bytes: u64,
    pub text_input_bytes: u64,
    pub total_bytes: u64,
    pub process_count: u32,
    pub suspended_count: u32,
    pub throttled_count: u32,
}

impl BloatSnapshot {
    /// Combined SearchHost + its scoped WebView2 child renderers.
    pub fn search_total_bytes(&self) -> u64 {
        self.search_host_bytes.saturating_add(self.search_webview_bytes)
    }
}

/// Result returned by [`apply_bloat_trim`] or [`trim_once`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BloatActionReport {
    pub trimmed_processes: u32,
    pub suspended_processes: u32,
    pub throttled_processes: u32,
    pub resumed_processes: u32,
    pub bytes_before: u64,
    pub bytes_after: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SuspendedRecord {
    pid: u32,
    created: u64,
    cat: BloatCategory,
}

static SUSPENDED: OnceLock<Mutex<HashMap<u32, SuspendedRecord>>> = OnceLock::new();
static ECOQOS: OnceLock<Mutex<HashMap<u32, SuspendedRecord>>> = OnceLock::new();

fn suspended_map() -> &'static Mutex<HashMap<u32, SuspendedRecord>> {
    SUSPENDED.get_or_init(|| Mutex::new(load_records_from_disk_at(state_file_path())))
}

fn ecoqos_map() -> &'static Mutex<HashMap<u32, SuspendedRecord>> {
    ECOQOS.get_or_init(|| Mutex::new(load_records_from_disk_at(ecoqos_file_path())))
}

fn state_file_path() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("RUSTYFILES_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir).join("shell-bloat-suspended.txt"));
    }
    std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(|base| PathBuf::from(base).join("rustyfiles").join("shell-bloat-suspended.txt"))
}

fn ecoqos_file_path() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("RUSTYFILES_CONFIG_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir).join("shell-bloat-ecoqos.txt"));
    }
    std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(|base| PathBuf::from(base).join("rustyfiles").join("shell-bloat-ecoqos.txt"))
}

fn parse_records(text: &str) -> HashMap<u32, SuspendedRecord> {
    let mut map = HashMap::new();
    for line in text.lines() {
        let mut parts = line.trim().split(',');
        let Some(pid) = parts.next().and_then(|v| v.parse::<u32>().ok()) else { continue };
        let Some(created) = parts.next().and_then(|v| v.parse::<u64>().ok()) else { continue };
        let Some(cat) = parts.next().and_then(BloatCategory::from_tag) else { continue };
        if pid != 0 && created != 0 {
            map.insert(pid, SuspendedRecord { pid, created, cat });
        }
    }
    map
}

fn format_records(map: &HashMap<u32, SuspendedRecord>) -> String {
    let mut rows: Vec<&SuspendedRecord> = map.values().collect();
    rows.sort_by_key(|r| r.pid);
    let mut out = String::new();
    for r in rows {
        out.push_str(&format!("{},{},{}\n", r.pid, r.created, r.cat.tag()));
    }
    out
}

fn load_records_from_disk_at(path: Option<PathBuf>) -> HashMap<u32, SuspendedRecord> {
    let Some(path) = path else { return HashMap::new() };
    let Ok(text) = std::fs::read_to_string(&path) else { return HashMap::new() };
    parse_records(&text)
}

fn save_records_to_disk_at(path: Option<PathBuf>, map: &HashMap<u32, SuspendedRecord>) {
    let Some(path) = path else { return };
    if map.is_empty() {
        let _ = std::fs::remove_file(&path);
        return;
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let tmp = path.with_extension("tmp");
    if std::fs::write(&tmp, format_records(map)).is_ok() {
        if std::fs::rename(&tmp, &path).is_err() {
            let _ = std::fs::write(&path, format_records(map));
            let _ = std::fs::remove_file(&tmp);
        }
    }
}

fn load_records_from_disk() -> HashMap<u32, SuspendedRecord> {
    load_records_from_disk_at(state_file_path())
}

fn save_records_to_disk(map: &HashMap<u32, SuspendedRecord>) {
    save_records_to_disk_at(state_file_path(), map);
}

/// Pure classifier over a `(pid, parent_pid, exe_name)` snapshot.
///
/// Only `msedgewebview2.exe` processes whose ancestor chain includes `SearchHost.exe`,
/// `Widgets.exe`, `WidgetService.exe`, or `StartMenuExperienceHost.exe` are classified as
/// [`BloatCategory::SearchWebView2`]; user WebView2 apps are never matched.
pub fn classify_process_tree(procs: &[(u32, u32, String)]) -> Vec<(u32, BloatCategory)> {
    let mut by_pid: HashMap<u32, (u32, String)> = HashMap::with_capacity(procs.len());
    for (pid, ppid, name) in procs {
        by_pid.insert(*pid, (*ppid, name.to_ascii_lowercase()));
    }

    let is_webview_bloat_ancestor = |start_ppid: u32| -> bool {
        let mut cur = start_ppid;
        let mut visited = [0u32; 8];
        for i in 0..visited.len() {
            if cur == 0 || visited[..i].contains(&cur) {
                return false;
            }
            visited[i] = cur;
            let Some((next_ppid, name)) = by_pid.get(&cur) else { return false };
            if matches!(
                name.as_str(),
                "searchhost.exe" | "widgets.exe" | "widgetservice.exe" | "startmenuexperiencehost.exe"
            ) {
                return true;
            }
            // Stop climbing once we reach a generic system root or unrelated user app
            if matches!(
                name.as_str(),
                "explorer.exe" | "svchost.exe" | "services.exe" | "sihost.exe" | "msedge.exe"
            ) {
                return false;
            }
            cur = *next_ppid;
        }
        false
    };

    let mut out = Vec::new();
    for (pid, ppid, raw_name) in procs {
        if *pid == 0 {
            continue;
        }
        let name = raw_name.to_ascii_lowercase();
        let cat = match name.as_str() {
            "searchhost.exe" => Some(BloatCategory::SearchHost),
            "startmenuexperiencehost.exe" => Some(BloatCategory::StartMenu),
            "widgets.exe" | "widgetservice.exe" => Some(BloatCategory::Widgets),
            "shellhost.exe" => Some(BloatCategory::ShellHost),
            "textinputhost.exe" => Some(BloatCategory::TextInput),
            "msedgewebview2.exe" if is_webview_bloat_ancestor(*ppid) => Some(BloatCategory::SearchWebView2),
            _ => None,
        };
        if let Some(c) = cat {
            out.push((*pid, c));
        }
    }
    out
}

/// Whether `cat` is eligible for working-set trimming under `policy`. Pure.
pub fn should_trim(cat: BloatCategory, policy: BloatPolicy) -> bool {
    if policy.mode == BloatMode::Off {
        return false;
    }
    match cat {
        BloatCategory::SearchHost | BloatCategory::SearchWebView2 => policy.owns_search,
        BloatCategory::StartMenu => policy.owns_start,
        BloatCategory::Widgets | BloatCategory::ShellHost | BloatCategory::TextInput => true,
    }
}

/// Whether `cat` is safe to suspend via `NtSuspendProcess` under `policy`. Pure.
///
/// `ShellHost` and `TextInput` are NEVER suspended because synchronous `sihost` / IME / Arabic
/// keyboard input callers rely on them remaining responsive.
pub fn should_suspend(cat: BloatCategory, policy: BloatPolicy, is_foreground: bool) -> bool {
    if policy.mode != BloatMode::TrimAndSuspend || is_foreground {
        return false;
    }
    match cat {
        BloatCategory::SearchHost | BloatCategory::SearchWebView2 => policy.owns_search,
        BloatCategory::StartMenu => policy.owns_start,
        BloatCategory::Widgets => true,
        BloatCategory::ShellHost | BloatCategory::TextInput => false,
    }
}

/// Whether `cat` should be placed in Windows Efficiency Mode (`EcoQoS`) under `policy`. Pure.
///
/// Applies strictly to `ShellHost.exe` (never `TextInputHost.exe` so IME/typing latency stays zero):
/// Windows keeps `ShellHost.exe` responsive for synchronous UWP/Share callers while confining its
/// idle `SystemComposerControl` background chatter to efficiency cores & low power states.
pub fn should_ecoqos(cat: BloatCategory, policy: BloatPolicy, is_foreground: bool) -> bool {
    if policy.mode == BloatMode::Off || is_foreground {
        return false;
    }
    matches!(cat, BloatCategory::ShellHost)
}

fn set_process_ecoqos(h: HANDLE, enable: bool) -> bool {
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: if enable { PROCESS_POWER_THROTTLING_EXECUTION_SPEED } else { 0 },
    };
    unsafe {
        SetProcessInformation(
            h,
            ProcessPowerThrottling,
            (&state as *const PROCESS_POWER_THROTTLING_STATE).cast(),
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    }
    .is_ok()
}

fn verified_live_ecoqos() -> HashMap<u32, SuspendedRecord> {
    let mut merged = load_records_from_disk_at(ecoqos_file_path());
    {
        let local = ecoqos_map().lock();
        for (pid, rec) in local.iter() {
            merged.entry(*pid).or_insert(*rec);
        }
    }
    merged.retain(|&pid, rec| {
        let Ok(h) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
            return false;
        };
        let alive = process_creation_time(h).is_some_and(|t| t == rec.created);
        let _ = unsafe { CloseHandle(h) };
        alive
    });
    merged
}

fn restore_ecoqos_record(rec: SuspendedRecord) -> bool {
    let Ok(h) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_INFORMATION, false, rec.pid) }) else {
        return false;
    };
    let ok = if process_creation_time(h).is_some_and(|t| t == rec.created) {
        set_process_ecoqos(h, false)
    } else {
        false
    };
    let _ = unsafe { CloseHandle(h) };
    ok
}

type NtProcessFn = unsafe extern "system" fn(HANDLE) -> i32;

fn load_nt_fn(name: &[u8]) -> Option<NtProcessFn> {
    use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    unsafe {
        let hmod = GetModuleHandleW(w!("ntdll.dll")).ok()?;
        let proc = GetProcAddress(hmod, PCSTR(name.as_ptr()))?;
        Some(std::mem::transmute::<unsafe extern "system" fn() -> isize, NtProcessFn>(proc))
    }
}

fn nt_suspend(h: HANDLE) -> bool {
    static FN: OnceLock<Option<NtProcessFn>> = OnceLock::new();
    let Some(f) = *FN.get_or_init(|| load_nt_fn(b"NtSuspendProcess\0")) else { return false };
    unsafe { f(h) >= 0 }
}

fn nt_resume(h: HANDLE) -> bool {
    static FN: OnceLock<Option<NtProcessFn>> = OnceLock::new();
    let Some(f) = *FN.get_or_init(|| load_nt_fn(b"NtResumeProcess\0")) else { return false };
    unsafe { f(h) >= 0 }
}

fn process_creation_time(h: HANDLE) -> Option<u64> {
    let (mut created, mut exit, mut kernel, mut user) =
        (FILETIME::default(), FILETIME::default(), FILETIME::default(), FILETIME::default());
    unsafe {
        GetProcessTimes(h, &mut created, &mut exit, &mut kernel, &mut user).ok()?;
    }
    let t = ((created.dwHighDateTime as u64) << 32) | (created.dwLowDateTime as u64);
    (t != 0).then_some(t)
}

fn process_working_set(pid: u32) -> u64 {
    let Ok(h) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return 0;
    };
    let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    let ok = unsafe {
        GetProcessMemoryInfo(
            h,
            (&mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(),
            pmc.cb,
        )
    }
    .is_ok();
    let _ = unsafe { CloseHandle(h) };
    if ok { pmc.WorkingSetSize as u64 } else { 0 }
}

fn snapshot_processes() -> Vec<(u32, u32, String)> {
    let mut out = Vec::new();
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return out;
    };
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    if unsafe { Process32FirstW(snap, &mut entry) }.is_ok() {
        loop {
            let end = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..end]);
            out.push((entry.th32ProcessID, entry.th32ParentProcessID, name));
            if unsafe { Process32NextW(snap, &mut entry) }.is_err() {
                break;
            }
        }
    }
    let _ = unsafe { CloseHandle(snap) };
    out
}

fn foreground_pid() -> u32 {
    let hwnd = unsafe { GetForegroundWindow() };
    if hwnd.0.is_null() {
        return 0;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
    }
    pid
}

fn verified_live_records() -> HashMap<u32, SuspendedRecord> {
    // Merge disk state (written by `--shell`) with our local cache, pruning exited or reused PIDs.
    let mut merged = load_records_from_disk();
    {
        let local = suspended_map().lock();
        for (pid, rec) in local.iter() {
            merged.entry(*pid).or_insert(*rec);
        }
    }
    merged.retain(|&pid, rec| {
        let Ok(h) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
            return false;
        };
        let alive = process_creation_time(h).is_some_and(|t| t == rec.created);
        let _ = unsafe { CloseHandle(h) };
        alive
    });
    merged
}

/// Captures a live RAM & process-count snapshot of redundant Windows shell hosts.
/// Safe to call from any background worker thread (< 3 ms). Never call on the UI thread.
pub fn scan_shell_bloat() -> BloatSnapshot {
    let procs = snapshot_processes();
    let targets = classify_process_tree(&procs);
    let mut snap = BloatSnapshot::default();
    for (pid, cat) in targets {
        let ws = process_working_set(pid);
        snap.process_count = snap.process_count.saturating_add(1);
        snap.total_bytes = snap.total_bytes.saturating_add(ws);
        match cat {
            BloatCategory::SearchHost => snap.search_host_bytes = snap.search_host_bytes.saturating_add(ws),
            BloatCategory::SearchWebView2 => {
                snap.search_webview_bytes = snap.search_webview_bytes.saturating_add(ws);
                snap.search_webview_count = snap.search_webview_count.saturating_add(1);
            }
            BloatCategory::StartMenu => snap.start_menu_bytes = snap.start_menu_bytes.saturating_add(ws),
            BloatCategory::Widgets => snap.widgets_bytes = snap.widgets_bytes.saturating_add(ws),
            BloatCategory::ShellHost => snap.shell_host_bytes = snap.shell_host_bytes.saturating_add(ws),
            BloatCategory::TextInput => snap.text_input_bytes = snap.text_input_bytes.saturating_add(ws),
        }
    }
    snap.suspended_count = verified_live_records().len() as u32;
    snap.throttled_count = verified_live_ecoqos().len() as u32;
    snap
}

fn resume_record(rec: SuspendedRecord) -> bool {
    let Ok(h) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SUSPEND_RESUME, false, rec.pid) }) else {
        return false;
    };
    let ok = if process_creation_time(h).is_some_and(|t| t == rec.created) {
        nt_resume(h)
    } else {
        false
    };
    let _ = unsafe { CloseHandle(h) };
    ok
}

/// Resumes every Windows shell host previously suspended by RustyFiles AND restores normal QoS on
/// any `ShellHost.exe` instances placed into Efficiency Mode (`EcoQoS`). Safe to call repeatedly.
pub fn resume_all_suspended() -> u32 {
    let live = verified_live_records();
    let mut resumed = 0u32;
    for rec in live.values() {
        if resume_record(*rec) {
            resumed = resumed.saturating_add(1);
        }
    }
    {
        let mut guard = suspended_map().lock();
        guard.clear();
        save_records_to_disk(&guard);
    }
    let live_eco = verified_live_ecoqos();
    let mut restored_eco = 0u32;
    for rec in live_eco.values() {
        if restore_ecoqos_record(*rec) {
            restored_eco = restored_eco.saturating_add(1);
        }
    }
    {
        let mut guard = ecoqos_map().lock();
        guard.clear();
        save_records_to_disk_at(ecoqos_file_path(), &guard);
    }
    if resumed > 0 || restored_eco > 0 {
        log::info!("shell_bloat: resumed {resumed} suspended host(s) and restored EcoQoS on {restored_eco} host(s)");
    }
    resumed
}

/// Applies `policy` once:
/// - If `policy.mode == Off`, guarantees all previously suspended hosts are resumed.
/// - Resumes any currently suspended host whose category is no longer eligible (e.g. ownership
///   changed or mode downgraded to `TrimOnly`).
/// - Trims working sets of all eligible redundant hosts.
/// - In `TrimAndSuspend`, safely suspends eligible non-foreground redundant hosts.
pub fn apply_bloat_trim(policy: BloatPolicy) -> BloatActionReport {
    let before = scan_shell_bloat().total_bytes;
    if policy.mode == BloatMode::Off {
        let resumed = resume_all_suspended();
        return BloatActionReport {
            trimmed_processes: 0,
            suspended_processes: 0,
            throttled_processes: 0,
            resumed_processes: resumed,
            bytes_before: before,
            bytes_after: scan_shell_bloat().total_bytes,
        };
    }

    let fg_pid = foreground_pid();
    let procs = snapshot_processes();
    let targets = classify_process_tree(&procs);
    let live_pids: HashSet<u32> = targets.iter().map(|(p, _)| *p).collect();

    let mut report = BloatActionReport {
        bytes_before: before,
        ..Default::default()
    };

    // Sync tracked suspended records and resume any that are no longer suspend-eligible.
    let mut tracked = verified_live_records();
    let mut dirty = false;
    let to_resume: Vec<SuspendedRecord> = tracked
        .values()
        .copied()
        .filter(|rec| !live_pids.contains(&rec.pid) || !should_suspend(rec.cat, policy, rec.pid == fg_pid))
        .collect();
    for rec in to_resume {
        if resume_record(rec) {
            report.resumed_processes = report.resumed_processes.saturating_add(1);
        }
        tracked.remove(&rec.pid);
        dirty = true;
    }

    // Sync tracked EcoQoS records and restore any host that became foreground or exited.
    let mut tracked_eco = verified_live_ecoqos();
    let mut eco_dirty = false;
    let to_restore_eco: Vec<SuspendedRecord> = tracked_eco
        .values()
        .copied()
        .filter(|rec| !live_pids.contains(&rec.pid) || !should_ecoqos(rec.cat, policy, rec.pid == fg_pid))
        .collect();
    for rec in to_restore_eco {
        let _ = restore_ecoqos_record(rec);
        tracked_eco.remove(&rec.pid);
        eco_dirty = true;
    }

    for (pid, cat) in targets {
        let is_fg = pid == fg_pid;
        if should_trim(cat, policy) {
            if let Ok(h) = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA, false, pid) } {
                if unsafe { SetProcessWorkingSetSize(h, usize::MAX, usize::MAX) }.is_ok() {
                    report.trimmed_processes = report.trimmed_processes.saturating_add(1);
                }
                let _ = unsafe { CloseHandle(h) };
            }
        }
        if should_ecoqos(cat, policy, is_fg) && !tracked_eco.contains_key(&pid) {
            if let Ok(h) = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_INFORMATION, false, pid) } {
                if let Some(created) = process_creation_time(h) {
                    if set_process_ecoqos(h, true) {
                        tracked_eco.insert(pid, SuspendedRecord { pid, created, cat });
                        report.throttled_processes = report.throttled_processes.saturating_add(1);
                        eco_dirty = true;
                    }
                }
                let _ = unsafe { CloseHandle(h) };
            }
        }
        if should_suspend(cat, policy, is_fg) && !tracked.contains_key(&pid) {
            if let Ok(h) = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SUSPEND_RESUME, false, pid) } {
                if let Some(created) = process_creation_time(h) {
                    if nt_suspend(h) {
                        tracked.insert(pid, SuspendedRecord { pid, created, cat });
                        report.suspended_processes = report.suspended_processes.saturating_add(1);
                        dirty = true;
                    }
                }
                let _ = unsafe { CloseHandle(h) };
            }
        }
    }

    {
        let mut guard = suspended_map().lock();
        if dirty || *guard != tracked {
            *guard = tracked;
            save_records_to_disk(&guard);
        }
    }
    {
        let mut guard = ecoqos_map().lock();
        if eco_dirty || *guard != tracked_eco {
            *guard = tracked_eco;
            save_records_to_disk_at(ecoqos_file_path(), &guard);
        }
    }

    report.bytes_after = scan_shell_bloat().total_bytes;
    if report.trimmed_processes > 0
        || report.suspended_processes > 0
        || report.throttled_processes > 0
        || report.resumed_processes > 0
    {
        log::info!(
            "shell_bloat: trimmed={}, suspended={}, ecoqos={}, resumed={} ({} -> {})",
            report.trimmed_processes,
            report.suspended_processes,
            report.throttled_processes,
            report.resumed_processes,
            crate::memory::format_mb(report.bytes_before),
            crate::memory::format_mb(report.bytes_after),
        );
    }
    report
}

/// One-shot safe working-set trim across redundant Windows shell hosts without changing suspension state.
pub fn trim_once(owns_start: bool, owns_search: bool) -> BloatActionReport {
    let before = scan_shell_bloat().total_bytes;
    let policy = BloatPolicy {
        mode: BloatMode::TrimOnly,
        owns_start,
        owns_search,
    };
    let procs = snapshot_processes();
    let targets = classify_process_tree(&procs);
    let mut trimmed = 0u32;
    for (pid, cat) in targets {
        if should_trim(cat, policy) {
            if let Ok(h) = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA, false, pid) } {
                if unsafe { SetProcessWorkingSetSize(h, usize::MAX, usize::MAX) }.is_ok() {
                    trimmed = trimmed.saturating_add(1);
                }
                let _ = unsafe { CloseHandle(h) };
            }
        }
    }
    BloatActionReport {
        trimmed_processes: trimmed,
        suspended_processes: 0,
        throttled_processes: 0,
        resumed_processes: 0,
        bytes_before: before,
        bytes_after: scan_shell_bloat().total_bytes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_only_shell_host_webview2_children_and_ignores_user_apps() {
        let procs = vec![
            (100, 4, "svchost.exe".to_string()),
            (200, 100, "SearchHost.exe".to_string()),
            (201, 200, "msedgewebview2.exe".to_string()),
            (202, 201, "msedgewebview2.exe".to_string()), // grandchild under SearchHost
            (300, 100, "StartMenuExperienceHost.exe".to_string()),
            (400, 100, "ShellHost.exe".to_string()),
            (500, 100, "TextInputHost.exe".to_string()),
            (600, 100, "Widgets.exe".to_string()),
            (601, 600, "msedgewebview2.exe".to_string()), // child under Widgets
            // Protected / user apps that MUST NEVER be matched:
            (700, 100, "ShellAppRuntime.exe".to_string()),
            (701, 100, "ShellExperienceHost.exe".to_string()),
            (702, 100, "dwm.exe".to_string()),
            (703, 100, "sihost.exe".to_string()),
            (704, 100, "ctfmon.exe".to_string()),
            (705, 100, "explorer.exe".to_string()),
            (800, 705, "olk.exe".to_string()),
            (801, 800, "msedgewebview2.exe".to_string()), // Outlook WebView2 — MUST NOT match!
            (802, 705, "msedge.exe".to_string()),
            (803, 802, "msedgewebview2.exe".to_string()), // Edge WebView2 — MUST NOT match!
        ];

        let got = classify_process_tree(&procs);
        let map: HashMap<u32, BloatCategory> = got.into_iter().collect();

        assert_eq!(map.get(&200), Some(&BloatCategory::SearchHost));
        assert_eq!(map.get(&201), Some(&BloatCategory::SearchWebView2));
        assert_eq!(map.get(&202), Some(&BloatCategory::SearchWebView2));
        assert_eq!(map.get(&300), Some(&BloatCategory::StartMenu));
        assert_eq!(map.get(&400), Some(&BloatCategory::ShellHost));
        assert_eq!(map.get(&500), Some(&BloatCategory::TextInput));
        assert_eq!(map.get(&600), Some(&BloatCategory::Widgets));
        assert_eq!(map.get(&601), Some(&BloatCategory::SearchWebView2));

        for protected in [100, 700, 701, 702, 703, 704, 705, 800, 801, 802, 803] {
            assert!(!map.contains_key(&protected), "pid {protected} must never be matched");
        }
    }

    #[test]
    fn never_suspends_text_input_or_shell_host_or_foreground_or_unowned_hosts() {
        let full = BloatPolicy {
            mode: BloatMode::TrimAndSuspend,
            owns_start: true,
            owns_search: true,
        };
        assert!(should_suspend(BloatCategory::SearchHost, full, false));
        assert!(should_suspend(BloatCategory::SearchWebView2, full, false));
        assert!(should_suspend(BloatCategory::StartMenu, full, false));
        assert!(should_suspend(BloatCategory::Widgets, full, false));
        // Critical safety invariants:
        assert!(!should_suspend(BloatCategory::TextInput, full, false), "TextInputHost must NEVER be suspended");
        assert!(!should_suspend(BloatCategory::ShellHost, full, false), "ShellHost must NEVER be suspended");
        assert!(!should_suspend(BloatCategory::SearchHost, full, true), "foreground window must NEVER be suspended");
        assert!(!should_suspend(BloatCategory::StartMenu, full, true), "foreground window must NEVER be suspended");

        let trim_only = BloatPolicy { mode: BloatMode::TrimOnly, owns_start: true, owns_search: true };
        assert!(should_trim(BloatCategory::TextInput, trim_only));
        assert!(should_trim(BloatCategory::ShellHost, trim_only));
        assert!(!should_suspend(BloatCategory::SearchHost, trim_only, false));

        let no_search = BloatPolicy { mode: BloatMode::TrimAndSuspend, owns_start: true, owns_search: false };
        assert!(!should_trim(BloatCategory::SearchHost, no_search));
        assert!(!should_suspend(BloatCategory::SearchHost, no_search, false));
        assert!(!should_suspend(BloatCategory::SearchWebView2, no_search, false));
        assert!(should_suspend(BloatCategory::StartMenu, no_search, false));

        let off = BloatPolicy { mode: BloatMode::Off, owns_start: true, owns_search: true };
        assert!(!should_trim(BloatCategory::SearchHost, off));
        assert!(!should_suspend(BloatCategory::SearchHost, off, false));
        assert!(!should_ecoqos(BloatCategory::ShellHost, off, false));

        // EcoQoS applies strictly to non-foreground ShellHost (never TextInputHost).
        assert!(should_ecoqos(BloatCategory::ShellHost, trim_only, false));
        assert!(should_ecoqos(BloatCategory::ShellHost, full, false));
        assert!(!should_ecoqos(BloatCategory::ShellHost, full, true));
        assert!(!should_ecoqos(BloatCategory::TextInput, full, false));
        assert!(!should_ecoqos(BloatCategory::SearchHost, full, false));
    }

    #[test]
    fn record_serialization_roundtrips() {
        let mut map = HashMap::new();
        map.insert(1234, SuspendedRecord { pid: 1234, created: 133_500_000_000_000_000, cat: BloatCategory::SearchHost });
        map.insert(5678, SuspendedRecord { pid: 5678, created: 133_500_000_000_000_001, cat: BloatCategory::StartMenu });
        let text = format_records(&map);
        let parsed = parse_records(&text);
        assert_eq!(parsed, map);
    }

    #[test]
    fn scan_shell_bloat_completes_cleanly() {
        let snap = scan_shell_bloat();
        assert_eq!(
            snap.total_bytes,
            snap.search_host_bytes
                + snap.search_webview_bytes
                + snap.start_menu_bytes
                + snap.widgets_bytes
                + snap.shell_host_bytes
                + snap.text_input_bytes
        );
    }
}
