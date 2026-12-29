//! The process's own memory.

/// Gives the pages of this process that are not in use right now back to Windows (they come back from the standby list when touched
/// again). For a helper that waits idle between jobs, such as DirectLook between previews: Task Manager showed it holding what the
/// last preview used (issue 440).
pub fn trim_working_set() {
    use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
    // (both sizes usize::MAX: "remove as many pages as possible", as documented)
    let _ = unsafe { SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX) };
}

/// Video memory this process holds, summed over every adapter: dedicated (the card's own) and shared (system memory the card
/// may use), in bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuMemory {
    pub dedicated: u64,
    pub shared: u64,
}

impl GpuMemory {
    fn add(&mut self, other: GpuMemory) {
        self.dedicated += other.dedicated;
        self.shared += other.shared;
    }
}

/// This process's video memory right now (`IDXGIAdapter3::QueryVideoMemoryInfo`, whose current usage is per process), for
/// telling apart memory the driver caches for a device from memory something still holds. `None` when DXGI cannot be asked at
/// all. Creating the factory makes no device, so asking does not itself allocate on the card.
pub fn gpu_memory() -> Option<GpuMemory> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3, IDXGIFactory1};
    use windows::core::Interface;
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut total = GpuMemory::default();
        let mut asked = false;
        for i in 0.. {
            let Ok(adapter) = factory.EnumAdapters1(i) else { break };
            let Ok(adapter) = adapter.cast::<IDXGIAdapter3>() else { continue };
            let mut one = GpuMemory::default();
            for (group, slot) in [(DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut one.dedicated), (DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut one.shared)] {
                let mut info = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
                if adapter.QueryVideoMemoryInfo(0, group, &mut info).is_ok() {
                    *slot = info.CurrentUsage;
                    asked = true;
                }
            }
            total.add(one);
        }
        asked.then_some(total)
    }
}

/// Coarse shell health classification derived from live memory & handle budgets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HealthTier {
    Healthy,
    Elevated,
    High,
}

/// Live resource snapshot of the current RustyFiles process or full RustyFiles shell suite
/// (Settings › Shell Health & Memory).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ShellHealth {
    pub working_set_bytes: u64,
    pub private_bytes: u64,
    pub peak_working_set_bytes: u64,
    pub gpu_dedicated_bytes: u64,
    pub gpu_shared_bytes: u64,
    pub handles: u32,
    pub threads: u32,
    pub gdi_objects: u32,
    pub user_objects: u32,
    pub anim_cache_bytes: u64,
    pub process_count: u32,
}

impl ShellHealth {
    pub fn tier(&self) -> HealthTier {
        let mb = self.working_set_bytes as f64 / (1024.0 * 1024.0);
        if self.process_count > 1 {
            // Whole-suite thresholds (shell + background + directlook + cursor-blur + browser)
            if mb >= 850.0 || self.handles >= 10000 || self.gdi_objects >= 2500 {
                HealthTier::High
            } else if mb >= 550.0 || self.handles >= 7000 || self.gdi_objects >= 1200 {
                HealthTier::Elevated
            } else {
                HealthTier::Healthy
            }
        } else {
            classify_health(mb, self.handles, self.gdi_objects)
        }
    }
}

/// Classifies process health from working set (MB), kernel handles, and GDI objects. Pure.
pub fn classify_health(working_set_mb: f64, handles: u32, gdi_objects: u32) -> HealthTier {
    if working_set_mb >= 450.0 || handles >= 6000 || gdi_objects >= 1500 {
        HealthTier::High
    } else if working_set_mb >= 260.0 || handles >= 4000 || gdi_objects >= 750 {
        HealthTier::Elevated
    } else {
        HealthTier::Healthy
    }
}

/// Formats byte counts concisely in MB (e.g. `142.3 MB`). Pure.
pub fn format_mb(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
}

fn read_process_stats(proc: windows::Win32::Foundation::HANDLE, out: &mut ShellHealth) -> bool {
    use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
    use windows::Win32::System::Threading::GetProcessHandleCount;

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetGuiResources(hprocess: *mut core::ffi::c_void, uiflags: u32) -> u32;
    }
    const GR_GDIOBJECTS: u32 = 0;
    const GR_USEROBJECTS: u32 = 1;

    let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
        cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    if unsafe { GetProcessMemoryInfo(proc, (&mut pmc as *mut PROCESS_MEMORY_COUNTERS_EX).cast::<PROCESS_MEMORY_COUNTERS>(), pmc.cb) }.is_err() {
        return false;
    }
    out.working_set_bytes = out.working_set_bytes.saturating_add(pmc.WorkingSetSize as u64);
    out.private_bytes = out.private_bytes.saturating_add(pmc.PrivateUsage as u64);
    out.peak_working_set_bytes = out.peak_working_set_bytes.saturating_add(pmc.PeakWorkingSetSize as u64);
    let mut handles = 0u32;
    if unsafe { GetProcessHandleCount(proc, &mut handles) }.is_ok() {
        out.handles = out.handles.saturating_add(handles);
    }
    out.gdi_objects = out.gdi_objects.saturating_add(unsafe { GetGuiResources(proc.0, GR_GDIOBJECTS) });
    out.user_objects = out.user_objects.saturating_add(unsafe { GetGuiResources(proc.0, GR_USEROBJECTS) });
    out.process_count = out.process_count.saturating_add(1);
    true
}

