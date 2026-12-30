//! Where the cards of the switcher go. Pure arithmetic: a number of windows and a monitor's work area (device px) and scale in, the
//! panel's rectangle and every card's rectangles out. The view draws at these positions and DWM draws the live pictures at the same
//! ones, so there is one source for both.
//!
//! THE DESIGN (logical px at full size): a card is 224 x 176: 10 px inside the card a 24 px row with the app's small icon, the title
//! and, on the selected card, a close button at its right end; under it a 204 x 124 box for the picture. The row is ON TOP since
//! 0.8.3: a button in the card's upper right corner cannot stand over the
//! picture, which DWM draws over everything of ours, so the corner has to be the row's, as in Windows' own switcher. Cards are 12 px apart and the panel keeps 24 px around them. Cards wrap into
//! rows, the number of columns is the widest that fits and then evened out (12 windows are 2 rows of 6, not 10 and 2). The panel
//! takes at most 92 % of the work area's width and 80 % of its height. Up to about 12 windows fit at full size on an ordinary
//! monitor; more scale the CARDS down (not the gaps), in steps of 5 %, to half the full size at the least. Beyond what fits at half
//! size the oldest windows are not shown ([`Layout::visible`]).
//!
//! The last row is centred when it is not full.

use crate::dock::layout::{Rect, px};

pub const CARD_W: f32 = 224.0;
pub const CARD_H: f32 = 176.0;
/// Space between the card's edge and its picture box / row, logical px.
pub const INSET: f32 = 10.0;
/// The picture box's height; its width is the card's less two insets.
pub const THUMB_H: f32 = 124.0;
/// The row under the picture: the small icon and the title.
pub const ROW_H: f32 = 24.0;
pub const GAP: f32 = 12.0;
pub const PAD: f32 = 24.0;
pub const MAX_WIDTH_SHARE: f32 = 0.92;
pub const MAX_HEIGHT_SHARE: f32 = 0.80;
pub const MIN_FACTOR: f32 = 0.5;
const FACTOR_STEP: f32 = 0.05;

#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    /// Where the panel's client area goes, device px, screen coordinates, centred in the work area.
    pub window: Rect,
    pub cols: usize,
    pub rows: usize,
    /// The cards shown (all of them unless even half size does not fit).
    pub visible: usize,
    /// Card size relative to full size.
    pub factor: f32,
    /// Device px per logical px.
    pub scale: f32,
    card_w: i32,
    card_h: i32,
    gap: i32,
    pad: i32,
    inset: i32,
    thumb_h: i32,
    row_h: i32,
    /// The number of cards in the last row (1..=cols).
    last_row: usize,
    /// Horizontal centering offset (device px) when the window is widened beyond the card grid (e.g., Task View desktop strip).
    extra_x: i32,
    /// Optional per-card explicit rectangles (Mission Control natural spatial layout, client device px).
    /// When empty, [`Self::card`] computes the uniform centered grid used by Alt+Tab.
    custom_cards: Vec<Rect>,
}

fn columns_for(n: usize, avail_w: f32, card_w: f32) -> usize {
    let fit = (((avail_w + GAP) / (card_w + GAP)).floor() as usize).clamp(1, n.max(1));
    // even the rows out: the fewest columns that keep the same number of rows
    let rows = n.div_ceil(fit).max(1);
    n.div_ceil(rows).max(1)
}

