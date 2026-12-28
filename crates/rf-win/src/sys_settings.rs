//! Native pure-Rust Windows System Settings backends (`rf-win`, Milestone 9 — Drop 9A).
//!
//! Powers the standalone HyperGlass Windows Settings Hub (`--sys-settings`) with zero WebView,
//! zero Explorer dependency, and zero new Cargo crates:
//! - **Display & Monitors:** EDID names, resolutions, refresh rates (60–360 Hz), orientations,
//!   live per-monitor DPI scaling (`DISPLAYCONFIG_DEVICE_INFO_GET/SET_DPI_SCALE`), HDR state
//!   (`DISPLAYCONFIG_DEVICE_INFO_GET/SET_ADVANCED_COLOR_INFO/STATE`), primary monitor &
//!   multi-monitor coordinate arrangement (`ChangeDisplaySettingsExW`), plus snapshot/revert for
//!   the 15-second "Keep changes" safety dialog.
//! - **Sound & Audio Devices:** Output/Input endpoint listing with sample rate & bit depth,
//!   default Multimedia + Communications device switching (`IPolicyConfig`), master & mic gain/mute,
//!   and per-app Volume Mixer mute/level control.
//! - **Power Plans & Timeouts:** Enumerates & activates Windows Power Schemes (`powrprof.dll`),
//!   reads/writes AC & DC screen-off and sleep timeouts cleanly.
//! - **Personalization:** Windows Dark/Light mode (Apps & System), Transparency effects, Windows
//!   accent color + titlebar accent toggle, wallpaper path & fit mode (`Fill`/`Fit`/`Stretch`/`Tile`/`Center`/`Span`).
//!
//! All Win32/COM calls here may block — always invoke off the UI thread.

#![allow(non_snake_case)] // hand-declared IPolicyConfigHub COM interface keeps Win32 method names

use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use std::path::Path;

use anyhow::Context;
use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
    DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, DISPLAYCONFIG_DEVICE_INFO_HEADER,
    DISPLAYCONFIG_DEVICE_INFO_SET_ADVANCED_COLOR_STATE, DISPLAYCONFIG_DEVICE_INFO_TYPE,
    DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
    DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo, DisplayConfigSetDeviceInfo,
    GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
};
use windows::Win32::Foundation::{ERROR_SUCCESS, LPARAM, LUID, POINTL, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CDS_NORESET, CDS_SET_PRIMARY, CDS_TYPE, CDS_UPDATEREGISTRY, ChangeDisplaySettingsExW,
    DEVMODE_DISPLAY_ORIENTATION, DEVMODEW, DISP_CHANGE_SUCCESSFUL, DM_DISPLAYFREQUENCY,
    DM_DISPLAYORIENTATION, DM_PELSHEIGHT, DM_PELSWIDTH, DM_POSITION, DMDO_90, DMDO_180, DMDO_270,
    DMDO_DEFAULT, ENUM_CURRENT_SETTINGS, ENUM_DISPLAY_SETTINGS_FLAGS, ENUM_DISPLAY_SETTINGS_MODE,
    EnumDisplaySettingsExW,
};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{
    DEVICE_STATE_ACTIVE, EDataFlow, ERole, IAudioClient, IMMDevice, IMMDeviceEnumerator,
    MMDeviceEnumerator, WAVEFORMATEX, eCapture, eCommunications, eConsole, eMultimedia, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree};
use windows::Win32::System::Power::{
    ACCESS_SCHEME, PowerEnumerate, PowerGetActiveScheme, PowerReadACValueIndex,
    PowerReadDCValueIndex, PowerReadFriendlyName, PowerSetActiveScheme, PowerWriteACValueIndex,
    PowerWriteDCValueIndex,
};
use windows::Win32::UI::WindowsAndMessaging::{HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE};
use windows::core::{GUID, PCWSTR};

use crate::wide::wide;

// ============================================================================ 1. Display & Monitors

/// Standard Windows DPI scaling percentages ordered by Microsoft's internal relative DPI index table.
pub const DPI_SCALE_STEPS: &[u32] = &[100, 125, 150, 175, 200, 225, 250, 300, 350, 400, 450, 500];

/// Undocumented (stable Win10/11) `DISPLAYCONFIG_DEVICE_INFO_TYPE` values used by Windows Settings
/// to read/write per-monitor DPI scaling without signing out.
const DISPLAYCONFIG_DEVICE_INFO_GET_DPI_SCALE: i32 = -3;
const DISPLAYCONFIG_DEVICE_INFO_SET_DPI_SCALE: i32 = -4;

