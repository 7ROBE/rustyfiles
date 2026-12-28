//! Pure-Rust Hybrid Window Tiling & Snap Zone layout engine (`rf-core`).
//!
//! Zero Win32 dependencies: handles BSP, Master-Stack, Columns, Monocle, Floating,
//! Snap Layout presets, custom FancyZones-style zone editing, geometric directional
//! focus/swap, gap arithmetic, and per-(monitor, desktop) workspace state.

use std::collections::{HashMap, HashSet};

/// Pixel rectangle in screen coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct TileRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl TileRect {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self { left, top, right, bottom }
    }

    pub const fn from_xywh(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { left: x, top: y, right: x + w, bottom: y + h }
    }

    pub const fn width(self) -> i32 {
        let d = self.right - self.left;
        if d > 0 { d } else { 0 }
    }

    pub const fn height(self) -> i32 {
        let d = self.bottom - self.top;
        if d > 0 { d } else { 0 }
    }

    pub const fn center(self) -> (i32, i32) {
        ((self.left + self.right) / 2, (self.top + self.bottom) / 2)
    }

    pub const fn contains(self, x: i32, y: i32) -> bool {
        x >= self.left && x < self.right && y >= self.top && y < self.bottom
    }

    pub fn inset(self, gap: i32) -> Self {
        let g = gap.max(0);
        let l = self.left + g;
        let t = self.top + g;
        let r = (self.right - g).max(l + 64);
        let b = (self.bottom - g).max(t + 64);
        Self::new(l, t, r, b)
    }
}

/// Active tiling mode for a (monitor, desktop) workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TilingMode {
    #[default]
    Floating,
    Bsp,
    MasterStack,
    Columns,
    Monocle,
}

impl TilingMode {
    pub const ALL: [TilingMode; 5] = [
        TilingMode::Floating,
        TilingMode::Bsp,
        TilingMode::MasterStack,
        TilingMode::Columns,
        TilingMode::Monocle,
    ];

    pub const fn is_auto(self) -> bool {
        !matches!(self, TilingMode::Floating)
    }

    pub const fn next(self) -> Self {
        match self {
            TilingMode::Floating => TilingMode::Bsp,
            TilingMode::Bsp => TilingMode::MasterStack,
            TilingMode::MasterStack => TilingMode::Columns,
            TilingMode::Columns => TilingMode::Monocle,
            TilingMode::Monocle => TilingMode::Floating,
        }
    }

    /// Compact 3-letter badge for the Dock tiling mode pill.
    pub const fn short_badge(self) -> &'static str {
        match self {
            TilingMode::Floating => "FLT",
            TilingMode::Bsp => "BSP",
            TilingMode::MasterStack => "STK",
            TilingMode::Columns => "COL",
            TilingMode::Monocle => "MON",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

/// A normalized zone rectangle (`0.0..=1.0` relative to a monitor's work area).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ZoneRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl ZoneRect {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    /// Converts this normalized zone into screen pixel coordinates inside `work`, applying
    /// `outer_gap` on monitor perimeter edges and half `inner_gap` on shared internal seams.
    pub fn to_pixel_rect(self, work: TileRect, outer_gap: i32, inner_gap: i32) -> TileRect {
        let og = outer_gap.max(0);
        let hg = (inner_gap.max(0)) / 2;
        let hg_rem = inner_gap.max(0) - hg;
        let ww = work.width() as f32;
        let wh = work.height() as f32;

        let raw_l = work.left + (self.x * ww).round() as i32;
        let raw_t = work.top + (self.y * wh).round() as i32;
        let raw_r = work.left + ((self.x + self.w) * ww).round() as i32;
        let raw_b = work.top + ((self.y + self.h) * wh).round() as i32;

        let l = raw_l + if self.x <= 0.005 { og } else { hg };
        let t = raw_t + if self.y <= 0.005 { og } else { hg };
        let r = raw_r - if self.x + self.w >= 0.995 { og } else { hg_rem };
        let b = raw_b - if self.y + self.h >= 0.995 { og } else { hg_rem };
        TileRect::new(l, t, r.max(l + 64), b.max(t + 64))
    }
}

/// Built-in Snap Layout presets shown in `Win+Z` and usable as templates in the Zone Editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapPreset {
    Halves,
    WideLeft,
    ThreeColumns,
    UltrawideCenter,
    Quarters,
    LeftAndStack,
}

