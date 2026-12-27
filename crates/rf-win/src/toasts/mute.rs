//! Muting the notification banners: Windows' own "Do not disturb" switch, plus Shell-mode banner suppression
//! and native notification chime playback.
//!
//! Windows keeps Do not disturb as the user's selected "quiet hours" profile, reached through the COM interface
//! its own Settings page uses (`IQuietHoursSettings`, not documented). `Unrestricted` is "Do not disturb" off;
//! `PriorityOnly` is Windows 11's "Do not disturb" on; `AlarmsOnly` suppresses all app banners from Windows'
//! `ShellExperienceHost.exe` (which stays running even when Explorer is replaced) while still delivering 100%
//! of notifications into `wpndatabase.db` and `UserNotificationListener` for our native Fluent banners.
//! (Writing `NOC_GLOBAL_SETTING_TOASTS_ENABLED` in the registry does not work: banners keep showing.)

use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize,
};
use windows::Win32::System::LibraryLoader::GetProcAddress;
use windows::core::{BOOL, GUID, HRESULT, IUnknown, IUnknown_Vtbl, PCWSTR, PWSTR, s, w};

use crate::wide::wide;

const CLSID_QUIET_HOURS: GUID = GUID::from_u128(0xf53321fa_34f8_4b7f_b9a3_361877cb94cf);
pub const PROFILE_UNRESTRICTED: &str = "Microsoft.QuietHoursProfile.Unrestricted";
pub const PROFILE_PRIORITY_ONLY: &str = "Microsoft.QuietHoursProfile.PriorityOnly";
pub const PROFILE_ALARMS_ONLY: &str = "Microsoft.QuietHoursProfile.AlarmsOnly";

const OFF: PCWSTR = w!("Microsoft.QuietHoursProfile.Unrestricted");
const ON: PCWSTR = w!("Microsoft.QuietHoursProfile.PriorityOnly");

// only the first two methods of the table are declared: nothing past them is called
#[windows::core::interface("6bff4732-81ec-4ffb-ae67-b6c1bc29631f")]
unsafe trait IQuietHoursSettings: IUnknown {
    unsafe fn get_profile(&self, id: *mut PWSTR) -> HRESULT;
    unsafe fn set_profile(&self, id: PCWSTR) -> HRESULT;
}

/// Runs `f` with the settings object, with COM ready on this thread.
fn with_settings<T>(f: impl FnOnce(&IQuietHoursSettings) -> windows::core::Result<T>) -> windows::core::Result<T> {
    unsafe {
        // a thread that already has another apartment answers with an error: COM is ready there all the same
        let init = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let result = CoCreateInstance::<_, IQuietHoursSettings>(&CLSID_QUIET_HOURS, None, CLSCTX_LOCAL_SERVER).and_then(|s| f(&s));
        if init.is_ok() {
            CoUninitialize();
        }
        result
    }
}

/// Reads the current Windows quiet-hours profile name, or `None` when COM fails.
pub fn current_profile() -> Option<String> {
    with_settings(|s| unsafe {
        let mut id = PWSTR::null();
        s.get_profile(&mut id).ok()?;
        let out = if id.is_null() {
            None
        } else {
            Some(String::from_utf16_lossy(id.as_wide()))
        };
        CoTaskMemFree(Some(id.0 as *const _));
        Ok(out)
    })
    .map_err(|e| log::warn!("toasts: cannot read quiet-hours profile: {e}"))
    .ok()
    .flatten()
}

/// Sets the Windows quiet-hours profile to `profile` and verifies it took effect.
pub fn set_profile(profile: &str) -> bool {
    let w_profile = wide(profile);
    if let Err(e) = with_settings(|s| unsafe { s.set_profile(PCWSTR(w_profile.as_ptr())).ok() }) {
        log::warn!("toasts: cannot set quiet-hours profile: {e}");
        return false;
    }
    current_profile().is_some_and(|cur| cur.eq_ignore_ascii_case(profile))
}

/// Whether Windows' own banners show ("Do not disturb" off). True when Windows cannot be asked.
pub fn banners_enabled() -> bool {
    with_settings(|s| unsafe {
        let mut id = PWSTR::null();
        s.get_profile(&mut id).ok()?;
        let off = !id.is_null() && id.as_wide() == OFF.as_wide();
        CoTaskMemFree(Some(id.0 as *const _));
        Ok(off)
    })
    .unwrap_or_else(|e| {
        log::warn!("toasts: cannot read Do not disturb: {e}");
        true
    })
}