#[repr(C)]
#[derive(Clone, Copy)]
struct DisplayConfigGetDpiScale {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    min_scale_rel: i32,
    cur_scale_rel: i32,
    max_scale_rel: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct DisplayConfigSetDpiScale {
    header: DISPLAYCONFIG_DEVICE_INFO_HEADER,
    scale_rel: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DisplayMode {
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DisplayOrientation {
    Landscape,
    Portrait,
    LandscapeFlipped,
    PortraitFlipped,
}

impl DisplayOrientation {
    pub const ALL: [Self; 4] = [Self::Landscape, Self::Portrait, Self::LandscapeFlipped, Self::PortraitFlipped];

    pub fn from_dmdo(v: u32) -> Self {
        match v {
            1 => Self::Portrait,
            2 => Self::LandscapeFlipped,
            3 => Self::PortraitFlipped,
            _ => Self::Landscape,
        }
    }

    pub fn to_dmdo(self) -> DEVMODE_DISPLAY_ORIENTATION {
        match self {
            Self::Landscape => DMDO_DEFAULT,
            Self::Portrait => DMDO_90,
            Self::LandscapeFlipped => DMDO_180,
            Self::PortraitFlipped => DMDO_270,
        }
    }

    pub fn is_portrait(self) -> bool {
        matches!(self, Self::Portrait | Self::PortraitFlipped)
    }
}

/// Complete live configuration of one active monitor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorConfig {
    /// 1-based display badge number (`1`, `2`, ...).
    pub number: usize,
    /// GDI device name (`\\.\DISPLAY1`).
    pub gdi_name: String,
    /// EDID friendly name (e.g. `MAS1-272K611`).
    pub friendly_name: String,
    pub adapter_luid: (i32, u32),
    pub source_id: u32,
    pub target_id: u32,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub orientation: DisplayOrientation,
    pub primary: bool,
    /// Active DPI scale percentage (e.g. `100`, `125`, `150`).
    pub dpi_percent: u32,
    /// Recommended DPI scale percentage.
    pub recommended_dpi: u32,
    /// Available `(relative_index, percent)` pairs for `set_display_scale`.
    pub scale_options: Vec<(i32, u32)>,
    pub hdr_supported: bool,
    pub hdr_enabled: bool,
    /// Unique supported `(width, height, refresh_hz)` modes, sorted descending.
    pub modes: Vec<DisplayMode>,
}

/// Saved snapshot of all monitors before a change, for the 15-second "Keep changes / Revert" guard.
#[derive(Clone, Debug)]
pub struct DisplaySnapshot {
    pub monitors: Vec<SavedMonitorMode>,
}

#[derive(Clone, Debug)]
pub struct SavedMonitorMode {
    pub gdi_name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub refresh_hz: u32,
    pub orientation: DisplayOrientation,
    pub primary: bool,
}

/// Maps Windows' `(min_rel, cur_rel, max_rel)` DPI scale response into `(current_pct, recommended_pct, options)`. Pure.
pub fn decode_dpi_scale_table(min_rel: i32, cur_rel: i32, max_rel: i32) -> (u32, u32, Vec<(i32, u32)>) {
    // min_rel is negative (distance from recommended down to 100% at index 0)
    let rec_idx = (-min_rel).clamp(0, (DPI_SCALE_STEPS.len() - 1) as i32) as usize;
    let cur_idx = (rec_idx as i32 + cur_rel).clamp(0, (DPI_SCALE_STEPS.len() - 1) as i32) as usize;
    let max_idx = (rec_idx as i32 + max_rel).clamp(rec_idx as i32, (DPI_SCALE_STEPS.len() - 1) as i32) as usize;
    let mut opts = Vec::new();
    for idx in 0..=max_idx {
        let rel = idx as i32 - rec_idx as i32;
        if let Some(&pct) = DPI_SCALE_STEPS.get(idx) {
            opts.push((rel, pct));
        }
    }
    (DPI_SCALE_STEPS[cur_idx], DPI_SCALE_STEPS[rec_idx], opts)
}

/// Deduplicates and sorts raw modes descending by resolution then refresh rate (filtering out tiny/low-Hz junk). Pure.
pub fn normalize_display_modes(raw: Vec<DisplayMode>) -> Vec<DisplayMode> {
    let mut best: BTreeMap<(u32, u32, u32), DisplayMode> = BTreeMap::new();
    for m in raw {
        if m.width >= 800 && m.height >= 600 && m.refresh_hz >= 24 {
            best.insert((m.width, m.height, m.refresh_hz), m);
        }
    }
    let mut out: Vec<DisplayMode> = best.into_values().collect();
    out.sort_by(|a, b| {
        (b.width * b.height)
            .cmp(&(a.width * a.height))
            .then_with(|| b.width.cmp(&a.width))
            .then_with(|| b.refresh_hz.cmp(&a.refresh_hz))
    });
    out
}

/// Unique `(width, height)` resolutions available on a monitor, sorted largest-first. Pure.
pub fn unique_resolutions(modes: &[DisplayMode]) -> Vec<(u32, u32)> {
    let mut out: Vec<(u32, u32)> = Vec::new();
    for m in modes {
        if !out.contains(&(m.width, m.height)) {
            out.push((m.width, m.height));
        }
    }
    out
}

/// Unique refresh rates available for `(width, height)`, sorted highest-first. Pure.
pub fn refresh_rates_for(modes: &[DisplayMode], width: u32, height: u32) -> Vec<u32> {
    let mut out: Vec<u32> = modes
        .iter()
        .filter(|m| m.width == width && m.height == height)
        .map(|m| m.refresh_hz)
        .collect();
    out.sort_by(|a, b| b.cmp(a));
    out.dedup();
    out
}

/// Snaps a dragged monitor `(x, y, w, h)` cleanly onto the nearest touching edge of anchor monitors
/// so multi-monitor arrangements never leave dead gaps or overlapping rectangles. Pure.
pub fn snap_monitor_position(
    target_x: i32,
    target_y: i32,
    w: i32,
    h: i32,
    anchors: &[(i32, i32, i32, i32)],
) -> (i32, i32) {
    if anchors.is_empty() {
        return (0, 0);
    }
    let mut best = (target_x, target_y);
    let mut best_dist = i64::MAX;
    for &(ax, ay, aw, ah) in anchors {
        // 4 cardinal contact candidates: right of anchor, left of anchor, below anchor, above anchor
        let candidates = [
            (ax + aw, target_y.clamp(ay - h + 64, ay + ah - 64)),
            (ax - w, target_y.clamp(ay - h + 64, ay + ah - 64)),
            (target_x.clamp(ax - w + 64, ax + aw - 64), ay + ah),
            (target_x.clamp(ax - w + 64, ax + aw - 64), ay - h),
        ];
        for (mut cx, mut cy) in candidates {
            // Magnetic alignment to matching top/bottom/left/right edges within 80 px
            if (cy - ay).abs() <= 80 {
                cy = ay;
            } else if ((cy + h) - (ay + ah)).abs() <= 80 {
                cy = ay + ah - h;
            }
            if (cx - ax).abs() <= 80 {
                cx = ax;
            } else if ((cx + w) - (ax + aw)).abs() <= 80 {
                cx = ax + aw - w;
            }
            // Reject candidates that overlap any anchor
            let overlaps = anchors.iter().any(|&(ox, oy, ow, oh)| {
                cx < ox + ow && cx + w > ox && cy < oy + oh && cy + h > oy
            });
            if overlaps {
                continue;
            }
            let dx = (cx - target_x) as i64;
            let dy = (cy - target_y) as i64;
            let d = dx * dx + dy * dy;
            if d < best_dist {
                best_dist = d;
                best = (cx, cy);
            }
        }
    }
    best
}

struct PathMeta {
    friendly: String,
    adapter: LUID,
    source_id: u32,
    target_id: u32,
    hdr_supported: bool,
    hdr_enabled: bool,
    dpi_percent: u32,
    recommended_dpi: u32,
    scale_options: Vec<(i32, u32)>,
}

fn query_ccd_metadata() -> HashMap<String, PathMeta> {
    let mut map = HashMap::new();
    let (mut p_count, mut m_count) = (0u32, 0u32);
    if unsafe { GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut p_count, &mut m_count) } != ERROR_SUCCESS {
        return map;
    }
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); p_count as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); m_count as usize];
    if unsafe {
        QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut p_count,
            paths.as_mut_ptr(),
            &mut m_count,
            modes.as_mut_ptr(),
            None,
        )
    } != ERROR_SUCCESS
    {
        return map;
    }
    for path in paths.into_iter().take(p_count as usize) {
        let mut src = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: std::mem::size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                adapterId: path.sourceInfo.adapterId,
                id: path.sourceInfo.id,
            },
            ..Default::default()
        };
        if unsafe { DisplayConfigGetDeviceInfo(&mut src.header) } != 0 {
            continue;
        }
        let gdi_end = src.viewGdiDeviceName.iter().position(|&c| c == 0).unwrap_or(src.viewGdiDeviceName.len());
        let gdi_name = String::from_utf16_lossy(&src.viewGdiDeviceName[..gdi_end]);
        if gdi_name.is_empty() {
            continue;
        }

        let mut tgt = DISPLAYCONFIG_TARGET_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                size: std::mem::size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
                adapterId: path.targetInfo.adapterId,
                id: path.targetInfo.id,
            },
            ..Default::default()
        };
        let friendly = if unsafe { DisplayConfigGetDeviceInfo(&mut tgt.header) } == 0 {
            let end = tgt.monitorFriendlyDeviceName.iter().position(|&c| c == 0).unwrap_or(tgt.monitorFriendlyDeviceName.len());
            String::from_utf16_lossy(&tgt.monitorFriendlyDeviceName[..end]).trim().to_string()
        } else {
            String::new()
        };

        // HDR capability & state
        let mut color = DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO,
                size: std::mem::size_of::<DISPLAYCONFIG_GET_ADVANCED_COLOR_INFO>() as u32,
                adapterId: path.targetInfo.adapterId,
                id: path.targetInfo.id,
            },
            ..Default::default()
        };
        let (hdr_supported, hdr_enabled) = if unsafe { DisplayConfigGetDeviceInfo(&mut color.header) } == 0 {
            let bits = unsafe { color.Anonymous.value };
            ((bits & 0x1) != 0, (bits & 0x2) != 0)
        } else {
            (false, false)
        };

        // Per-monitor DPI scaling table
        let mut dpi_req = DisplayConfigGetDpiScale {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(DISPLAYCONFIG_DEVICE_INFO_GET_DPI_SCALE),
                size: std::mem::size_of::<DisplayConfigGetDpiScale>() as u32,
                adapterId: path.sourceInfo.adapterId,
                id: path.sourceInfo.id,
            },
            min_scale_rel: 0,
            cur_scale_rel: 0,
            max_scale_rel: 0,
        };
        let (dpi_percent, recommended_dpi, scale_options) = if unsafe { DisplayConfigGetDeviceInfo(&mut dpi_req.header) } == 0 {
            decode_dpi_scale_table(dpi_req.min_scale_rel, dpi_req.cur_scale_rel, dpi_req.max_scale_rel)
        } else {
            (100, 100, vec![(0, 100), (1, 125), (2, 150), (3, 175), (4, 200)])
        };

        map.insert(
            gdi_name.to_ascii_uppercase(),
            PathMeta {
                friendly,
                adapter: path.sourceInfo.adapterId,
                source_id: path.sourceInfo.id,
                target_id: path.targetInfo.id,
                hdr_supported,
                hdr_enabled,
                dpi_percent,
                recommended_dpi,
                scale_options,
            },
        );
    }
    map
}