fn rustyfiles_pids() -> Vec<(u32, u32)> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};

    let mut pids = Vec::new();
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else { return pids };
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    if unsafe { Process32FirstW(snap, &mut entry) }.is_ok() {
        loop {
            let end = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(entry.szExeFile.len());
            let name = String::from_utf16_lossy(&entry.szExeFile[..end]).to_ascii_lowercase();
            if name == "rustyfiles.exe" || name == "rustyfiles-shellguard.exe" || name == "rustyfiles-elevated.exe" {
                pids.push((entry.th32ProcessID, entry.cntThreads));
            }
            if unsafe { Process32NextW(snap, &mut entry) }.is_err() {
                break;
            }
        }
    }
    let _ = unsafe { CloseHandle(snap) };
    pids
}

/// Captures live RAM, VRAM, kernel handle, GDI/USER object, and animation-cache metrics for the
/// current process. Fast (<1 ms), safe to call on a worker thread.
pub fn shell_health() -> ShellHealth {
    use windows::Win32::System::Threading::GetCurrentProcess;

    let mut out = ShellHealth {
        anim_cache_bytes: crate::winanim::cached_bytes() as u64,
        ..Default::default()
    };
    let proc = unsafe { GetCurrentProcess() };
    read_process_stats(proc, &mut out);
    if let Some(gpu) = gpu_memory() {
        out.gpu_dedicated_bytes = gpu.dedicated;
        out.gpu_shared_bytes = gpu.shared;
    }
    out
}

/// Captures combined live RAM, handles, and GDI/USER metrics across every running same-user
/// RustyFiles process (`--shell`, `--background`, `--directlook`, `--cursor-blur`, `shellguard`,
/// and open browser/Settings windows). Used by Settings › Dock so the card reflects the full shell.
pub fn suite_health() -> ShellHealth {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};

    let mut out = ShellHealth {
        anim_cache_bytes: crate::winanim::cached_bytes() as u64,
        ..Default::default()
    };
    let cur_pid = std::process::id();
    let mut saw_cur = false;
    for (pid, threads) in rustyfiles_pids() {
        if pid == cur_pid {
            saw_cur = true;
            if read_process_stats(unsafe { windows::Win32::System::Threading::GetCurrentProcess() }, &mut out) {
                out.threads = out.threads.saturating_add(threads);
            }
        } else if let Ok(h) = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
            if read_process_stats(h, &mut out) {
                out.threads = out.threads.saturating_add(threads);
            }
            let _ = unsafe { CloseHandle(h) };
        }
    }
    if !saw_cur && out.process_count == 0 {
        return shell_health();
    }
    if let Some(gpu) = gpu_memory() {
        out.gpu_dedicated_bytes = gpu.dedicated;
        out.gpu_shared_bytes = gpu.shared;
    }
    out
}

/// Releases stale animation snapshots and trims unused working-set pages across this process and
/// all accessible same-user RustyFiles shell processes (`--shell`, `--background`, `--directlook`,
/// `--cursor-blur`). Returns `(working_set_before, working_set_after)` in bytes.
pub fn optimize_shell_memory() -> (u64, u64) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA, SetProcessWorkingSetSize};

    let before = suite_health().working_set_bytes;
    let _ = crate::winanim::clear_idle_caches();
    trim_working_set();
    let cur_pid = std::process::id();
    for (pid, _) in rustyfiles_pids() {
        if pid == cur_pid {
            continue;
        }
        if let Ok(h) = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_QUOTA, false, pid) } {
            let _ = unsafe { SetProcessWorkingSetSize(h, usize::MAX, usize::MAX) };
            let _ = unsafe { CloseHandle(h) };
        }
    }
    let after = suite_health().working_set_bytes;
    (before, after)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adapters_add_up() {
        let mut total = GpuMemory { dedicated: 10, shared: 1 };
        total.add(GpuMemory { dedicated: 32, shared: 2 });
        assert_eq!(total, GpuMemory { dedicated: 42, shared: 3 });
    }

    #[test]
    fn health_tier_and_mb_formatting_are_consistent() {
        assert_eq!(classify_health(120.0, 1800, 50), HealthTier::Healthy);
        assert_eq!(classify_health(300.0, 2000, 60), HealthTier::Elevated);
        assert_eq!(classify_health(500.0, 2000, 60), HealthTier::High);
        assert_eq!(classify_health(120.0, 6500, 60), HealthTier::High);
        assert_eq!(format_mb(150 * 1024 * 1024), "150.0 MB");
    }

    #[test]
    fn live_shell_health_reads_nonzero_working_set_and_handles() {
        let h = shell_health();
        assert!(h.working_set_bytes > 0);
        assert!(h.handles > 0);
    }
}