/// Turns Windows' own banners on (`true`) or off (`false`). Returns whether they are as asked afterwards.
pub fn set_banners_enabled(on: bool) -> bool {
    if let Err(e) = with_settings(|s| unsafe { s.set_profile(if on { OFF } else { ON }).ok() }) {
        log::warn!("toasts: cannot change Do not disturb: {e}");
        return false;
    }
    banners_enabled() == on
}

// ------------------------------------------------------------------ Shell-mode Windows banner suppression & own DND

/// Serializes transitions of Windows' quiet-hours suppression and keeps the profile to restore on exit.
static SUPPRESS_LOCK: Mutex<Option<String>> = Mutex::new(None);
/// True while rustyfiles is actively holding Windows in `AlarmsOnly` so `ShellExperienceHost` stays quiet.
static SUPPRESSING: AtomicBool = AtomicBool::new(false);
/// Rustyfiles' own Do Not Disturb flag used while `SUPPRESSING` is active (independent of Windows' `AlarmsOnly`).
static OWN_DND: AtomicBool = AtomicBool::new(false);

/// Pure plan when engaging Shell-mode banner suppression from Windows' current profile:
/// returns `(profile_to_restore_on_exit, initial_own_dnd)`.
///
/// Windows 11 Settings' Do Not Disturb switch always writes `PriorityOnly` (never `AlarmsOnly`), so seeing
/// `PriorityOnly` means the user genuinely had DND enabled, whereas seeing `AlarmsOnly` means a previous
/// shell-host run exited unexpectedly before restoring and should restore back to `Unrestricted`.
pub fn suppress_plan(current: Option<&str>) -> (&'static str, bool) {
    match current {
        Some(p) if p.eq_ignore_ascii_case(PROFILE_PRIORITY_ONLY) => (PROFILE_PRIORITY_ONLY, true),
        Some(p) if p.eq_ignore_ascii_case(PROFILE_ALARMS_ONLY) => (PROFILE_UNRESTRICTED, false),
        _ => (PROFILE_UNRESTRICTED, false),
    }
}

/// Pure rule for which Windows profile to restore when releasing Shell-mode suppression.
pub fn restore_target(saved_prev: Option<&str>, own_dnd_now: bool) -> &'static str {
    if own_dnd_now {
        PROFILE_PRIORITY_ONLY
    } else if saved_prev.is_some_and(|p| p.eq_ignore_ascii_case(PROFILE_PRIORITY_ONLY)) {
        // User started with DND on and explicitly unmuted in rustyfiles -> restore Unrestricted.
        PROFILE_UNRESTRICTED
    } else {
        PROFILE_UNRESTRICTED
    }
}

/// Whether rustyfiles is currently suppressing Windows' own `ShellExperienceHost` toast banners.
pub fn is_suppressing_windows() -> bool {
    SUPPRESSING.load(Ordering::Relaxed)
}

/// Whether native banners are allowed right now (respects rustyfiles' own DND while suppressing Windows'
/// banners, and Windows' DND otherwise).
pub fn effective_banners_enabled() -> bool {
    if is_suppressing_windows() {
        !OWN_DND.load(Ordering::Relaxed)
    } else {
        banners_enabled()
    }
}

/// Sets Do Not Disturb (`muted = true` silences banners) and returns the resulting muted state.
/// While Shell-mode Windows suppression is active, toggles rustyfiles' own DND without letting
/// Windows' old grey `ShellExperienceHost` banners leak back in.
pub fn set_effective_muted(muted: bool) -> bool {
    if is_suppressing_windows() {
        OWN_DND.store(muted, Ordering::Relaxed);
        muted
    } else {
        let _ = set_banners_enabled(!muted);
        !banners_enabled()
    }
}

/// Silences Windows' `ShellExperienceHost` grey toast banners by switching `IQuietHoursSettings` to
/// `AlarmsOnly` (idempotent; call off the UI thread when Shell mode + native banners are active).
pub fn suppress_windows_banners() -> bool {
    let mut guard = SUPPRESS_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    if SUPPRESSING.load(Ordering::Relaxed) {
        return true;
    }
    let current = current_profile();
    let (prev_to_restore, initial_dnd) = suppress_plan(current.as_deref());
    if !set_profile(PROFILE_ALARMS_ONLY) {
        return false;
    }
    *guard = Some(prev_to_restore.to_string());
    OWN_DND.store(initial_dnd, Ordering::Relaxed);
    SUPPRESSING.store(true, Ordering::Relaxed);
    log::info!(
        "toasts: suppressed Windows ShellExperienceHost banners (AlarmsOnly; own_dnd={initial_dnd}, will restore {prev_to_restore})"
    );
    true
}