fn enum_modes_for(gdi_name: &str) -> Vec<DisplayMode> {
    let w = wide(gdi_name);
    let mut raw = Vec::new();
    let mut idx = 0u32;
    loop {
        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let ok = unsafe {
            EnumDisplaySettingsExW(
                PCWSTR(w.as_ptr()),
                ENUM_DISPLAY_SETTINGS_MODE(idx),
                &mut dm,
                ENUM_DISPLAY_SETTINGS_FLAGS(0),
            )
        }
        .as_bool();
        if !ok {
            break;
        }
        if dm.dmBitsPerPel >= 32 {
            raw.push(DisplayMode {
                width: dm.dmPelsWidth,
                height: dm.dmPelsHeight,
                refresh_hz: dm.dmDisplayFrequency,
            });
        }
        idx += 1;
        if idx > 2048 {
            break;
        }
    }
    normalize_display_modes(raw)
}

/// Reads all active monitors with EDID names, live geometry, modes, DPI scales, and HDR states.
pub fn read_displays() -> Vec<MonitorConfig> {
    let ccd = query_ccd_metadata();
    let live = crate::dock::monitors::displays();
    let mut out = Vec::with_capacity(live.len());
    for (i, d) in live.into_iter().enumerate() {
        let gdi = d.name.clone();
        let gdi_w = wide(&gdi);
        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        let has_cur = unsafe {
            EnumDisplaySettingsExW(
                PCWSTR(gdi_w.as_ptr()),
                ENUM_CURRENT_SETTINGS,
                &mut dm,
                ENUM_DISPLAY_SETTINGS_FLAGS(0),
            )
        }
        .as_bool();
        let (x, y, width, height, refresh_hz, orientation) = if has_cur {
            let pos = unsafe { dm.Anonymous1.Anonymous2.dmPosition };
            let orient = unsafe { dm.Anonymous1.Anonymous2.dmDisplayOrientation.0 };
            (pos.x, pos.y, dm.dmPelsWidth, dm.dmPelsHeight, dm.dmDisplayFrequency, DisplayOrientation::from_dmdo(orient))
        } else {
            (
                d.info.rect.left,
                d.info.rect.top,
                d.info.rect.width().max(0) as u32,
                d.info.rect.height().max(0) as u32,
                60,
                DisplayOrientation::Landscape,
            )
        };
        let meta = ccd.get(&gdi.to_ascii_uppercase());
        let friendly = meta
            .map(|m| m.friendly.clone())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| gdi.trim_start_matches(r"\\.\").to_string());
        let modes = enum_modes_for(&gdi);
        let fallback_dpi = ((d.info.dpi as f32 / 96.0) * 100.0).round() as u32;
        out.push(MonitorConfig {
            number: i + 1,
            gdi_name: gdi,
            friendly_name: friendly,
            adapter_luid: meta.map_or((0, 0), |m| (m.adapter.HighPart, m.adapter.LowPart)),
            source_id: meta.map_or(0, |m| m.source_id),
            target_id: meta.map_or(0, |m| m.target_id),
            x,
            y,
            width,
            height,
            refresh_hz,
            orientation,
            primary: d.primary,
            dpi_percent: meta.map_or(fallback_dpi, |m| m.dpi_percent),
            recommended_dpi: meta.map_or(100, |m| m.recommended_dpi),
            scale_options: meta.map_or_else(|| vec![(0, 100), (1, 125), (2, 150)], |m| m.scale_options.clone()),
            hdr_supported: meta.is_some_and(|m| m.hdr_supported),
            hdr_enabled: meta.is_some_and(|m| m.hdr_enabled),
            modes,
        });
    }
    out.sort_by_key(|m| (!m.primary, m.x, m.y));
    for (idx, m) in out.iter_mut().enumerate() {
        m.number = idx + 1;
    }
    out
}

pub fn capture_display_snapshot() -> DisplaySnapshot {
    DisplaySnapshot {
        monitors: read_displays()
            .into_iter()
            .map(|m| SavedMonitorMode {
                gdi_name: m.gdi_name,
                x: m.x,
                y: m.y,
                width: m.width,
                height: m.height,
                refresh_hz: m.refresh_hz,
                orientation: m.orientation,
                primary: m.primary,
            })
            .collect(),
    }
}

/// Applies resolution, refresh rate, and orientation to one monitor, returning the pre-change
/// snapshot so the UI can revert within 15 seconds if the user doesn't confirm.
pub fn apply_display_mode(
    gdi_name: &str,
    width: u32,
    height: u32,
    refresh_hz: u32,
    orientation: DisplayOrientation,
) -> anyhow::Result<DisplaySnapshot> {
    let snap = capture_display_snapshot();
    let w = wide(gdi_name);
    let mut dm = DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..Default::default()
    };
    let ok = unsafe {
        EnumDisplaySettingsExW(PCWSTR(w.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm, ENUM_DISPLAY_SETTINGS_FLAGS(0))
    }
    .as_bool();
    anyhow::ensure!(ok, "Could not read current mode for {gdi_name}");

    let cur_orient = DisplayOrientation::from_dmdo(unsafe { dm.Anonymous1.Anonymous2.dmDisplayOrientation.0 });
    let (mut target_w, mut target_h) = (width, height);
    // If rotating between landscape and portrait, ensure dmPelsWidth/Height match the new orientation
    if cur_orient.is_portrait() != orientation.is_portrait() && ((orientation.is_portrait() && target_w > target_h) || (!orientation.is_portrait() && target_h > target_w)) {
        std::mem::swap(&mut target_w, &mut target_h);
    }

    dm.dmPelsWidth = target_w;
    dm.dmPelsHeight = target_h;
    dm.dmDisplayFrequency = refresh_hz;
    dm.Anonymous1.Anonymous2.dmDisplayOrientation = orientation.to_dmdo();
    dm.dmFields = DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY | DM_DISPLAYORIENTATION;

    let rc = unsafe {
        ChangeDisplaySettingsExW(PCWSTR(w.as_ptr()), Some(&dm), None, CDS_UPDATEREGISTRY, None)
    };
    anyhow::ensure!(rc == DISP_CHANGE_SUCCESSFUL, "ChangeDisplaySettingsExW failed ({})", rc.0);
    Ok(snap)
}

/// Applies multi-monitor positions and optional new primary display atomically.
/// Automatically translates all coordinates so the primary display sits at `(0, 0)` as Windows requires.
pub fn apply_display_layout(
    positions: &[(String, i32, i32)],
    primary_gdi: Option<&str>,
) -> anyhow::Result<DisplaySnapshot> {
    let snap = capture_display_snapshot();
    anyhow::ensure!(!positions.is_empty(), "No monitors provided");

    let primary_name = primary_gdi
        .map(str::to_string)
        .or_else(|| snap.monitors.iter().find(|m| m.primary).map(|m| m.gdi_name.clone()))
        .unwrap_or_else(|| positions[0].0.clone());

    let (orig_x, orig_y) = positions
        .iter()
        .find(|(n, _, _)| n.eq_ignore_ascii_case(&primary_name))
        .map(|(_, x, y)| (*x, *y))
        .unwrap_or((0, 0));

    for (gdi_name, x, y) in positions {
        let w = wide(gdi_name);
        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if !unsafe { EnumDisplaySettingsExW(PCWSTR(w.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm, ENUM_DISPLAY_SETTINGS_FLAGS(0)) }.as_bool() {
            continue;
        }
        dm.Anonymous1.Anonymous2.dmPosition = POINTL { x: x - orig_x, y: y - orig_y };
        dm.dmFields = DM_POSITION;
        let mut flags = CDS_UPDATEREGISTRY | CDS_NORESET;
        if gdi_name.eq_ignore_ascii_case(&primary_name) {
            flags |= CDS_SET_PRIMARY;
        }
        let rc = unsafe { ChangeDisplaySettingsExW(PCWSTR(w.as_ptr()), Some(&dm), None, flags, None) };
        anyhow::ensure!(rc == DISP_CHANGE_SUCCESSFUL, "Staging layout for {gdi_name} failed ({})", rc.0);
    }

    // Commit all staged monitor changes in one atomic transition
    let rc = unsafe { ChangeDisplaySettingsExW(PCWSTR::null(), None, None, CDS_TYPE(0), None) };
    anyhow::ensure!(rc == DISP_CHANGE_SUCCESSFUL, "Committing display layout failed ({})", rc.0);
    Ok(snap)
}

/// Restores all monitors to a previously captured [`DisplaySnapshot`].
pub fn revert_display_snapshot(snap: &DisplaySnapshot) -> anyhow::Result<()> {
    for m in &snap.monitors {
        let w = wide(&m.gdi_name);
        let mut dm = DEVMODEW {
            dmSize: std::mem::size_of::<DEVMODEW>() as u16,
            ..Default::default()
        };
        if !unsafe { EnumDisplaySettingsExW(PCWSTR(w.as_ptr()), ENUM_CURRENT_SETTINGS, &mut dm, ENUM_DISPLAY_SETTINGS_FLAGS(0)) }.as_bool() {
            continue;
        }
        dm.Anonymous1.Anonymous2.dmPosition = POINTL { x: m.x, y: m.y };
        dm.dmPelsWidth = m.width;
        dm.dmPelsHeight = m.height;
        dm.dmDisplayFrequency = m.refresh_hz;
        dm.Anonymous1.Anonymous2.dmDisplayOrientation = m.orientation.to_dmdo();
        dm.dmFields = DM_POSITION | DM_PELSWIDTH | DM_PELSHEIGHT | DM_DISPLAYFREQUENCY | DM_DISPLAYORIENTATION;
        let mut flags = CDS_UPDATEREGISTRY | CDS_NORESET;
        if m.primary {
            flags |= CDS_SET_PRIMARY;
        }
        let _ = unsafe { ChangeDisplaySettingsExW(PCWSTR(w.as_ptr()), Some(&dm), None, flags, None) };
    }
    let rc = unsafe { ChangeDisplaySettingsExW(PCWSTR::null(), None, None, CDS_TYPE(0), None) };
    anyhow::ensure!(rc == DISP_CHANGE_SUCCESSFUL, "Revert display settings failed ({})", rc.0);
    Ok(())
}

/// Changes a monitor's DPI scaling live via `DisplayConfigSetDeviceInfo(SET_DPI_SCALE)`.
pub fn set_display_scale(adapter_luid: (i32, u32), source_id: u32, relative_idx: i32) -> anyhow::Result<()> {
    let req = DisplayConfigSetDpiScale {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_TYPE(DISPLAYCONFIG_DEVICE_INFO_SET_DPI_SCALE),
            size: std::mem::size_of::<DisplayConfigSetDpiScale>() as u32,
            adapterId: LUID { LowPart: adapter_luid.1, HighPart: adapter_luid.0 },
            id: source_id,
        },
        scale_rel: relative_idx,
    };
    let rc = unsafe { DisplayConfigSetDeviceInfo(&req.header) };
    anyhow::ensure!(rc == 0, "DisplayConfigSetDeviceInfo(SET_DPI_SCALE) failed ({rc})");
    Ok(())
}

/// Toggles HDR (Advanced Color) on a monitor live via `DisplayConfigSetDeviceInfo`.
pub fn set_display_hdr(adapter_luid: (i32, u32), target_id: u32, enable: bool) -> anyhow::Result<()> {
    let mut req = DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE {
        header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
            r#type: DISPLAYCONFIG_DEVICE_INFO_SET_ADVANCED_COLOR_STATE,
            size: std::mem::size_of::<DISPLAYCONFIG_SET_ADVANCED_COLOR_STATE>() as u32,
            adapterId: LUID { LowPart: adapter_luid.1, HighPart: adapter_luid.0 },
            id: target_id,
        },
        ..Default::default()
    };
    req.Anonymous.value = u32::from(enable);
    let rc = unsafe { DisplayConfigSetDeviceInfo(&req.header) };
    anyhow::ensure!(rc == 0, "DisplayConfigSetDeviceInfo(SET_ADVANCED_COLOR_STATE) failed ({rc})");
    Ok(())
}