/// The layout of `n` cards in `work` (device px) at `scale`.
pub fn plan(n: usize, work: Rect, scale: f32) -> Layout {
    let scale = if scale > 0.0 { scale } else { 1.0 };
    let n = n.max(1);
    let (work_w, work_h) = (work.width() as f32 / scale, work.height() as f32 / scale);
    let (max_w, max_h) = (work_w * MAX_WIDTH_SHARE, work_h * MAX_HEIGHT_SHARE);
    let avail_w = max_w - 2.0 * PAD;
    let mut factor = 1.0f32;
    let (mut cols, mut rows);
    loop {
        let cw = CARD_W * factor;
        cols = columns_for(n, avail_w, cw);
        rows = n.div_ceil(cols);
        let height = rows as f32 * CARD_H * factor + (rows - 1) as f32 * GAP + 2.0 * PAD;
        let width = cols as f32 * cw + (cols - 1) as f32 * GAP + 2.0 * PAD;
        if (height <= max_h && width <= max_w) || factor <= MIN_FACTOR + 1e-4 {
            break;
        }
        factor = (factor - FACTOR_STEP).max(MIN_FACTOR);
    }
    let card_w = px(CARD_W * factor, scale);
    let card_h = px(CARD_H * factor, scale);
    let (gap, pad) = (px(GAP, scale), px(PAD, scale));
    // what fits at this size, when even half size is not enough
    let mut visible = n;
    let height_of = |r: usize| r as f32 * CARD_H * factor + (r.saturating_sub(1)) as f32 * GAP + 2.0 * PAD;
    if height_of(rows) > max_h {
        let mut r = rows;
        while r > 1 && height_of(r) > max_h {
            r -= 1;
        }
        rows = r;
        visible = (rows * cols).min(n);
    }
    let last_row = visible - (rows - 1) * cols;
    let w = cols as i32 * card_w + (cols as i32 - 1) * gap + 2 * pad;
    let h = rows as i32 * card_h + (rows as i32 - 1) * gap + 2 * pad;
    let left = work.left + (work.width() - w) / 2;
    let top = work.top + (work.height() - h) / 2;
    Layout {
        window: Rect::from_xywh(left, top, w, h),
        cols,
        rows,
        visible,
        factor,
        scale,
        card_w,
        card_h,
        gap,
        pad,
        inset: px(INSET * factor, scale),
        thumb_h: px(THUMB_H * factor, scale),
        row_h: px(ROW_H * factor, scale),
        last_row,
        extra_x: 0,
        custom_cards: Vec::new(),
    }
}

/// Logical height reserved at the top of the screen for macOS Mission Control's Spaces bar.
pub const MISSION_TOP_BAR_H: f32 = 132.0;