impl SnapPreset {
    pub const ALL: [SnapPreset; 6] = [
        SnapPreset::Halves,
        SnapPreset::WideLeft,
        SnapPreset::ThreeColumns,
        SnapPreset::UltrawideCenter,
        SnapPreset::Quarters,
        SnapPreset::LeftAndStack,
    ];

    pub fn zones(self) -> Vec<ZoneRect> {
        match self {
            SnapPreset::Halves => vec![
                ZoneRect::new(0.0, 0.0, 0.5, 1.0),
                ZoneRect::new(0.5, 0.0, 0.5, 1.0),
            ],
            SnapPreset::WideLeft => vec![
                ZoneRect::new(0.0, 0.0, 0.68, 1.0),
                ZoneRect::new(0.68, 0.0, 0.32, 1.0),
            ],
            SnapPreset::ThreeColumns => vec![
                ZoneRect::new(0.0, 0.0, 1.0 / 3.0, 1.0),
                ZoneRect::new(1.0 / 3.0, 0.0, 1.0 / 3.0, 1.0),
                ZoneRect::new(2.0 / 3.0, 0.0, 1.0 / 3.0, 1.0),
            ],
            SnapPreset::UltrawideCenter => vec![
                ZoneRect::new(0.0, 0.0, 0.25, 1.0),
                ZoneRect::new(0.25, 0.0, 0.50, 1.0),
                ZoneRect::new(0.75, 0.0, 0.25, 1.0),
            ],
            SnapPreset::Quarters => vec![
                ZoneRect::new(0.0, 0.0, 0.5, 0.5),
                ZoneRect::new(0.5, 0.0, 0.5, 0.5),
                ZoneRect::new(0.0, 0.5, 0.5, 0.5),
                ZoneRect::new(0.5, 0.5, 0.5, 0.5),
            ],
            SnapPreset::LeftAndStack => vec![
                ZoneRect::new(0.0, 0.0, 0.5, 1.0),
                ZoneRect::new(0.5, 0.0, 0.5, 0.5),
                ZoneRect::new(0.5, 0.5, 0.5, 0.5),
            ],
        }
    }
}

/// Default FancyZones-style Shift-drag zones when the user hasn't customized them yet.
pub fn default_custom_zones() -> Vec<ZoneRect> {
    SnapPreset::ThreeColumns.zones()
}

/// Serializes zones into a compact semicolon-separated string (`x,y,w,h;...`) for `settings.toml`.
pub fn serialize_zones(zones: &[ZoneRect]) -> String {
    zones
        .iter()
        .map(|z| format!("{:.4},{:.4},{:.4},{:.4}", z.x, z.y, z.w, z.h))
        .collect::<Vec<_>>()
        .join(";")
}

/// Parses zones from `settings.toml`; falls back to `default_custom_zones()` if empty or invalid.
pub fn parse_zones(raw: &str) -> Vec<ZoneRect> {
    let mut out = Vec::new();
    for part in raw.split(';') {
        let p = part.trim();
        if p.is_empty() {
            continue;
        }
        let nums: Vec<f32> = p.split(',').filter_map(|n| n.trim().parse::<f32>().ok()).collect();
        if nums.len() == 4 {
            let x = nums[0].clamp(0.0, 0.95);
            let y = nums[1].clamp(0.0, 0.95);
            let w = nums[2].clamp(0.05, 1.0 - x);
            let h = nums[3].clamp(0.05, 1.0 - y);
            out.push(ZoneRect::new(x, y, w, h));
        }
    }
    if out.is_empty() { default_custom_zones() } else { out }
}

