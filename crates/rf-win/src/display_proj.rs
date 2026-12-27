//! Win32 display projection queries and topology switching (`Win+P`: PC screen only,
//! Duplicate, Extend, Second screen only) using `QueryDisplayConfig` and `SetDisplayConfig`.
//! Blocking Win32 calls — always invoke off the UI thread.

use std::collections::HashSet;

use windows::Win32::Devices::Display::{
    DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_TOPOLOGY_CLONE, DISPLAYCONFIG_TOPOLOGY_EXTEND,
    DISPLAYCONFIG_TOPOLOGY_EXTERNAL, DISPLAYCONFIG_TOPOLOGY_ID, DISPLAYCONFIG_TOPOLOGY_INTERNAL, GetDisplayConfigBufferSizes,
    QDC_ALL_PATHS, QDC_DATABASE_CURRENT, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig, SDC_APPLY, SDC_TOPOLOGY_CLONE,
    SDC_TOPOLOGY_EXTEND, SDC_TOPOLOGY_EXTERNAL, SDC_TOPOLOGY_INTERNAL, SET_DISPLAY_CONFIG_FLAGS, SetDisplayConfig,
};
use windows::Win32::Foundation::ERROR_SUCCESS;

/// The four standard Windows display projection modes (`Win+P`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProjectionMode {
    /// PC screen only (`SDC_TOPOLOGY_INTERNAL`).
    Internal,
    /// Duplicate (`SDC_TOPOLOGY_CLONE`).
    Clone,
    /// Extend (`SDC_TOPOLOGY_EXTEND`).
    Extend,
    /// Second screen only (`SDC_TOPOLOGY_EXTERNAL`).
    External,
}

impl ProjectionMode {
    pub const ALL: [ProjectionMode; 4] = [
        ProjectionMode::Internal,
        ProjectionMode::Clone,
        ProjectionMode::Extend,
        ProjectionMode::External,
    ];

    pub const fn index(self) -> usize {
        match self {
            ProjectionMode::Internal => 0,
            ProjectionMode::Clone => 1,
            ProjectionMode::Extend => 2,
            ProjectionMode::External => 3,
        }
    }

    pub const fn next(self) -> Self {
        Self::ALL[(self.index() + 1) % Self::ALL.len()]
    }

    pub const fn prev(self) -> Self {
        Self::ALL[(self.index() + Self::ALL.len() - 1) % Self::ALL.len()]
    }

    pub const fn from_topology_bits(bits: i32) -> Option<Self> {
        if bits == DISPLAYCONFIG_TOPOLOGY_INTERNAL.0 {
            Some(ProjectionMode::Internal)
        } else if bits == DISPLAYCONFIG_TOPOLOGY_CLONE.0 {
            Some(ProjectionMode::Clone)
        } else if bits == DISPLAYCONFIG_TOPOLOGY_EXTEND.0 {
            Some(ProjectionMode::Extend)
        } else if bits == DISPLAYCONFIG_TOPOLOGY_EXTERNAL.0 {
            Some(ProjectionMode::External)
        } else {
            None
        }
    }

    const fn sdc_flag(self) -> SET_DISPLAY_CONFIG_FLAGS {
        match self {
            ProjectionMode::Internal => SDC_TOPOLOGY_INTERNAL,
            ProjectionMode::Clone => SDC_TOPOLOGY_CLONE,
            ProjectionMode::Extend => SDC_TOPOLOGY_EXTEND,
            ProjectionMode::External => SDC_TOPOLOGY_EXTERNAL,
        }
    }
}

/// Snapshot of the machine's current display topology and connected display count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DisplayState {
    pub active: Option<ProjectionMode>,
    pub connected_displays: usize,
    pub active_displays: usize,
}

/// Queries the current Windows display projection topology and connected display count.
pub fn query() -> DisplayState {
    let active = query_topology();
    let active_displays = count_unique_targets(QDC_ONLY_ACTIVE_PATHS, false);
    let connected_displays = count_unique_targets(QDC_ALL_PATHS, true).max(active_displays);
    DisplayState { active, connected_displays, active_displays }
}