/// Full-screen macOS / `hymission`-style natural spatial-preserving layout for Mission Control (`Win+Tab`).
///
/// - Covers the entire monitor `work` area (leaving the bottom Dock visible).
/// - Reserves [`MISSION_TOP_BAR_H`] logical px at the top for the translucent Spaces strip + `+` button.
/// - Places each window card in balanced horizontal rows (ordered spatially by live screen position / aspect ratio),
///   sizing every card proportionally to the real window's aspect ratio so previews fill the full screen cleanly
///   without overlapping, matching macOS Mission Control & `hymission`'s natural layout.
pub fn plan_mission_control(window_rects: &[[i32; 4]], work: Rect, scale: f32, top_bar_h_logical: f32) -> Layout {
    let scale = if scale > 0.0 { scale } else { 1.0 };
    let n = window_rects.len();
    let top_bar_px = px(top_bar_h_logical, scale);
    let pad_x = px(44.0, scale);
    let pad_top = px(28.0, scale);
    let pad_bottom = px(32.0, scale);
    let gap_x = px(24.0, scale);
    let gap_y = px(26.0, scale);
    let inset = px(8.0, scale);
    let row_h = px(28.0, scale);
    let label_gap = px(6.0, scale);
    let header_total = inset + row_h + label_gap + inset;

    let canvas_w = (work.width() - 2 * pad_x).max(200);
    let canvas_top = top_bar_px + pad_top;
    let canvas_h = (work.height() - canvas_top - pad_bottom).max(160);

    if n == 0 {
        return Layout {
            window: work,
            cols: 1,
            rows: 1,
            visible: 0,
            factor: 1.0,
            scale,
            card_w: px(CARD_W, scale),
            card_h: px(CARD_H, scale),
            gap: gap_x,
            pad: pad_x,
            inset,
            thumb_h: px(THUMB_H, scale),
            row_h,
            last_row: 0,
            extra_x: 0,
            custom_cards: Vec::new(),
        };
    }

    // Clamp each window's aspect ratio so ultra-thin/ultra-tall windows stay comfortable cards.
    let aspects: Vec<f32> = window_rects
        .iter()
        .map(|r| {
            let (w, h) = (r[2], r[3]);
            if w > 40 && h > 40 {
                (w as f32 / h as f32).clamp(0.75, 2.35)
            } else {
                16.0 / 10.0
            }
        })
        .collect();

    // Spatial hints (normalized window center y, x) so windows keep natural top-to-bottom / left-to-right flow
    // while keeping indices mapped back to the original `Session` order.
    let mut order: Vec<usize> = (0..n).collect();
    order.sort_by(|&a, &b| {
        let ra = window_rects[a];
        let rb = window_rects[b];
        // Group into coarse vertical bands (~30% of monitor height), then sort left-to-right within each band.
        let band_h = (work.height() / 3).max(1);
        let ba = (ra[1] + ra[3] / 2 - work.top).div_euclid(band_h);
        let bb = (rb[1] + rb[3] / 2 - work.top).div_euclid(band_h);
        ba.cmp(&bb)
            .then_with(|| (ra[0] + ra[2] / 2).cmp(&(rb[0] + rb[2] / 2)))
            .then_with(|| a.cmp(&b))
    });

    // Pick row count (1..=max_rows) that maximizes the minimum preview area while fitting cleanly inside `canvas`.
    let max_rows = match n {
        1..=2 => 1,
        3..=6 => 2,
        7..=12 => 3,
        _ => 4,
    }
    .min(n);

    let mut best_rows: Vec<Vec<usize>> = Vec::new();
    let mut best_row_h: Vec<f32> = Vec::new();
    let mut best_score: f32 = -1.0;

    for r_count in 1..=max_rows {
        // Partition `order` evenly across `r_count` rows (balanced natural distribution).
        let mut rows_idx: Vec<Vec<usize>> = vec![Vec::new(); r_count];
        let base = n / r_count;
        let rem = n % r_count;
        let mut cursor = 0usize;
        for (ri, bucket) in rows_idx.iter_mut().enumerate() {
            let take = base + usize::from(ri < rem);
            bucket.extend_from_slice(&order[cursor..cursor + take]);
            // Within each row, sort left-to-right by original screen X so spatial memory stays intact.
            bucket.sort_by_key(|&idx| window_rects[idx][0] + window_rects[idx][2] / 2);
            cursor += take;
        }

        // Compute the maximum picture height each row could take horizontally, then cap to vertical budget.
        let avail_h_total = (canvas_h - (r_count as i32 - 1) * gap_y).max(80) as f32;
        let max_card_h_per_row = (avail_h_total / r_count as f32)
            .min(canvas_h as f32 * if n == 1 { 0.72 } else if r_count == 1 { 0.62 } else { 0.48 });

        let mut row_pic_heights = Vec::with_capacity(r_count);
        let mut total_card_h = 0.0f32;
        let mut min_area = f32::MAX;

        for row in &rows_idx {
            let cols = row.len().max(1);
            let sum_aspect: f32 = row.iter().map(|&idx| aspects[idx]).sum::<f32>().max(0.5);
            let avail_w = (canvas_w - (cols as i32 - 1) * gap_x - (cols as i32) * 2 * inset).max(60) as f32;
            let h_by_w = avail_w / sum_aspect;
            let h_by_h = (max_card_h_per_row - header_total as f32).max(48.0);
            let pic_h = h_by_w.min(h_by_h).max(48.0);
            row_pic_heights.push(pic_h);
            total_card_h += pic_h + header_total as f32;
            for &idx in row {
                let area = (pic_h * aspects[idx]) * pic_h;
                if area < min_area {
                    min_area = area;
                }
            }
        }

        // If sum of row heights exceeds `canvas_h`, scale uniformly to fit inside the canvas.
        if total_card_h > avail_h_total && total_card_h > 1.0 {
            let k = avail_h_total / total_card_h;
            min_area *= k * k;
            for h in &mut row_pic_heights {
                *h = (*h * k).max(40.0);
            }
        }

        // Slight preference for visually spacious aspect balance over overly skinny single-row strips.
        if min_area > best_score {
            best_score = min_area;
            best_rows = rows_idx;
            best_row_h = row_pic_heights;
        }
    }

    let r_count = best_rows.len().max(1);
    let max_cols = best_rows.iter().map(Vec::len).max().unwrap_or(1).max(1);
    let total_block_h: i32 = best_row_h
        .iter()
        .map(|&ph| ph.round() as i32 + header_total)
        .sum::<i32>()
        + (r_count as i32 - 1) * gap_y;

    let mut cur_y = canvas_top + ((canvas_h - total_block_h).max(0)) / 2;
    let mut custom_cards = vec![Rect::from_xywh(0, 0, 100, 100); n];

    for (ri, row) in best_rows.iter().enumerate() {
        let pic_h = best_row_h[ri];
        let card_h = (pic_h.round() as i32 + header_total).min(canvas_h);
        let widths: Vec<i32> = row
            .iter()
            .map(|&idx| ((pic_h * aspects[idx]).round() as i32 + 2 * inset).clamp(px(150.0, scale), canvas_w))
            .collect();
        let row_total_w: i32 = widths.iter().sum::<i32>() + (row.len().saturating_sub(1) as i32) * gap_x;
        let mut cur_x = pad_x + ((canvas_w - row_total_w).max(0)) / 2;
        for (&idx, &cw) in row.iter().zip(widths.iter()) {
            custom_cards[idx] = Rect::from_xywh(cur_x, cur_y, cw, card_h);
            cur_x += cw + gap_x;
        }
        cur_y += card_h + gap_y;
    }

    let sample = custom_cards[0];
    let last_row = best_rows.last().map_or(1, Vec::len);
    Layout {
        window: work,
        cols: max_cols,
        rows: r_count,
        visible: n,
        factor: 1.0,
        scale,
        card_w: sample.width(),
        card_h: sample.height(),
        gap: gap_x,
        pad: pad_x,
        inset,
        thumb_h: (sample.height() - header_total).max(40),
        row_h,
        last_row,
        extra_x: 0,
        custom_cards,
    }
}