/// Splits zone `idx` vertically (left/right halves) in place for the Visual Zone Editor.
pub fn split_zone_vertical(zones: &mut Vec<ZoneRect>, idx: usize) -> bool {
    let Some(z) = zones.get(idx).copied() else { return false };
    if z.w < 0.16 || zones.len() >= 12 {
        return false;
    }
    let hw = z.w * 0.5;
    zones[idx] = ZoneRect::new(z.x, z.y, hw, z.h);
    zones.insert(idx + 1, ZoneRect::new(z.x + hw, z.y, z.w - hw, z.h));
    true
}

/// Splits zone `idx` horizontally (top/bottom halves) in place for the Visual Zone Editor.
pub fn split_zone_horizontal(zones: &mut Vec<ZoneRect>, idx: usize) -> bool {
    let Some(z) = zones.get(idx).copied() else { return false };
    if z.h < 0.16 || zones.len() >= 12 {
        return false;
    }
    let hh = z.h * 0.5;
    zones[idx] = ZoneRect::new(z.x, z.y, z.w, hh);
    zones.insert(idx + 1, ZoneRect::new(z.x, z.y + hh, z.w, z.h - hh));
    true
}

/// Deletes zone `idx` (refuses to delete the last remaining zone).
pub fn delete_zone(zones: &mut Vec<ZoneRect>, idx: usize) -> bool {
    if zones.len() <= 1 || idx >= zones.len() {
        return false;
    }
    zones.remove(idx);
    true
}

/// Finds which zone contains cursor `(cx, cy)` inside `work`.
pub fn hit_zone(zones: &[ZoneRect], work: TileRect, outer_gap: i32, inner_gap: i32, cx: i32, cy: i32) -> Option<usize> {
    if !work.contains(cx, cy) {
        return None;
    }
    // First check exact gapped pixel rect, then raw normalized coordinates so hovering a seam still picks a zone.
    if let Some(i) = zones.iter().position(|z| z.to_pixel_rect(work, outer_gap, inner_gap).contains(cx, cy)) {
        return Some(i);
    }
    let nx = (cx - work.left) as f32 / work.width().max(1) as f32;
    let ny = (cy - work.top) as f32 / work.height().max(1) as f32;
    zones.iter().position(|z| nx >= z.x && nx <= z.x + z.w + 0.001 && ny >= z.y && ny <= z.y + z.h + 0.001)
}

/// Computes the opposite open half when a window has just been snapped to the left or right half,
/// used to place the HyperGlass Snap Assist picker.
pub fn snap_assist_remaining_rect(snapped: TileRect, work: TileRect) -> Option<TileRect> {
    let ww = work.width();
    let sw = snapped.width();
    if ww <= 200 || sw <= 0 || sw > (ww * 75) / 100 {
        return None;
    }
    let left_margin = (snapped.left - work.left).abs();
    let right_margin = (work.right - snapped.right).abs();
    if left_margin < right_margin && work.right - snapped.right >= ww / 4 {
        Some(TileRect::new(snapped.right, work.top, work.right, work.bottom))
    } else if right_margin < left_margin && snapped.left - work.left >= ww / 4 {
        Some(TileRect::new(work.left, work.top, snapped.left, work.bottom))
    } else {
        None
    }
}

/// Identifies a `(monitor_handle, virtual_desktop_index)` workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WorkspaceKey {
    pub monitor: isize,
    pub desktop: usize,
}

#[derive(Clone, Debug)]
pub struct WorkspaceState {
    pub mode: TilingMode,
    pub master_ratio: f32,
    pub windows: Vec<isize>,
    pub prev_mode: Option<TilingMode>,
}

impl WorkspaceState {
    fn new(mode: TilingMode) -> Self {
        Self { mode, master_ratio: 0.55, windows: Vec::new(), prev_mode: None }
    }
}

