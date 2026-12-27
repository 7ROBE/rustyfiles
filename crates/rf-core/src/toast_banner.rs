//! Pure state machine, timing, deduplication, suppression, and stacking geometry for native
//! Fluent / HyperGlass toast notification banners and legacy System Tray (`NIF_INFO`) balloons.

/// Maximum number of stacked banners visible on screen simultaneously.
pub const MAX_VISIBLE: usize = 3;

/// Banner width in logical pixels (matches Windows 11 notification toast width).
pub const BANNER_WIDTH: f32 = 364.0;
/// Outer margin from the screen work-area edge in logical pixels.
pub const EDGE_MARGIN: f32 = 14.0;
/// Vertical gap between stacked banner cards in logical pixels.
pub const CARD_GAP: f32 = 10.0;

/// Visual accent severity of a banner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BannerSeverity {
    Normal,
    Info,
    Warning,
    Error,
}

/// How a toast action button activates when clicked.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BannerActionKind {
    Foreground,
    Protocol,
    Background,
    System,
    Other,
}

/// One inline action button shown along the bottom of a banner card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BannerAction {
    pub label: String,
    pub arguments: String,
    pub kind: BannerActionKind,
}

/// Where a banner originated so clicks can activate the right target.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BannerSource {
    WinRt { toast_id: u32, app_id: String },
    TrayBalloon { owner_hwnd: isize, icon_id: u64 },
    Preview,
}

/// One live banner currently on screen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BannerItem {
    /// Stable deduplication key (`"rt:<id>"`, `"tb:<seq>"`, or `"preview:<n>"`).
    pub key: String,
    pub app: String,
    pub title: String,
    pub body: String,
    pub severity: BannerSeverity,
    pub source: BannerSource,
    pub respect_quiet_time: bool,
    pub has_hero_image: bool,
    pub actions: Vec<BannerAction>,
    pub long_duration: bool,
    pub duration_ms: u64,
    pub remaining_ms: u64,
}

impl BannerItem {
    pub fn new(
        key: impl Into<String>,
        app: impl Into<String>,
        title: impl Into<String>,
        body: impl Into<String>,
        severity: BannerSeverity,
        source: BannerSource,
        respect_quiet_time: bool,
    ) -> Self {
        let title = title.into();
        let body = body.into();
        let duration_ms = duration_for(&title, &body, severity, false);
        Self {
            key: key.into(),
            app: app.into(),
            title,
            body,
            severity,
            source,
            respect_quiet_time,
            has_hero_image: false,
            actions: Vec::new(),
            long_duration: false,
            duration_ms,
            remaining_ms: duration_ms,
        }
    }

    pub fn with_hero_image(mut self, has_hero_image: bool) -> Self {
        self.has_hero_image = has_hero_image;
        self
    }

    pub fn with_actions(mut self, actions: Vec<BannerAction>) -> Self {
        self.actions = actions;
        self
    }

    pub fn with_long_duration(mut self, long_duration: bool) -> Self {
        self.long_duration = long_duration;
        self.duration_ms = duration_for(&self.title, &self.body, self.severity, long_duration);
        self.remaining_ms = self.duration_ms;
        self
    }

    /// Fraction of lifetime remaining (`1.0` fresh -> `0.0` expired).
    pub fn progress(&self) -> f32 {
        if self.duration_ms == 0 {
            return 0.0;
        }
        (self.remaining_ms as f32 / self.duration_ms as f32).clamp(0.0, 1.0)
    }
}

/// Computes an ergonomic auto-dismiss duration based on content length, severity, and toast duration flag.
pub fn duration_for(title: &str, body: &str, severity: BannerSeverity, long_duration: bool) -> u64 {
    if long_duration {
        return 15_000;
    }
    match severity {
        BannerSeverity::Error | BannerSeverity::Warning => 9_000,
        BannerSeverity::Normal | BannerSeverity::Info => {
            let chars = title.chars().count() + body.chars().count();
            if chars > 110 { 8_000 } else { 6_000 }
        }
    }
}

/// Decides whether a live notification should pop up as an on-screen banner.
/// In Beside mode Explorer already renders Windows' native banners; when Do Not Disturb is active,
/// the Notification panel is already open, or an exclusive fullscreen app/game is in front,
/// banners stay quiet in the bell panel.
pub fn should_show_banner(
    in_shell_mode: bool,
    dnd_banners_enabled: bool,
    notif_panel_open: bool,
    foreground_fullscreen: bool,
    respect_quiet_time: bool,
) -> bool {
    if !in_shell_mode || notif_panel_open || foreground_fullscreen {
        return false;
    }
    if respect_quiet_time && !dnd_banners_enabled {
        return false;
    }
    true
}

/// Computes the top-left logical position `(x, y)` of the banner stack window anchored above the
/// bottom-right corner (or bottom-left in RTL) of `work = [x, y, w, h]`.
pub fn stack_origin(work: [f32; 4], width: f32, height: f32, margin: f32, rtl: bool) -> (f32, f32) {
    let [wx, wy, ww, wh] = work;
    let x = if rtl {
        wx + margin
    } else {
        (wx + ww - width - margin).max(wx + margin)
    };
    let y = (wy + wh - height - margin).max(wy + margin);
    (x.round(), y.round())
}