impl Layout {
    /// Widens/extends the panel window to accommodate a bottom strip (such as Task View's virtual
    /// desktop strip) while re-centering the card grid horizontally and keeping all coordinates consistent.
    pub fn extend_for_strip(&mut self, min_w: i32, strip_h: i32, work: Rect) {
        let orig_w = self.window.width();
        let target_w = orig_w.max(min_w).min(work.width());
        let target_h = (self.window.height() + strip_h).min(work.height());
        self.extra_x = (target_w - orig_w).max(0) / 2;
        let left = work.left + (work.width() - target_w) / 2;
        let top = work.top + (work.height() - target_h) / 2;
        self.window = Rect::new(left, top, left + target_w, top + target_h);
    }

    /// Card `i`'s rectangle in the panel's client coordinates (device px).
    pub fn card(&self, i: usize) -> Rect {
        if let Some(&r) = self.custom_cards.get(i) {
            return r;
        }
        let (row, col) = (i / self.cols, i % self.cols);
        let in_row = if row + 1 == self.rows { self.last_row } else { self.cols };
        // a row that is not full is centred
        let shift = (self.cols - in_row) as i32 * (self.card_w + self.gap) / 2;
        let x = self.pad + self.extra_x + shift + col as i32 * (self.card_w + self.gap);
        let y = self.pad + row as i32 * (self.card_h + self.gap);
        Rect::from_xywh(x, y, self.card_w, self.card_h)
    }

    /// The box the live picture (or the large icon) goes in, panel client coordinates: under the row.
    pub fn picture(&self, i: usize) -> Rect {
        let c = self.card(i);
        let top = c.top + self.inset + self.row_h + px(6.0 * self.factor, self.scale);
        let h = if self.custom_cards.is_empty() {
            self.thumb_h
        } else {
            (c.bottom - self.inset - top).max(24)
        };
        Rect::from_xywh(c.left + self.inset, top, (c.width() - 2 * self.inset).max(24), h)
    }

    /// The row with the small icon, the title and the close button: at the card's top.
    pub fn label(&self, i: usize) -> Rect {
        let c = self.card(i);
        Rect::from_xywh(c.left + self.inset, c.top + self.inset, c.width() - 2 * self.inset, self.row_h)
    }

    /// The small icon's side, device px.
    pub fn small_icon(&self) -> i32 {
        px(20.0 * self.factor, self.scale)
    }

    /// The large icon shown in place of the picture of a minimized window, device px.
    pub fn large_icon(&self) -> i32 {
        px(64.0 * self.factor, self.scale)
    }

    /// The card under a point of the panel's client area.
    pub fn card_at(&self, x: i32, y: i32) -> Option<usize> {
        (0..self.visible).find(|&i| self.card(i).contains(x, y))
    }

    /// The panel's size, logical px (what the window is created with).
    pub fn window_logical(&self) -> (f32, f32) {
        (self.window.width() as f32 / self.scale, self.window.height() as f32 / self.scale)
    }
}