// ============================================================================ 2. Sound & Audio Devices

#[derive(Clone, Debug, PartialEq)]
pub struct AudioDeviceInfo {
    pub id: String,
    pub name: String,
    pub is_default: bool,
    pub is_comm_default: bool,
    pub volume: f32,
    pub muted: bool,
    /// e.g. `"48.0 kHz · 32-bit · 2ch"`
    pub format: String,
}

#[derive(Clone, Debug, Default)]
pub struct SoundSnapshot {
    pub outputs: Vec<AudioDeviceInfo>,
    pub inputs: Vec<AudioDeviceInfo>,
    pub mixer: Vec<crate::appvolume::MixerDevice>,
}

fn ensure_mta() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
}

fn read_device_format(dev: &IMMDevice) -> String {
    unsafe {
        let Ok(client) = dev.Activate::<IAudioClient>(CLSCTX_ALL, None) else {
            return String::new();
        };
        let Ok(ptr) = client.GetMixFormat() else {
            return String::new();
        };
        if ptr.is_null() {
            return String::new();
        }
        let wf: WAVEFORMATEX = *ptr;
        CoTaskMemFree(Some(ptr as *const c_void));
        let samples = { wf.nSamplesPerSec };
        let channels = { wf.nChannels };
        let bits = { wf.wBitsPerSample };
        let khz = samples as f32 / 1000.0;
        let ch = match channels {
            1 => "Mono".to_string(),
            2 => "Stereo".to_string(),
            n => format!("{n}ch"),
        };
        format!("{khz:.1} kHz · {bits}-bit · {ch}")
    }
}