/// Restores Windows' quiet-hours profile when leaving Shell mode, disabling native banners, or exiting.
pub fn restore_windows_banners() {
    let mut guard = SUPPRESS_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    if !SUPPRESSING.swap(false, Ordering::Relaxed) {
        return;
    }
    let saved = guard.take();
    let target = restore_target(saved.as_deref(), OWN_DND.load(Ordering::Relaxed));
    OWN_DND.store(false, Ordering::Relaxed);
    if set_profile(target) {
        log::info!("toasts: restored Windows quiet-hours profile to {target}");
    } else {
        log::warn!("toasts: failed to restore Windows quiet-hours profile to {target}");
    }
}

// ------------------------------------------------------------------ native notification chime (winmm.dll)

type FnPlaySoundW = unsafe extern "system" fn(PCWSTR, HMODULE, u32) -> BOOL;
const SND_ASYNC: u32 = 0x0001;
const SND_NODEFAULT: u32 = 0x0002;
const SND_ALIAS: u32 = 0x0001_0000;
/// Minimum interval between notification chimes during a burst so rapid alerts don't overlap loudly.
const CHIME_COOLDOWN: Duration = Duration::from_millis(1_500);

fn play_sound_fn() -> Option<FnPlaySoundW> {
    static FN: OnceLock<Option<FnPlaySoundW>> = OnceLock::new();
    *FN.get_or_init(|| unsafe {
        let dll = crate::load_system_dll(w!("winmm.dll")).ok()?;
        match GetProcAddress(dll, s!("PlaySoundW")) {
            Some(sym) => Some(std::mem::transmute::<_, FnPlaySoundW>(sym)),
            None => {
                let _ = FreeLibrary(dll);
                None
            }
        }
    })
}

/// Plays Windows' user-configured default toast notification sound asynchronously (non-blocking, rate-limited).
pub fn play_notification_sound() {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let now = Instant::now();
    {
        let mut last = LAST.lock().unwrap_or_else(|p| p.into_inner());
        if last.is_some_and(|prev| now.duration_since(prev) < CHIME_COOLDOWN) {
            return;
        }
        *last = Some(now);
    }
    if let Some(play) = play_sound_fn() {
        // SAFETY: `Notification.Default` is a static NUL-terminated UTF-16 alias name; `SND_ASYNC | SND_NODEFAULT`
        // returns immediately and stays silent if the user configured "No Sounds" in Windows Sound settings.
        unsafe {
            let _ = play(w!("Notification.Default"), HMODULE::default(), SND_ALIAS | SND_ASYNC | SND_NODEFAULT);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{PROFILE_ALARMS_ONLY, PROFILE_PRIORITY_ONLY, PROFILE_UNRESTRICTED, restore_target, suppress_plan};

    #[test]
    fn suppress_plan_preserves_user_priority_only_and_recovers_from_alarms_only() {
        assert_eq!(suppress_plan(Some(PROFILE_UNRESTRICTED)), (PROFILE_UNRESTRICTED, false));
        assert_eq!(suppress_plan(Some(PROFILE_PRIORITY_ONLY)), (PROFILE_PRIORITY_ONLY, true));
        assert_eq!(suppress_plan(Some(PROFILE_ALARMS_ONLY)), (PROFILE_UNRESTRICTED, false));
        assert_eq!(suppress_plan(None), (PROFILE_UNRESTRICTED, false));
    }

    #[test]
    fn restore_target_honors_live_own_dnd_and_never_leaves_alarms_only() {
        assert_eq!(restore_target(Some(PROFILE_UNRESTRICTED), false), PROFILE_UNRESTRICTED);
        assert_eq!(restore_target(Some(PROFILE_UNRESTRICTED), true), PROFILE_PRIORITY_ONLY);
        assert_eq!(restore_target(Some(PROFILE_PRIORITY_ONLY), true), PROFILE_PRIORITY_ONLY);
        assert_eq!(restore_target(Some(PROFILE_PRIORITY_ONLY), false), PROFILE_UNRESTRICTED);
        assert_eq!(restore_target(None, false), PROFILE_UNRESTRICTED);
    }

    /// By hand, on a real desktop (it flips the switch for a moment and puts it back):
    /// `cargo test -p rf-win --lib toasts::mute -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn the_switch_reads_back_what_was_written_and_the_users_value_is_put_back() {
        let before = super::banners_enabled();
        assert!(super::set_banners_enabled(false));
        assert!(!super::banners_enabled());
        assert!(super::set_banners_enabled(true));
        assert!(super::banners_enabled());
        assert!(super::set_banners_enabled(before));
    }
}
