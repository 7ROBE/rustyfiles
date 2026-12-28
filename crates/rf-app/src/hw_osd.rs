//! Hardware Volume / Brightness / Media Key OSD coordinator (`rf-app`, Milestone 8).
//!
//! Unified directly into **HyperIsland** (so hardware volume, brightness, mic mute, and media
//! feedback never overlap the floating Dock): when `Settings::shell_hw_osd_mode` is
//! `HwOsdMode::HyperIsland`, hardware key notifications route through `dock::hyperisland`
//! (either rising smoothly above the Dock glass or in Top-Center notch mode). Switching to
//! `HwOsdMode::WindowsDefault` leaves hardware popups to Windows' built-in OSD.

use gpui::App;
use rf_settings::HwOsdMode;

/// Whether RustyFiles' HyperIsland handles hardware volume/brightness/media OSD. Pure.
pub fn uses_hyperisland(mode: HwOsdMode) -> bool {
    mode == HwOsdMode::HyperIsland
}

/// Synchronizes hardware OSD preference with HyperIsland on Dock startup and settings reload.
pub fn on_settings(cx: &mut App) {
    // HyperIsland itself owns the audio, mic, media, brightness, and key watchers (`dock::hyperisland`).
    // Nothing separate spawns here — zero duplicate watchers and zero overlapping overlay windows.
    let _ = cx;
}

/// Notifies HyperIsland that a hardware volume key press occurred so its volume capsule rises
/// cleanly above the Dock (or at Top-Center) without overlapping any icons.
pub fn show_current_volume(cx: &mut App) {
    let mode = cx
        .try_global::<crate::settings::Settings>()
        .map_or(HwOsdMode::HyperIsland, |s| s.shell_hw_osd_mode);
    if !uses_hyperisland(mode) {
        return;
    }
    crate::dock::hyperisland::sources::note_user_change();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hw_osd_routes_through_hyperisland_unless_windows_default() {
        assert!(uses_hyperisland(HwOsdMode::HyperIsland));
        assert!(!uses_hyperisland(HwOsdMode::WindowsDefault));
    }
}