/// Bounded FIFO stack of visible toast banners with deduplication, hover-pause timing, and burst
/// overflow counting. Oldest banners sit at index 0 (top of stack); newest sit at the bottom
/// closest to the Dock/clock.
#[derive(Clone, Debug, Default)]
pub struct BannerQueue {
    items: Vec<BannerItem>,
    overflow: usize,
}

impl BannerQueue {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn items(&self) -> &[BannerItem] {
        &self.items
    }

    pub fn overflow(&self) -> usize {
        self.overflow
    }

    /// Adds a banner unless its key is already visible. If more than [`MAX_VISIBLE`] banners
    /// arrive at once, evicts the oldest visible one and increments [`Self::overflow`].
    /// Returns `true` when the visible stack changed.
    pub fn push(&mut self, item: BannerItem) -> bool {
        if self.items.iter().any(|existing| existing.key == item.key) {
            return false;
        }
        if self.items.len() >= MAX_VISIBLE {
            self.items.remove(0);
            self.overflow = self.overflow.saturating_add(1);
        }
        self.items.push(item);
        true
    }

    /// Advances auto-dismiss countdowns by `dt_ms`. While `hovered` is true, all countdowns pause.
    /// Returns the keys of banners that expired on this tick.
    pub fn tick(&mut self, dt_ms: u64, hovered: bool) -> Vec<String> {
        if hovered || self.items.is_empty() {
            return Vec::new();
        }
        let mut expired = Vec::new();
        self.items.retain_mut(|item| {
            item.remaining_ms = item.remaining_ms.saturating_sub(dt_ms);
            if item.remaining_ms == 0 {
                expired.push(item.key.clone());
                false
            } else {
                true
            }
        });
        if self.items.is_empty() {
            self.overflow = 0;
        }
        expired
    }

    /// Removes a single banner by key. Resets overflow when the last banner leaves.
    pub fn dismiss(&mut self, key: &str) -> bool {
        let before = self.items.len();
        self.items.retain(|item| item.key != key);
        if self.items.is_empty() {
            self.overflow = 0;
        }
        self.items.len() != before
    }

    /// Clears all visible banners and overflow count.
    pub fn clear(&mut self) {
        self.items.clear();
        self.overflow = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(key: &str, sev: BannerSeverity) -> BannerItem {
        BannerItem::new(key, "Mail", "New message", "Body", sev, BannerSource::Preview, true)
    }

    #[test]
    fn queue_deduplicates_caps_at_three_and_tracks_overflow() {
        let mut q = BannerQueue::new();
        assert!(q.push(mk("a", BannerSeverity::Normal)));
        assert!(!q.push(mk("a", BannerSeverity::Normal)), "duplicate key ignored");
        assert!(q.push(mk("b", BannerSeverity::Info)));
        assert!(q.push(mk("c", BannerSeverity::Warning)));
        assert_eq!(q.items().len(), 3);
        assert_eq!(q.overflow(), 0);

        assert!(q.push(mk("d", BannerSeverity::Error)));
        assert_eq!(q.items().iter().map(|i| i.key.as_str()).collect::<Vec<_>>(), vec!["b", "c", "d"]);
        assert_eq!(q.overflow(), 1);
    }

    #[test]
    fn hover_pauses_expiry_and_resumes_cleanly() {
        let mut q = BannerQueue::new();
        q.push(mk("a", BannerSeverity::Normal)); // 6000 ms
        assert!(q.tick(5_000, true).is_empty(), "hovered pauses timers");
        assert_eq!(q.items()[0].remaining_ms, 6_000);
        assert!(q.tick(3_000, false).is_empty());
        assert_eq!(q.items()[0].remaining_ms, 3_000);
        assert!((q.items()[0].progress() - 0.5).abs() < 0.01);
        assert_eq!(q.tick(3_500, false), vec!["a"]);
        assert!(q.is_empty());
    }

    #[test]
    fn suppression_respects_shell_mode_dnd_panel_and_fullscreen() {
        assert!(should_show_banner(true, true, false, false, true));
        assert!(!should_show_banner(false, true, false, false, true), "Beside mode lets Explorer show banners");
        assert!(!should_show_banner(true, false, false, false, true), "Do Not Disturb suppresses quiet banners");
        assert!(should_show_banner(true, false, false, false, false), "critical non-quiet alert bypasses quiet time");
        assert!(!should_show_banner(true, true, true, false, true), "panel already open");
        assert!(!should_show_banner(true, true, false, true, true), "fullscreen game suppresses banners");
    }

    #[test]
    fn stack_anchors_bottom_right_ltr_and_bottom_left_rtl() {
        let work = [0.0, 0.0, 1920.0, 1020.0];
        assert_eq!(stack_origin(work, 364.0, 200.0, 14.0, false), (1542.0, 806.0));
        assert_eq!(stack_origin(work, 364.0, 200.0, 14.0, true), (14.0, 806.0));
    }
}