/// Stateful per-(monitor, desktop) hybrid tiling manager. Pure Rust, easily unit-tested.
#[derive(Clone, Debug)]
pub struct TilingManager {
    workspaces: HashMap<WorkspaceKey, WorkspaceState>,
    floating: HashSet<isize>,
    pub default_mode: TilingMode,
    pub inner_gap: i32,
    pub outer_gap: i32,
    pub custom_zones: Vec<ZoneRect>,
}

impl Default for TilingManager {
    fn default() -> Self {
        Self::new(TilingMode::Floating, 8, 8)
    }
}

impl TilingManager {
    pub fn new(default_mode: TilingMode, inner_gap: i32, outer_gap: i32) -> Self {
        Self {
            workspaces: HashMap::new(),
            floating: HashSet::new(),
            default_mode,
            inner_gap: inner_gap.clamp(0, 48),
            outer_gap: outer_gap.clamp(0, 48),
            custom_zones: default_custom_zones(),
        }
    }

    fn ws_mut(&mut self, key: WorkspaceKey) -> &mut WorkspaceState {
        let def = self.default_mode;
        self.workspaces.entry(key).or_insert_with(|| WorkspaceState::new(def))
    }

    pub fn mode(&self, key: WorkspaceKey) -> TilingMode {
        self.workspaces.get(&key).map_or(self.default_mode, |w| w.mode)
    }

    pub fn set_mode(&mut self, key: WorkspaceKey, mode: TilingMode) {
        let ws = self.ws_mut(key);
        if mode != TilingMode::Monocle {
            ws.prev_mode = None;
        }
        ws.mode = mode;
    }

    pub fn cycle_mode(&mut self, key: WorkspaceKey) -> TilingMode {
        let next = self.mode(key).next();
        self.set_mode(key, next);
        next
    }

    pub fn toggle_monocle(&mut self, key: WorkspaceKey) -> TilingMode {
        let ws = self.ws_mut(key);
        if ws.mode == TilingMode::Monocle {
            ws.mode = ws.prev_mode.take().unwrap_or(TilingMode::Bsp);
        } else {
            ws.prev_mode = Some(ws.mode);
            ws.mode = TilingMode::Monocle;
        }
        ws.mode
    }

    pub fn is_floating(&self, hwnd: isize) -> bool {
        self.floating.contains(&hwnd)
    }

    pub fn has_window(&self, key: WorkspaceKey, hwnd: isize) -> bool {
        self.workspaces.get(&key).is_some_and(|ws| ws.windows.contains(&hwnd))
    }

    /// Toggles explicit floating state for `hwnd`. Returns `true` if now floating.
    pub fn toggle_float(&mut self, hwnd: isize) -> bool {
        if self.floating.contains(&hwnd) {
            self.floating.remove(&hwnd);
            false
        } else {
            self.floating.insert(hwnd);
            for ws in self.workspaces.values_mut() {
                ws.windows.retain(|&h| h != hwnd);
            }
            true
        }
    }

    /// Adjusts the primary split ratio by `delta` (e.g. `+0.05` / `-0.05`), clamped to `0.20..=0.80`.
    pub fn resize(&mut self, key: WorkspaceKey, delta: f32) -> f32 {
        let ws = self.ws_mut(key);
        ws.master_ratio = (ws.master_ratio + delta).clamp(0.20, 0.80);
        ws.master_ratio
    }

    /// Synchronizes tracked windows on `key` against currently visible manageable windows on that monitor.
    pub fn sync_windows(&mut self, key: WorkspaceKey, visible: &[isize]) {
        let visible_set: HashSet<isize> = visible.iter().copied().collect();
        let floating = &self.floating;
        let def = self.default_mode;
        let ws = self.workspaces.entry(key).or_insert_with(|| WorkspaceState::new(def));
        ws.windows.retain(|h| visible_set.contains(h) && !floating.contains(h));
        for &h in visible {
            if !floating.contains(&h) && !ws.windows.contains(&h) {
                ws.windows.push(h);
            }
        }
    }