fn enumerate_flow_devices(en: &IMMDeviceEnumerator, flow: EDataFlow) -> Vec<AudioDeviceInfo> {
    let default_id = unsafe { en.GetDefaultAudioEndpoint(flow, eConsole).ok().and_then(|d| crate::sysstatus::audio::device_id(&d)) };
    let comm_id = unsafe { en.GetDefaultAudioEndpoint(flow, eCommunications).ok().and_then(|d| crate::sysstatus::audio::device_id(&d)) };
    let Ok(coll) = (unsafe { en.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) }) else {
        return Vec::new();
    };
    let count = unsafe { coll.GetCount().unwrap_or(0) };
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count {
        let Ok(dev) = (unsafe { coll.Item(i) }) else { continue };
        let Some(id) = (unsafe { crate::sysstatus::audio::device_id(&dev) }) else { continue };
        let name = unsafe { crate::sysstatus::audio::friendly_name(&dev) }.unwrap_or_else(|| id.clone());
        let (volume, muted) = unsafe {
            dev.Activate::<IAudioEndpointVolume>(CLSCTX_ALL, None)
                .map(|ep| {
                    (
                        ep.GetMasterVolumeLevelScalar().unwrap_or(0.0),
                        ep.GetMute().map(|b| b.as_bool()).unwrap_or(false),
                    )
                })
                .unwrap_or((0.0, false))
        };
        let format = read_device_format(&dev);
        out.push(AudioDeviceInfo {
            is_default: default_id.as_deref() == Some(id.as_str()),
            is_comm_default: comm_id.as_deref() == Some(id.as_str()),
            id,
            name,
            volume,
            muted,
            format,
        });
    }
    out.sort_by_key(|d| (!d.is_default, !d.is_comm_default, d.name.to_ascii_lowercase()));
    out
}

/// Reads all active output/input audio devices (with sample-rate/bit-depth info) and per-app Volume Mixer.
pub fn read_sound_snapshot() -> SoundSnapshot {
    ensure_mta();
    let Ok(en) = (unsafe { CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) }) else {
        return SoundSnapshot::default();
    };
    SoundSnapshot {
        outputs: enumerate_flow_devices(&en, eRender),
        inputs: enumerate_flow_devices(&en, eCapture),
        mixer: crate::appvolume::mixer(),
    }
}

#[windows::core::interface("f8679f50-850a-41cf-9c72-430f290290c8")]
unsafe trait IPolicyConfigHub: windows::core::IUnknown {
    fn GetMixFormat(&self, id: *const u16, format: *mut *mut c_void) -> windows::core::HRESULT;
    fn GetDeviceFormat(&self, id: *const u16, default: i32, format: *mut *mut c_void) -> windows::core::HRESULT;
    fn ResetDeviceFormat(&self, id: *const u16) -> windows::core::HRESULT;
    fn SetDeviceFormat(&self, id: *const u16, endpoint: *mut c_void, mix: *mut c_void) -> windows::core::HRESULT;
    fn GetProcessingPeriod(&self, id: *const u16, default: i32, usual: *mut i64, least: *mut i64) -> windows::core::HRESULT;
    fn SetProcessingPeriod(&self, id: *const u16, period: *mut i64) -> windows::core::HRESULT;
    fn GetShareMode(&self, id: *const u16, mode: *mut c_void) -> windows::core::HRESULT;
    fn SetShareMode(&self, id: *const u16, mode: *mut c_void) -> windows::core::HRESULT;
    fn GetPropertyValue(&self, id: *const u16, key: *const windows::Win32::Foundation::PROPERTYKEY, value: *mut c_void) -> windows::core::HRESULT;
    fn SetPropertyValue(&self, id: *const u16, key: *const windows::Win32::Foundation::PROPERTYKEY, value: *mut c_void) -> windows::core::HRESULT;
    fn SetDefaultEndpoint(&self, id: *const u16, role: i32) -> windows::core::HRESULT;
    fn SetEndpointVisibility(&self, id: *const u16, visible: i32) -> windows::core::HRESULT;
}