fn query_topology() -> Option<ProjectionMode> {
    let flags = QDC_DATABASE_CURRENT;
    let mut num_paths = 0u32;
    let mut num_modes = 0u32;
    if unsafe { GetDisplayConfigBufferSizes(flags, &mut num_paths, &mut num_modes) } != ERROR_SUCCESS {
        return None;
    }
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); num_paths as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); num_modes as usize];
    let mut topo = DISPLAYCONFIG_TOPOLOGY_ID::default();
    let err = unsafe {
        QueryDisplayConfig(
            flags,
            &mut num_paths,
            paths.as_mut_ptr(),
            &mut num_modes,
            modes.as_mut_ptr(),
            Some(&mut topo),
        )
    };
    if err != ERROR_SUCCESS {
        return None;
    }
    ProjectionMode::from_topology_bits(topo.0)
}

fn count_unique_targets(flags: windows::Win32::Devices::Display::QUERY_DISPLAY_CONFIG_FLAGS, require_available: bool) -> usize {
    let mut num_paths = 0u32;
    let mut num_modes = 0u32;
    if unsafe { GetDisplayConfigBufferSizes(flags, &mut num_paths, &mut num_modes) } != ERROR_SUCCESS || num_paths == 0 {
        return 0;
    }
    let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); num_paths as usize];
    let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); num_modes as usize];
    let err = unsafe {
        QueryDisplayConfig(
            flags,
            &mut num_paths,
            paths.as_mut_ptr(),
            &mut num_modes,
            modes.as_mut_ptr(),
            None,
        )
    };
    if err != ERROR_SUCCESS {
        return 0;
    }
    let mut seen: HashSet<(i32, u32, u32)> = HashSet::new();
    for p in paths.into_iter().take(num_paths as usize) {
        if require_available && !p.targetInfo.targetAvailable.as_bool() {
            continue;
        }
        let aid = p.targetInfo.adapterId;
        seen.insert((aid.HighPart, aid.LowPart, p.targetInfo.id));
    }
    seen.len()
}

/// Switches the active Windows display topology to `mode`.
pub fn apply(mode: ProjectionMode) -> anyhow::Result<()> {
    let rc = unsafe { SetDisplayConfig(None, None, SDC_APPLY | mode.sdc_flag()) };
    if rc == ERROR_SUCCESS.0 as i32 {
        Ok(())
    } else {
        Err(anyhow::anyhow!("SetDisplayConfig({mode:?}) failed with Win32 error {rc}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projection_mode_cycles_in_both_directions() {
        let mut m = ProjectionMode::Internal;
        for expected in [ProjectionMode::Clone, ProjectionMode::Extend, ProjectionMode::External, ProjectionMode::Internal] {
            m = m.next();
            assert_eq!(m, expected);
        }
        assert_eq!(ProjectionMode::Internal.prev(), ProjectionMode::External);
        assert_eq!(ProjectionMode::Clone.prev(), ProjectionMode::Internal);
    }

    #[test]
    fn topology_bits_decode_all_four_modes() {
        assert_eq!(ProjectionMode::from_topology_bits(DISPLAYCONFIG_TOPOLOGY_INTERNAL.0), Some(ProjectionMode::Internal));
        assert_eq!(ProjectionMode::from_topology_bits(DISPLAYCONFIG_TOPOLOGY_CLONE.0), Some(ProjectionMode::Clone));
        assert_eq!(ProjectionMode::from_topology_bits(DISPLAYCONFIG_TOPOLOGY_EXTEND.0), Some(ProjectionMode::Extend));
        assert_eq!(ProjectionMode::from_topology_bits(DISPLAYCONFIG_TOPOLOGY_EXTERNAL.0), Some(ProjectionMode::External));
        assert_eq!(ProjectionMode::from_topology_bits(0), None);
    }

    #[test]
    fn query_reads_live_display_state_without_changing_anything() {
        let state = query();
        assert!(state.connected_displays >= 1 || state.active_displays == 0);
    }
}
