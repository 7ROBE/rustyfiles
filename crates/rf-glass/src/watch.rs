//! The events that tell the engine the foreground window changed, so that it does not have to look.
//!
//! WHY. What a glass window is owed depends on whether it is in front (`rest.rs`). The engine reads that on every turn it makes anyway,
//! but a window whose glass is frozen, or glass that is seen with nothing in front, lets the engine sleep for a long time; the turn that
//! would notice "the user clicked this window" must come when it happens, not when a clock says so. The system tells: a WinEvent for a
//! change of the foreground window. The hook is out of context (nothing is injected into other processes, the callback runs on the thread
//! below), it costs one tiny message per change of the foreground window and nothing in between, and the callback only puts a command
//! in the engine's channel. The pointer coming over a window is the other event; it comes from the app's own window (`glass::pointer_over`).
//!
//! One thread per process, started by the engine with the first glass window and never stopped (it blocks in `GetMessageW`, no timer).
//! If the hook cannot be set the engine keeps looking on its own short clock, as before (`running` is false).

use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Power::{
    POWERBROADCAST_SETTING, RegisterPowerSettingNotification, UnregisterPowerSettingNotification,
};
use windows::Win32::System::RemoteDesktop::{
    NOTIFY_FOR_THIS_SESSION, WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
};
use windows::Win32::System::SystemServices::GUID_CONSOLE_DISPLAY_STATE;
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DEVICE_NOTIFY_WINDOW_HANDLE, DefWindowProcW, DestroyWindow, DispatchMessageW,
    EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_MENUPOPUPSTART, GetMessageW, HWND_MESSAGE, MSG,
    PBT_POWERSETTINGCHANGE, RegisterClassExW, TranslateMessage, WINEVENT_OUTOFCONTEXT,
    WM_POWERBROADCAST, WNDCLASSEXW, WINDOW_EX_STYLE, WINDOW_STYLE,
};
use windows::core::w;

use super::Cmd;

/// Whether the hook is set (`None`: not started yet).
static HOOKED: OnceLock<bool> = OnceLock::new();

static DISPLAY_OFF: AtomicBool = AtomicBool::new(false);
static SESSION_LOCKED: AtomicBool = AtomicBool::new(false);
static SYSTEM_SUSPENDED: AtomicBool = AtomicBool::new(false);
static SLEEPING: AtomicBool = AtomicBool::new(false);

fn sync_sleep_state() {
    let next = DISPLAY_OFF.load(Ordering::Relaxed)
        || SESSION_LOCKED.load(Ordering::Relaxed)
        || SYSTEM_SUSPENDED.load(Ordering::Relaxed);
    if SLEEPING.swap(next, Ordering::AcqRel) != next {
        super::send_if_running(Cmd::DisplaySleep(next));
    }
}