const POLICY_CONFIG_CLSID: GUID = GUID::from_u128(0x870af99c_171d_4f9e_af0d_e63df40c2bc9);

/// Sets an audio output or input device as default (`comm_only = true` sets `eCommunications`;
/// `comm_only = false` sets both `eMultimedia` and `eConsole`).
pub fn set_default_audio_device(id: &str, comm_only: bool) -> anyhow::Result<()> {
    ensure_mta();
    let policy: IPolicyConfigHub = unsafe { CoCreateInstance(&POLICY_CONFIG_CLSID, None, CLSCTX_ALL) }
        .context("CoCreateInstance(CPolicyConfigClient)")?;
    let w = wide(id);
    let roles: &[ERole] = if comm_only { &[eCommunications] } else { &[eMultimedia, eConsole] };
    for role in roles {
        unsafe { policy.SetDefaultEndpoint(w.as_ptr(), role.0).ok()? };
    }
    Ok(())
}

/// Sets the volume and/or mute state of any audio endpoint by ID (output or microphone).
pub fn set_endpoint_audio(id: &str, volume: Option<f32>, muted: Option<bool>) -> anyhow::Result<()> {
    ensure_mta();
    let en: IMMDeviceEnumerator = unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)? };
    let w = wide(id);
    let dev = unsafe { en.GetDevice(PCWSTR(w.as_ptr()))? };
    let ep: IAudioEndpointVolume = unsafe { dev.Activate(CLSCTX_ALL, None)? };
    if let Some(v) = volume {
        let clamped = v.clamp(0.0, 1.0);
        unsafe { ep.SetMasterVolumeLevelScalar(clamped, std::ptr::null())? };
        if clamped > 0.0 && muted.is_none() {
            let _ = unsafe { ep.SetMute(false, std::ptr::null()) };
        }
    }
    if let Some(m) = muted {
        unsafe { ep.SetMute(m, std::ptr::null())? };
    }
    Ok(())
}

/// Toggles mute on all active audio sessions belonging to `app_name` on `device_id`.
pub fn set_mixer_app_mute(device_id: &str, app_name: &str, muted: bool) {
    use windows::Win32::Media::Audio::{
        AudioSessionStateExpired, IAudioSessionControl2, IAudioSessionManager2, ISimpleAudioVolume,
    };
    use windows::core::Interface;
    ensure_mta();
    let Ok(en) = (unsafe { CoCreateInstance::<_, IMMDeviceEnumerator>(&MMDeviceEnumerator, None, CLSCTX_ALL) }) else {
        return;
    };
    let w = wide(device_id);
    let Ok(dev) = (unsafe { en.GetDevice(PCWSTR(w.as_ptr())) }) else { return };
    let Ok(mgr) = (unsafe { dev.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None) }) else { return };
    let Ok(iter) = (unsafe { mgr.GetSessionEnumerator() }) else { return };
    let count = unsafe { iter.GetCount().unwrap_or(0) };
    for i in 0..count {
        let Ok(ctrl) = (unsafe { iter.GetSession(i) }) else { continue };
        if unsafe { ctrl.GetState() }.ok() == Some(AudioSessionStateExpired) {
            continue;
        }
        let Ok(c2) = ctrl.cast::<IAudioSessionControl2>() else { continue };
        let is_sys = unsafe { c2.IsSystemSoundsSession() }.is_ok();
        let pid = unsafe { c2.GetProcessId().unwrap_or(0) };
        let name = if is_sys {
            String::new()
        } else {
            let exe = crate::tasklist::process_exe_path(pid);
            exe.as_deref()
                .and_then(|p| p.file_stem())
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_else(|| format!("PID {pid}"))
        };
        if name.eq_ignore_ascii_case(app_name) {
            if let Ok(vol) = ctrl.cast::<ISimpleAudioVolume>() {
                let _ = unsafe { vol.SetMute(muted, std::ptr::null()) };
            }
        }
    }
}

// ============================================================================ 3. Power Plans & Timeouts

const GUID_VIDEO_SUBGROUP: GUID = GUID::from_u128(0x7516b95f_f776_4464_8c53_06167f40cc99);
const GUID_VIDEO_POWERDOWN_TIMEOUT: GUID = GUID::from_u128(0x3c0bc021_c8a8_4e07_a973_6b14cbcb2b7e);
const GUID_SLEEP_SUBGROUP: GUID = GUID::from_u128(0x238c9fa8_0aad_41ed_83f4_97be242c8f20);
const GUID_STANDBY_TIMEOUT: GUID = GUID::from_u128(0x29f6c1db_86da_48c5_9fdb_f2b67b1f44da);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PowerPlan {
    pub guid: String,
    pub name: String,
    pub active: bool,
}

#[derive(Clone, Debug, Default)]
pub struct PowerSnapshot {
    pub plans: Vec<PowerPlan>,
    /// Minutes until screen turns off (`0` = Never).
    pub screen_ac_mins: u32,
    pub screen_dc_mins: u32,
    /// Minutes until PC sleeps (`0` = Never).
    pub sleep_ac_mins: u32,
    pub sleep_dc_mins: u32,
    pub battery: crate::sysstatus::power::BatterySnapshot,
}

pub fn format_guid(g: GUID) -> String {
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2],
        g.data4[3],
        g.data4[4],
        g.data4[5],
        g.data4[6],
        g.data4[7],
    )
}

pub fn parse_guid(s: &str) -> Option<GUID> {
    let hex: String = s.chars().filter(|c| c.is_ascii_hexdigit()).collect();
    if hex.len() != 32 {
        return None;
    }
    let u = u128::from_str_radix(&hex, 16).ok()?;
    Some(GUID::from_u128(u))
}

fn read_plan_friendly_name(guid: &GUID) -> String {
    let mut size = 0u32;
    let _ = unsafe { PowerReadFriendlyName(None, Some(guid), None, None, None, &mut size) };
    if size < 2 || size > 4096 {
        return format_guid(*guid);
    }
    let mut buf = vec![0u8; size as usize];
    if unsafe { PowerReadFriendlyName(None, Some(guid), None, None, Some(buf.as_mut_ptr()), &mut size) } != ERROR_SUCCESS {
        return format_guid(*guid);
    }
    let units: Vec<u16> = buf[..size as usize]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    let end = units.iter().position(|&c| c == 0).unwrap_or(units.len());
    let name = String::from_utf16_lossy(&units[..end]).trim().to_string();
    if name.is_empty() { format_guid(*guid) } else { name }
}

fn active_scheme_guid() -> Option<GUID> {
    let mut ptr: *mut GUID = std::ptr::null_mut();
    if unsafe { PowerGetActiveScheme(None, &mut ptr) } != ERROR_SUCCESS || ptr.is_null() {
        return None;
    }
    let g = unsafe { *ptr };
    unsafe {
        let _ = windows::Win32::Foundation::LocalFree(Some(windows::Win32::Foundation::HLOCAL(ptr as *mut c_void)));
    }
    Some(g)
}