    /// Swaps the positions of two tiled windows inside `key`.
    pub fn swap_windows(&mut self, key: WorkspaceKey, a: isize, b: isize) -> bool {
        let Some(ws) = self.workspaces.get_mut(&key) else { return false };
        let Some(ia) = ws.windows.iter().position(|&h| h == a) else { return false };
        let Some(ib) = ws.windows.iter().position(|&h| h == b) else { return false };
        if ia == ib {
            return false;
        }
        ws.windows.swap(ia, ib);
        true
    }

    /// Computes exact target screen rectangles for all tiled windows on `key`.
    pub fn compute_layout(&self, key: WorkspaceKey, work: TileRect) -> Vec<(isize, TileRect)> {
        let Some(ws) = self.workspaces.get(&key) else { return Vec::new() };
        if !ws.mode.is_auto() || ws.windows.is_empty() {
            return Vec::new();
        }
        let area = work.inset(self.outer_gap);
        let gap = self.inner_gap.max(0);
        let n = ws.windows.len();
        let rects = match ws.mode {
            TilingMode::Floating => return Vec::new(),
            TilingMode::Monocle => vec![area; n],
            TilingMode::Columns => layout_columns(n, area, gap, ws.master_ratio),
            TilingMode::MasterStack => layout_master_stack(n, area, gap, ws.master_ratio),
            TilingMode::Bsp => layout_bsp(n, area, gap, ws.master_ratio),
        };
        ws.windows.iter().copied().zip(rects).collect()
    }

    /// Prunes closed HWNDs from `floating` and all workspaces.
    pub fn prune_dead(&mut self, is_alive: impl Fn(isize) -> bool) {
        self.floating.retain(|&h| is_alive(h));
        for ws in self.workspaces.values_mut() {
            ws.windows.retain(|&h| is_alive(h));
        }
    }
}

fn layout_columns(n: usize, area: TileRect, gap: i32, master_ratio: f32) -> Vec<TileRect> {
    if n == 0 {
        return Vec::new();
    }
    if n == 1 {
        return vec![area];
    }
    if n == 2 {
        let avail = (area.width() - gap).max(128);
        let w0 = (avail as f32 * master_ratio).round() as i32;
        let w1 = (avail - w0).max(64);
        return vec![
            TileRect::from_xywh(area.left, area.top, w0.max(64), area.height()),
            TileRect::from_xywh(area.left + w0 + gap, area.top, w1, area.height()),
        ];
    }
    let total_gaps = gap * (n as i32 - 1);
    let avail = (area.width() - total_gaps).max(64 * n as i32);
    let base_w = avail / n as i32;
    let rem = avail % n as i32;
    let mut x = area.left;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let w = base_w + i32::from((i as i32) < rem);
        out.push(TileRect::from_xywh(x, area.top, w, area.height()));
        x += w + gap;
    }
    out
}

fn layout_master_stack(n: usize, area: TileRect, gap: i32, master_ratio: f32) -> Vec<TileRect> {
    if n == 0 {
        return Vec::new();
    }
    if n == 1 {
        return vec![area];
    }
    let avail_w = (area.width() - gap).max(128);
    let master_w = (avail_w as f32 * master_ratio).round() as i32;
    let stack_w = (avail_w - master_w).max(64);
    let master = TileRect::from_xywh(area.left, area.top, master_w.max(64), area.height());
    let stack_x = area.left + master_w + gap;
    let stack_n = n - 1;
    let total_gaps = gap * (stack_n as i32 - 1);
    let avail_h = (area.height() - total_gaps).max(64 * stack_n as i32);
    let base_h = avail_h / stack_n as i32;
    let rem = avail_h % stack_n as i32;

    let mut out = Vec::with_capacity(n);
    out.push(master);
    let mut y = area.top;
    for i in 0..stack_n {
        let h = base_h + i32::from((i as i32) < rem);
        out.push(TileRect::from_xywh(stack_x, y, stack_w, h));
        y += h + gap;
    }
    out
}