unsafe extern "system" fn power_wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    const WM_WTSSESSION_CHANGE: u32 = 0x02B1;
    const WTS_SESSION_LOCK: usize = 0x7;
    const WTS_SESSION_UNLOCK: usize = 0x8;
    const PBT_APMSUSPEND: usize = 0x0004;
    const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;
    const DISPLAY_POWER_OFF: u32 = 0;
    const DISPLAY_POWER_ON: u32 = 1;

    match msg {
        WM_WTSSESSION_CHANGE => {
            match wp.0 {
                WTS_SESSION_LOCK => {
                    SESSION_LOCKED.store(true, Ordering::Relaxed);
                    sync_sleep_state();
                }
                WTS_SESSION_UNLOCK => {
                    SESSION_LOCKED.store(false, Ordering::Relaxed);
                    sync_sleep_state();
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_POWERBROADCAST => {
            if wp.0 == PBT_APMSUSPEND {
                SYSTEM_SUSPENDED.store(true, Ordering::Relaxed);
                sync_sleep_state();
            } else if wp.0 == PBT_APMRESUMEAUTOMATIC {
                SYSTEM_SUSPENDED.store(false, Ordering::Relaxed);
                DISPLAY_OFF.store(false, Ordering::Relaxed);
                sync_sleep_state();
            } else if wp.0 as u32 == PBT_POWERSETTINGCHANGE && lp.0 != 0 {
                let s = &*(lp.0 as *const POWERBROADCAST_SETTING);
                if s.PowerSetting == GUID_CONSOLE_DISPLAY_STATE && s.DataLength >= 4 {
                    let data = std::slice::from_raw_parts(s.Data.as_ptr(), 4);
                    let state = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
                    if state == DISPLAY_POWER_OFF {
                        DISPLAY_OFF.store(true, Ordering::Relaxed);
                        sync_sleep_state();
                    } else if state == DISPLAY_POWER_ON {
                        DISPLAY_OFF.store(false, Ordering::Relaxed);
                        sync_sleep_state();
                    }
                }
            }
            LRESULT(1)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

unsafe fn create_power_window() -> Option<HWND> {
    let hinst = GetModuleHandleW(None).ok()?;
    let class = w!("RustyfilesGlassPower");
    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        lpfnWndProc: Some(power_wndproc),
        hInstance: hinst.into(),
        lpszClassName: class,
        ..Default::default()
    };
    let _ = RegisterClassExW(&wc);
    CreateWindowExW(
        WINDOW_EX_STYLE(0),
        class,
        w!(""),
        WINDOW_STYLE(0),
        0,
        0,
        0,
        0,
        Some(HWND_MESSAGE),
        None,
        Some(hinst.into()),
        None,
    )
    .ok()
}

unsafe extern "system" fn on_foreground(_hook: HWINEVENTHOOK, _event: u32, _hwnd: HWND, _id_object: i32, _id_child: i32, _thread: u32, _time: u32) {
    // runs on the watch thread: only wake the engine, which looks at who is in front itself
    super::send_if_running(Cmd::CareChanged);
}

unsafe extern "system" fn on_menu(_hook: HWINEVENTHOOK, _event: u32, _hwnd: HWND, _id_object: i32, _id_child: i32, _thread: u32, _time: u32) {
    // a popup menu of some program opened: it may stand over a glass window (a tray menu over the dock), see `crossproc.rs`
    super::send_if_running(Cmd::ScanNow);
}

/// Starts the watch thread once and says whether the hook is set. Not in the unit tests: they have no engine to wake.
pub(super) fn start() -> bool {
    if cfg!(test) {
        return false;
    }
    *HOOKED.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<bool>();
        let spawned = std::thread::Builder::new().name("rf-glass-watch".into()).spawn(move || {
            let hook = unsafe { SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_foreground), 0, 0, WINEVENT_OUTOFCONTEXT) };
            let _ = tx.send(!hook.is_invalid());
            if hook.is_invalid() {
                return;
            }
            // (without this one a menu is still found, by the scan's own clock, a little later)
            let menu_hook = unsafe { SetWinEventHook(EVENT_SYSTEM_MENUPOPUPSTART, EVENT_SYSTEM_MENUPOPUPSTART, None, Some(on_menu), 0, 0, WINEVENT_OUTOFCONTEXT) };
            // Piggyback display-off / session-lock notifications on this same message loop (zero extra threads).
            let power_hwnd = unsafe { create_power_window() };
            let power_reg = power_hwnd.and_then(|h| {
                unsafe { RegisterPowerSettingNotification(HANDLE(h.0), &GUID_CONSOLE_DISPLAY_STATE, DEVICE_NOTIFY_WINDOW_HANDLE) }.ok()
            });
            let wts_reg = power_hwnd.is_some_and(|h| unsafe { WTSRegisterSessionNotification(h, NOTIFY_FOR_THIS_SESSION) }.is_ok());
            let mut msg = MSG::default();
            unsafe {
                while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                if wts_reg && let Some(h) = power_hwnd {
                    let _ = WTSUnRegisterSessionNotification(h);
                }
                if let Some(p) = power_reg {
                    let _ = UnregisterPowerSettingNotification(p);
                }
                if let Some(h) = power_hwnd {
                    let _ = DestroyWindow(h);
                }
                let _ = UnhookWinEvent(hook);
                if !menu_hook.is_invalid() {
                    let _ = UnhookWinEvent(menu_hook);
                }
            }
        });
        let ok = spawned.is_ok() && rx.recv_timeout(std::time::Duration::from_secs(2)).unwrap_or(false);
        if !ok {
            log::info!("glass: the foreground window cannot be watched by an event; the engine keeps looking on its own clock");
        }
        ok
    })
}

/// Whether the engine can rely on being woken when the foreground window changes.
pub(super) fn running() -> bool {
    HOOKED.get().copied().unwrap_or(false)
}