/// Reads all Windows Power Plans, active scheme, AC/DC screen & sleep timeouts, and battery state.
pub fn read_power_snapshot() -> PowerSnapshot {
    let active = active_scheme_guid();
    let mut plans = Vec::new();
    for idx in 0..32u32 {
        let mut guid = GUID::zeroed();
        let mut size = std::mem::size_of::<GUID>() as u32;
        let rc = unsafe {
            PowerEnumerate(
                None,
                None,
                None,
                ACCESS_SCHEME,
                idx,
                Some((&mut guid as *mut GUID).cast::<u8>()),
                &mut size,
            )
        };
        if rc != ERROR_SUCCESS {
            break;
        }
        plans.push(PowerPlan {
            guid: format_guid(guid),
            name: read_plan_friendly_name(&guid),
            active: active == Some(guid),
        });
    }

    let read_ac_dc = |sub: &GUID, setting: &GUID| -> (u32, u32) {
        let Some(ref act) = active else { return (0, 0) };
        let (mut ac, mut dc) = (0u32, 0u32);
        let _ = unsafe { PowerReadACValueIndex(None, Some(act), Some(sub), Some(setting), &mut ac) };
        let _ = unsafe { PowerReadDCValueIndex(None, Some(act), Some(sub), Some(setting), &mut dc) };
        (ac / 60, dc / 60)
    };
    let (screen_ac_mins, screen_dc_mins) = read_ac_dc(&GUID_VIDEO_SUBGROUP, &GUID_VIDEO_POWERDOWN_TIMEOUT);
    let (sleep_ac_mins, sleep_dc_mins) = read_ac_dc(&GUID_SLEEP_SUBGROUP, &GUID_STANDBY_TIMEOUT);

    PowerSnapshot {
        plans,
        screen_ac_mins,
        screen_dc_mins,
        sleep_ac_mins,
        sleep_dc_mins,
        battery: crate::sysstatus::power::read(),
    }
}

/// Activates a Windows Power Plan by GUID string.
pub fn set_active_power_plan(guid_str: &str) -> anyhow::Result<()> {
    let guid = parse_guid(guid_str).context("Invalid power plan GUID")?;
    let rc = unsafe { PowerSetActiveScheme(None, Some(&guid)) };
    anyhow::ensure!(rc == ERROR_SUCCESS, "PowerSetActiveScheme failed ({})", rc.0);
    Ok(())
}

/// Updates the active Power Plan's screen-off or sleep timeout (`minutes = 0` means Never).
pub fn set_power_timeout(is_sleep: bool, on_ac: bool, minutes: u32) -> anyhow::Result<()> {
    let act = active_scheme_guid().context("No active power scheme")?;
    let (sub, setting) = if is_sleep {
        (&GUID_SLEEP_SUBGROUP, &GUID_STANDBY_TIMEOUT)
    } else {
        (&GUID_VIDEO_SUBGROUP, &GUID_VIDEO_POWERDOWN_TIMEOUT)
    };
    let secs = minutes.saturating_mul(60);
    if on_ac {
        let rc = unsafe { PowerWriteACValueIndex(None, &act, Some(sub), Some(setting), secs) };
        anyhow::ensure!(rc == ERROR_SUCCESS, "PowerWriteACValueIndex failed ({})", rc.0);
    } else {
        let rc = unsafe { PowerWriteDCValueIndex(None, &act, Some(sub), Some(setting), secs) };
        anyhow::ensure!(rc == 0, "PowerWriteDCValueIndex failed ({rc})");
    }
    // Re-apply active scheme so Windows' power manager picks up the new timeout immediately
    let _ = unsafe { PowerSetActiveScheme(None, Some(&act)) };
    Ok(())
}

// ============================================================================ 4. Personalization

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum WallpaperFit {
    #[default]
    Fill,
    Fit,
    Stretch,
    Tile,
    Center,
    Span,
}

impl WallpaperFit {
    pub const ALL: [Self; 6] = [Self::Fill, Self::Fit, Self::Stretch, Self::Tile, Self::Center, Self::Span];

    pub fn from_registry(style: &str, tile: &str) -> Self {
        if tile.trim() == "1" {
            return Self::Tile;
        }
        match style.trim() {
            "0" => Self::Center,
            "2" => Self::Stretch,
            "6" => Self::Fit,
            "22" => Self::Span,
            _ => Self::Fill,
        }
    }