/// The rectangle of a picture of `src` (width, height) drawn inside `boxr`: as large as fits without changing its proportions and
/// without growing past its own size, centred. An empty source gives the whole box.
pub fn fit_picture(src: (i32, i32), boxr: Rect) -> Rect {
    if src.0 <= 0 || src.1 <= 0 {
        return boxr;
    }
    let k = (boxr.width() as f32 / src.0 as f32).min(boxr.height() as f32 / src.1 as f32).min(1.0);
    let (w, h) = (((src.0 as f32 * k).round() as i32).max(1), ((src.1 as f32 * k).round() as i32).max(1));
    Rect::from_xywh(boxr.left + (boxr.width() - w) / 2, boxr.top + (boxr.height() - h) / 2, w, h)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FHD: Rect = Rect::new(0, 0, 1920, 1032);
    const QHD: Rect = Rect::new(0, 0, 2560, 1392);

    #[test]
    fn a_few_windows_make_one_row_at_full_size() {
        let l = plan(4, FHD, 1.0);
        assert_eq!((l.cols, l.rows, l.visible), (4, 1, 4));
        assert_eq!(l.factor, 1.0);
        assert_eq!(l.card(0).width(), 224);
        assert_eq!(l.card(0).height(), 176);
    }

    #[test]
    fn twelve_windows_fit_at_full_size_on_an_ordinary_monitor() {
        for (work, scale) in [(FHD, 1.0), (QHD, 1.0), (Rect::new(0, 0, 2880, 1560), 1.5), (QHD, 1.25)] {
            let l = plan(12, work, scale);
            assert_eq!(l.factor, 1.0, "12 windows on {work:?} at {scale}");
            assert_eq!(l.visible, 12);
            assert!(work.covers(&l.window), "{:?} in {work:?}", l.window);
        }
    }

    #[test]
    fn rows_are_evened_out() {
        // 1920 wide: 7 columns would fit; 12 windows are two rows of 6, not 7 and 5
        let l = plan(12, FHD, 1.0);
        assert_eq!((l.cols, l.rows), (6, 2));
        // 8 on a wide monitor: one row if it fits
        let l = plan(8, QHD, 1.0);
        assert_eq!((l.cols, l.rows), (8, 1));
    }

    #[test]
    fn more_windows_scale_the_cards_down() {
        let l = plan(40, FHD, 1.0);
        assert!(l.factor < 1.0 && l.factor >= MIN_FACTOR, "{}", l.factor);
        assert_eq!(l.visible, 40);
        assert!(l.window.width() as f32 <= 1920.0 * MAX_WIDTH_SHARE + 1.0);
        assert!(l.window.height() as f32 <= 1032.0 * MAX_HEIGHT_SHARE + 1.0);
        assert!(l.card(0).width() < 224);
    }

    #[test]
    fn beyond_half_size_the_oldest_are_not_shown() {
        let l = plan(400, FHD, 1.0);
        assert_eq!(l.factor, MIN_FACTOR);
        assert!(l.visible < 400 && l.visible > 12, "{}", l.visible);
        assert!(FHD.covers(&l.window));
        assert!(l.window.height() as f32 <= 1032.0 * MAX_HEIGHT_SHARE + 1.0);
    }

    #[test]
    fn a_small_screen_scales_down_for_twelve() {
        let l = plan(12, Rect::new(0, 0, 1280, 680), 1.0);
        assert!(l.factor < 1.0);
        assert_eq!(l.visible, 12);
    }

    #[test]
    fn the_panel_is_centred_in_the_work_area_including_a_negative_origin() {
        let work = Rect::new(-1080, -300, 0, 1620); // a portrait monitor left of the primary
        let l = plan(3, work, 1.0);
        let (cx, cy) = ((l.window.left + l.window.right) / 2, (l.window.top + l.window.bottom) / 2);
        assert!((cx - (work.left + work.right) / 2).abs() <= 1);
        assert!((cy - (work.top + work.bottom) / 2).abs() <= 1);
        assert!(work.covers(&l.window));
    }

    #[test]
    fn cards_do_not_overlap_and_stay_inside_the_panel() {
        for n in [1, 2, 5, 7, 12, 13, 30] {
            let l = plan(n, FHD, 1.0);
            let client = Rect::new(0, 0, l.window.width(), l.window.height());
            for i in 0..l.visible {
                assert!(client.covers(&l.card(i)), "card {i} of {n}");
                assert!(l.card(i).covers(&l.picture(i)) && l.card(i).covers(&l.label(i)), "card {i} of {n}");
                for j in i + 1..l.visible {
                    let (a, b) = (l.card(i), l.card(j));
                    let apart = a.right <= b.left || b.right <= a.left || a.bottom <= b.top || b.bottom <= a.top;
                    assert!(apart, "cards {i} and {j} of {n} overlap: {a:?} {b:?}");
                }
            }
        }
    }

    #[test]
    fn the_picture_box_is_above_the_label_row() {
        let l = plan(6, FHD, 1.0);
        assert!(l.label(0).bottom <= l.picture(0).top, "the row is on top, the picture under it");
    }

    #[test]
    fn a_short_last_row_is_centred() {
        // 7 cards, 4 columns -> rows of 4 and 3 (7 on a width that fits 4)
        let work = Rect::new(0, 0, 1100, 1000);
        let l = plan(7, work, 1.0);
        assert_eq!(l.cols, 4);
        let first_row_left = l.card(0).left;
        let last_row_left = l.card(4).left;
        assert!(last_row_left > first_row_left, "{last_row_left} vs {first_row_left}");
        // symmetric: the space left of the row equals the space right of it
        let client_w = l.window.width();
        let left_space = l.card(4).left;
        let right_space = client_w - l.card(6).right;
        assert!((left_space - right_space).abs() <= 1, "{left_space} vs {right_space}");
    }

    #[test]
    fn at_150_percent_the_numbers_scale_once() {
        let l = plan(3, Rect::new(0, 0, 2880, 1500), 1.5);
        assert_eq!(l.card(0).width(), 336);
        assert_eq!(l.card(0).height(), 264);
        assert_eq!(l.window_logical().0, l.window.width() as f32 / 1.5);
    }

    #[test]
    fn a_card_is_found_by_a_point_inside_it_and_not_by_the_gap() {
        let l = plan(4, FHD, 1.0);
        let c1 = l.card(1);
        assert_eq!(l.card_at(c1.left + 5, c1.top + 5), Some(1));
        let gap_x = l.card(0).right + 2;
        assert_eq!(l.card_at(gap_x, l.card(0).top + 10), None);
        assert_eq!(l.card_at(-5, -5), None);
    }

    #[test]
    fn zero_windows_and_a_bad_scale_do_not_panic() {
        let l = plan(0, FHD, 0.0);
        assert_eq!(l.visible, 1);
        assert!(l.window.width() > 0);
    }

    #[test]
    fn a_picture_keeps_its_proportions_and_never_grows_past_its_size() {
        let b = Rect::from_xywh(100, 100, 204, 124);
        // a wide window is limited by the width
        let r = fit_picture((1920, 1080), b);
        assert_eq!(r.width(), 204);
        assert!((r.height() as f32 - 204.0 * 1080.0 / 1920.0).abs() <= 1.0);
        assert!(b.covers(&r));
        // a tall one by the height
        let r = fit_picture((600, 1200), b);
        assert_eq!(r.height(), 124);
        // a small one stays small and centred
        let r = fit_picture((100, 50), b);
        assert_eq!((r.width(), r.height()), (100, 50));
        assert_eq!((r.left + r.right) / 2, (b.left + b.right) / 2);
        // nothing known: the whole box
        assert_eq!(fit_picture((0, 0), b), b);
    }

    #[test]
    fn mission_control_layout_fills_work_area_without_overlapping_cards() {
        let rects = [
            [0, 0, 1280, 1000],
            [1280, 0, 1280, 720],
            [200, 300, 900, 650],
            [1100, 400, 800, 600],
            [40, 50, 1920, 1080],
        ];
        let l = plan_mission_control(&rects, QHD, 1.0, MISSION_TOP_BAR_H);
        assert_eq!(l.window, QHD);
        assert_eq!(l.visible, rects.len());
        let top_bar_px = MISSION_TOP_BAR_H.round() as i32;
        let client = Rect::new(0, 0, QHD.width(), QHD.height());
        for i in 0..l.visible {
            let c = l.card(i);
            assert!(client.covers(&c), "card {i} out of bounds: {c:?}");
            assert!(c.top >= top_bar_px, "card {i} intruded into top Spaces bar: {c:?}");
            assert!(c.width() > 300, "Mission Control cards should be large previews, got {c:?}");
            assert!(c.covers(&l.picture(i)) && c.covers(&l.label(i)));
            for j in i + 1..l.visible {
                let b = l.card(j);
                let apart = c.right <= b.left || b.right <= c.left || c.bottom <= b.top || b.bottom <= c.top;
                assert!(apart, "Mission Control cards {i} and {j} overlap: {c:?} vs {b:?}");
            }
        }
    }

    #[test]
    fn extend_for_strip_centers_single_card_and_reserves_strip_height() {
        let mut l = plan(1, FHD, 1.0);
        let orig_h = l.window.height();
        l.extend_for_strip(420, 58, FHD);
        assert_eq!(l.window.width(), 420);
        assert_eq!(l.window.height(), orig_h + 58);
        let c0 = l.card(0);
        let left_space = c0.left;
        let right_space = l.window.width() - c0.right;
        assert!((left_space - right_space).abs() <= 1, "single card must stay centered: {left_space} vs {right_space}");
    }
}