fn layout_bsp(n: usize, area: TileRect, gap: i32, root_ratio: f32) -> Vec<TileRect> {
    let mut out = Vec::with_capacity(n);
    if n == 0 {
        return out;
    }
    bsp_split(n, area, gap, root_ratio, true, &mut out);
    out
}

fn bsp_split(n: usize, area: TileRect, gap: i32, ratio: f32, is_root: bool, out: &mut Vec<TileRect>) {
    if n == 1 {
        out.push(area);
        return;
    }
    let r = if is_root { ratio } else { 0.5 };
    let vertical_split = if is_root {
        area.width() >= area.height()
    } else {
        area.width() >= area.height()
    };
    let (first, second) = if vertical_split {
        let avail = (area.width() - gap).max(128);
        let w1 = (avail as f32 * r).round() as i32;
        let w2 = (avail - w1).max(64);
        (
            TileRect::from_xywh(area.left, area.top, w1.max(64), area.height()),
            TileRect::from_xywh(area.left + w1 + gap, area.top, w2, area.height()),
        )
    } else {
        let avail = (area.height() - gap).max(128);
        let h1 = (avail as f32 * r).round() as i32;
        let h2 = (avail - h1).max(64);
        (
            TileRect::from_xywh(area.left, area.top, area.width(), h1.max(64)),
            TileRect::from_xywh(area.left, area.top + h1 + gap, area.width(), h2),
        )
    };
    out.push(first);
    bsp_split(n - 1, second, gap, 0.5, false, out);
}

/// Finds the best directional neighbor of `focused` among `placements` using geometric center distance
/// weighted heavily toward alignment on the primary axis. Pure.
pub fn find_neighbor(placements: &[(isize, TileRect)], focused: isize, dir: Direction) -> Option<isize> {
    let (_, cur) = placements.iter().copied().find(|&(h, _)| h == focused)?;
    let (cx, cy) = cur.center();
    let mut best: Option<(i64, isize)> = None;
    for &(h, r) in placements {
        if h == focused {
            continue;
        }
        let (tx, ty) = r.center();
        let dx = tx - cx;
        let dy = ty - cy;
        let (primary, perp) = match dir {
            Direction::Left => (-dx, dy.abs()),
            Direction::Right => (dx, dy.abs()),
            Direction::Up => (-dy, dx.abs()),
            Direction::Down => (dy, dx.abs()),
        };
        if primary <= 4 {
            continue;
        }
        let score = (primary as i64) * 2 + (perp as i64) * 3;
        if best.is_none_or(|(bs, _)| score < bs) {
            best = Some((score, h));
        }
    }
    best.map(|(_, h)| h)
}

#[cfg(test)]
mod tests {
    use super::*;

    const QHD: TileRect = TileRect::new(0, 0, 2560, 1392);