    pub fn to_registry(self) -> (&'static str, &'static str) {
        match self {
            Self::Fill => ("10", "0"),
            Self::Fit => ("6", "0"),
            Self::Stretch => ("2", "0"),
            Self::Tile => ("0", "1"),
            Self::Center => ("0", "0"),
            Self::Span => ("22", "0"),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PersonalizationSnapshot {
    pub apps_dark: bool,
    pub system_dark: bool,
    pub transparency: bool,
    pub accent_rgb: u32,
    pub accent_on_titlebars: bool,
    pub wallpaper_path: String,
    pub wallpaper_fit: WallpaperFit,
    pub cursor_size: u32,
}

pub fn read_personalization() -> PersonalizationSnapshot {
    let pers = windows_registry::CURRENT_USER
        .open(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
        .ok();
    let apps_dark = pers.as_ref().and_then(|k| k.get_u32("AppsUseLightTheme").ok()).unwrap_or(0) == 0;
    let system_dark = pers.as_ref().and_then(|k| k.get_u32("SystemUsesLightTheme").ok()).unwrap_or(0) == 0;
    let transparency = pers.as_ref().and_then(|k| k.get_u32("EnableTransparency").ok()).unwrap_or(1) != 0;

    let dwm = windows_registry::CURRENT_USER
        .open(r"Software\Microsoft\Windows\DWM")
        .ok();
    let accent_on_titlebars = dwm.as_ref().and_then(|k| k.get_u32("ColorPrevalence").ok()).unwrap_or(0) != 0;
    let accent_rgb = crate::accent::color();

    let desk = windows_registry::CURRENT_USER.open(r"Control Panel\Desktop").ok();
    let wallpaper_path = desk.as_ref().and_then(|k| k.get_string("WallPaper").ok()).unwrap_or_default();
    let style = desk.as_ref().and_then(|k| k.get_string("WallpaperStyle").ok()).unwrap_or_else(|| "10".into());
    let tile = desk.as_ref().and_then(|k| k.get_string("TileWallpaper").ok()).unwrap_or_else(|| "0".into());
    let wallpaper_fit = WallpaperFit::from_registry(&style, &tile);

    let cursor_size = windows_registry::CURRENT_USER
        .open(r"Control Panel\Cursors")
        .ok()
        .and_then(|k| k.get_u32("CursorBaseSize").ok())
        .unwrap_or(32);

    PersonalizationSnapshot {
        apps_dark,
        system_dark,
        transparency,
        accent_rgb,
        accent_on_titlebars,
        wallpaper_path,
        wallpaper_fit,
        cursor_size,
    }
}

fn broadcast_setting_change(section: &str) {
    let w = wide(section);
    unsafe {
        let _ = SendMessageTimeoutW(
            HWND_BROADCAST,
            WM_SETTINGCHANGE,
            WPARAM(0),
            LPARAM(w.as_ptr() as isize),
            SMTO_ABORTIFHUNG,
            1500,
            None,
        );
    }
}

/// Updates Windows Apps & System Dark/Light theme and notifies all top-level apps live.
pub fn set_windows_theme(apps_dark: bool, system_dark: bool) -> anyhow::Result<()> {
    let key = windows_registry::CURRENT_USER
        .create(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")?;
    key.set_u32("AppsUseLightTheme", u32::from(!apps_dark))?;
    key.set_u32("SystemUsesLightTheme", u32::from(!system_dark))?;
    broadcast_setting_change("ImmersiveColorSet");
    Ok(())
}

/// Toggles Windows system Transparency effects (`EnableTransparency`).
pub fn set_windows_transparency(enabled: bool) -> anyhow::Result<()> {
    let key = windows_registry::CURRENT_USER
        .create(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")?;
    key.set_u32("EnableTransparency", u32::from(enabled))?;
    broadcast_setting_change("ImmersiveColorSet");
    Ok(())
}

/// Updates Windows' DWM / Explorer accent color (`0xRRGGBB`) and titlebar accent preference.
pub fn set_windows_accent(rgb: u32, show_on_titlebars: bool) -> anyhow::Result<()> {
    let r = (rgb >> 16) & 0xFF;
    let g = (rgb >> 8) & 0xFF;
    let b = rgb & 0xFF;
    // Windows DWM AccentColor is ABGR (`0xFFBBGGRR`), ColorizationColor is ARGB (`0xC4RRGGBB`)
    let abgr = 0xFF00_0000 | (b << 16) | (g << 8) | r;
    let argb = 0xC400_0000 | (r << 16) | (g << 8) | b;

    let dwm = windows_registry::CURRENT_USER.create(r"Software\Microsoft\Windows\DWM")?;
    dwm.set_u32("AccentColor", abgr)?;
    dwm.set_u32("ColorizationColor", argb)?;
    dwm.set_u32("ColorizationAfterglow", argb)?;
    dwm.set_u32("ColorPrevalence", u32::from(show_on_titlebars))?;

    if let Ok(exp) = windows_registry::CURRENT_USER.create(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Accent") {
        let _ = exp.set_u32("AccentColorMenu", abgr);
        let _ = exp.set_u32("StartColorMenu", abgr);
    }
    broadcast_setting_change("ImmersiveColorSet");
    Ok(())
}

/// Sets the desktop wallpaper fit mode (`Fill`/`Fit`/`Stretch`/`Tile`/`Center`/`Span`) and reapplies the current image.
pub fn set_wallpaper_fit(fit: WallpaperFit) -> anyhow::Result<()> {
    let (style, tile) = fit.to_registry();
    let desk = windows_registry::CURRENT_USER.create(r"Control Panel\Desktop")?;
    desk.set_string("WallpaperStyle", style)?;
    desk.set_string("TileWallpaper", tile)?;
    let wp = desk.get_string("WallPaper").unwrap_or_default();
    if !wp.is_empty() && Path::new(&wp).is_file() {
        let _ = crate::fileactions::set_wallpaper(Path::new(&wp));
    } else {
        broadcast_setting_change("Control Panel\\Desktop");
    }
    Ok(())
}

/// Applies a new wallpaper image file directly via `SPI_SETDESKWALLPAPER`.
pub fn set_wallpaper_file(path: &Path) -> anyhow::Result<()> {
    crate::fileactions::set_wallpaper(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpi_scale_decoder_maps_recommended_and_current_steps() {
        // min=-2 means recommended is index 2 (150%); cur=-1 means 125%; max=2 means up to 200% (index 4)
        let (cur, rec, opts) = decode_dpi_scale_table(-2, -1, 2);
        assert_eq!(cur, 125);
        assert_eq!(rec, 150);
        assert_eq!(opts, vec![(-2, 100), (-1, 125), (0, 150), (1, 175), (2, 200)]);
    }

    #[test]
    fn display_mode_normalizer_sorts_and_filters() {
        let modes = normalize_display_modes(vec![
            DisplayMode { width: 640, height: 480, refresh_hz: 60 },
            DisplayMode { width: 1920, height: 1080, refresh_hz: 60 },
            DisplayMode { width: 2560, height: 1440, refresh_hz: 144 },
            DisplayMode { width: 2560, height: 1440, refresh_hz: 280 },
            DisplayMode { width: 2560, height: 1440, refresh_hz: 280 },
        ]);
        assert_eq!(modes.len(), 3);
        assert_eq!(modes[0], DisplayMode { width: 2560, height: 1440, refresh_hz: 280 });
        assert_eq!(unique_resolutions(&modes), vec![(2560, 1440), (1920, 1080)]);
        assert_eq!(refresh_rates_for(&modes, 2560, 1440), vec![280, 144]);
    }

    #[test]
    fn snap_monitor_position_snaps_edge_to_edge_without_overlap() {
        let primary = [(0, 0, 2560, 1440)];
        // Dragging a 1920x1080 display near the right edge snaps cleanly to x=2560, y=0
        let (sx, sy) = snap_monitor_position(2500, 30, 1920, 1080, &primary);
        assert_eq!((sx, sy), (2560, 0));
        // Dragging near the left edge snaps to x=-1920
        let (lx, ly) = snap_monitor_position(-1880, 20, 1920, 1080, &primary);
        assert_eq!((lx, ly), (-1920, 0));
    }

    #[test]
    fn guid_round_trip_and_wallpaper_fit_mapping() {
        let s = format_guid(GUID_VIDEO_SUBGROUP);
        assert_eq!(parse_guid(&s), Some(GUID_VIDEO_SUBGROUP));
        for fit in WallpaperFit::ALL {
            let (st, tile) = fit.to_registry();
            assert_eq!(WallpaperFit::from_registry(st, tile), fit);
        }
    }

    #[test]
    fn live_reads_succeed_on_windows() {
        let displays = read_displays();
        assert!(!displays.is_empty(), "at least one display must be detected");
        let power = read_power_snapshot();
        assert!(!power.plans.is_empty(), "at least one power plan must be enumerated");
        let pers = read_personalization();
        assert!(pers.cursor_size >= 16);
    }
}