    #[test]
    fn bsp_master_stack_columns_and_monocle_fill_work_area_with_exact_gaps() {
        let key = WorkspaceKey { monitor: 1, desktop: 0 };
        let mut mgr = TilingManager::new(TilingMode::Bsp, 10, 12);
        mgr.sync_windows(key, &[101, 102, 103]);

        // BSP: 3 windows -> left master, right split vertically into top + bottom
        let bsp = mgr.compute_layout(key, QHD);
        assert_eq!(bsp.len(), 3);
        assert_eq!(bsp[0].1.left, 12);
        assert_eq!(bsp[0].1.top, 12);
        assert_eq!(bsp[1].1.left - bsp[0].1.right, 10);
        assert_eq!(bsp[2].1.top - bsp[1].1.bottom, 10);
        assert_eq!(bsp[2].1.right, 2560 - 12);
        assert_eq!(bsp[2].1.bottom, 1392 - 12);

        // Master-Stack: same outer gaps, right stack equally divided
        mgr.set_mode(key, TilingMode::MasterStack);
        let stk = mgr.compute_layout(key, QHD);
        assert_eq!(stk.len(), 3);
        assert_eq!(stk[1].1.left - stk[0].1.right, 10);
        assert_eq!(stk[2].1.top - stk[1].1.bottom, 10);

        // Columns: 3 equal-width columns
        mgr.set_mode(key, TilingMode::Columns);
        let cols = mgr.compute_layout(key, QHD);
        assert_eq!(cols.len(), 3);
        assert_eq!(cols[1].1.left - cols[0].1.right, 10);
        assert_eq!(cols[2].1.left - cols[1].1.right, 10);
        assert!((cols[0].1.width() - cols[1].1.width()).abs() <= 1);

        // Monocle: all fill inset area
        assert_eq!(mgr.toggle_monocle(key), TilingMode::Monocle);
        let mon = mgr.compute_layout(key, QHD);
        assert_eq!(mon[0].1, QHD.inset(12));
        assert_eq!(mon[1].1, QHD.inset(12));
        // Second toggle restores previous mode (Columns)
        assert_eq!(mgr.toggle_monocle(key), TilingMode::Columns);
    }

    #[test]
    fn directional_focus_swap_float_and_resize_work_cleanly() {
        let key = WorkspaceKey { monitor: 1, desktop: 0 };
        let mut mgr = TilingManager::new(TilingMode::Bsp, 8, 8);
        mgr.sync_windows(key, &[10, 20, 30]);
        let before = mgr.compute_layout(key, QHD);
        assert_eq!(find_neighbor(&before, 10, Direction::Right), Some(20));
        assert_eq!(find_neighbor(&before, 20, Direction::Down), Some(30));
        assert_eq!(find_neighbor(&before, 30, Direction::Up), Some(20));
        assert_eq!(find_neighbor(&before, 20, Direction::Left), Some(10));

        assert!(mgr.swap_windows(key, 10, 20));
        let swapped = mgr.compute_layout(key, QHD);
        assert_eq!(swapped[0].0, 20);
        assert_eq!(swapped[1].0, 10);

        let w_before = swapped[0].1.width();
        mgr.resize(key, 0.10);
        let resized = mgr.compute_layout(key, QHD);
        assert!(resized[0].1.width() > w_before);

        assert!(mgr.toggle_float(30));
        assert!(mgr.is_floating(30));
        mgr.sync_windows(key, &[10, 20, 30]);
        assert_eq!(mgr.compute_layout(key, QHD).len(), 2);
    }

    #[test]
    fn custom_zones_serialize_split_delete_and_hit_test() {
        let mut z = SnapPreset::Halves.zones();
        assert!(split_zone_horizontal(&mut z, 1));
        assert_eq!(z.len(), 3);
        let s = serialize_zones(&z);
        let back = parse_zones(&s);
        assert_eq!(back.len(), 3);
        assert_eq!(hit_zone(&back, QHD, 8, 8, 100, 500), Some(0));
        assert_eq!(hit_zone(&back, QHD, 8, 8, 2000, 200), Some(1));
        assert_eq!(hit_zone(&back, QHD, 8, 8, 2000, 1100), Some(2));
        assert!(delete_zone(&mut z, 2));
        assert_eq!(z.len(), 2);
    }

    #[test]
    fn snap_assist_finds_opposite_open_half() {
        let left_half = TileRect::new(0, 0, 1280, 1392);
        assert_eq!(snap_assist_remaining_rect(left_half, QHD), Some(TileRect::new(1280, 0, 2560, 1392)));
        let right_half = TileRect::new(1280, 0, 2560, 1392);
        assert_eq!(snap_assist_remaining_rect(right_half, QHD), Some(TileRect::new(0, 0, 1280, 1392)));
        assert_eq!(snap_assist_remaining_rect(QHD, QHD), None);
    }
}
