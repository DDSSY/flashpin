use crate::CapturedImage;

/// Scroll stitching orientation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScrollDirection {
    #[default]
    Vertical,
    Horizontal,
}

/// Result of feeding a newly captured viewport frame into [`ScrollStitcher`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StitchOutcome {
    Stitched { added_rows: u32, total_height: u32 },
    Unchanged,
    NoMatch,
    MaxHeightReached,
}

struct StitchSnapshot {
    body_len: usize,
    footer_bgra: Vec<u8>,
    prev_frame: CapturedImage,
    frame_count: usize,
    added_rows: usize,
    moving_bottom: usize,
    trim_rows: usize,
}

/// Pure-Rust vertical & horizontal frame stitcher for scrolling long screenshots.
/// Automatically skips static sticky headers/footers before matching the scrolled content band.
pub struct ScrollStitcher {
    direction: ScrollDirection,
    width: u32,
    frame_height: u32,
    max_height: u32,
    body_bgra: Vec<u8>,
    footer_bgra: Vec<u8>,
    prev_frame: CapturedImage,
    frame_count: usize,
    undo_history: Vec<StitchSnapshot>,
}

impl ScrollStitcher {
    pub fn new(first_frame: CapturedImage) -> Self {
        Self::with_direction(first_frame, ScrollDirection::Vertical)
    }

    pub fn with_direction(first_frame: CapturedImage, direction: ScrollDirection) -> Self {
        let oriented = match direction {
            ScrollDirection::Vertical => first_frame,
            ScrollDirection::Horizontal => transpose_image(&first_frame),
        };
        let width = oriented.width;
        let frame_height = oriented.height;
        let body_bgra = oriented.bgra.clone();
        Self {
            direction,
            width,
            frame_height,
            max_height: 20_000,
            body_bgra,
            footer_bgra: Vec::new(),
            prev_frame: oriented,
            frame_count: 1,
            undo_history: Vec::new(),
        }
    }

    pub fn direction(&self) -> ScrollDirection {
        self.direction
    }

    fn total_axis_extent(&self) -> u32 {
        let row_bytes = (self.width as usize).saturating_mul(4).max(1);
        ((self.body_bgra.len() + self.footer_bgra.len()) / row_bytes) as u32
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_history.is_empty()
    }

    /// Returns the row (or column when horizontal) extent appended by the most recent stitch.
    pub fn last_added_rows(&self) -> Option<u32> {
        self.undo_history.last().map(|s| s.added_rows as u32)
    }

    /// Reverts the most recent successfully stitched frame, returning `true` if reverted.
    pub fn undo_last_frame(&mut self) -> bool {
        let Some(snap) = self.undo_history.pop() else {
            return false;
        };
        self.body_bgra.truncate(snap.body_len);
        self.footer_bgra = snap.footer_bgra;
        self.prev_frame = snap.prev_frame;
        self.frame_count = snap.frame_count;
        true
    }

    /// Fine-tunes the seam overlap of the most recent stitched segment by `delta_rows`
    /// (positive expands the appended segment downward/rightward; negative trims overlap).
    /// Returns `Some((new_added_rows, new_total_extent))` when adjusted.
    pub fn adjust_last_seam(&mut self, delta_rows: i32) -> Option<(u32, u32)> {
        if delta_rows == 0 {
            return self
                .last_added_rows()
                .map(|a| (a, self.total_axis_extent()));
        }
        let row_bytes = (self.width as usize).saturating_mul(4);
        if row_bytes == 0 {
            return None;
        }
        let max_height = self.max_height as usize;
        let footer_rows = self.footer_bgra.len() / row_bytes;
        let snap = self.undo_history.last_mut()?;

        let base_rows = (snap.body_len / row_bytes).saturating_sub(snap.trim_rows);
        let max_by_frame = snap.moving_bottom;
        let max_by_height = max_height.saturating_sub(base_rows + footer_rows);
        let max_added = max_by_frame.min(max_by_height).max(1);
        let next_added =
            (snap.added_rows as i64 + delta_rows as i64).clamp(1, max_added as i64) as usize;
        if next_added == snap.added_rows {
            return None;
        }

        let base_bytes = base_rows * row_bytes;
        self.body_bgra.truncate(base_bytes);
        let append_start = (snap.moving_bottom - next_added) * row_bytes;
        let append_end = snap.moving_bottom * row_bytes;
        if append_end <= self.prev_frame.bgra.len() {
            self.body_bgra
                .extend_from_slice(&self.prev_frame.bgra[append_start..append_end]);
            snap.added_rows = next_added;
            return Some((next_added as u32, self.total_axis_extent()));
        }
        None
    }

    /// Trims `rows` pixels off the tail of the stitched body (never shrinking below 32 px).
    /// Returns the actual number of rows removed.
    pub fn trim_tail_rows(&mut self, rows: u32) -> u32 {
        let row_bytes = (self.width as usize).saturating_mul(4);
        if row_bytes == 0 || rows == 0 {
            return 0;
        }
        let cur_rows = self.body_bgra.len() / row_bytes;
        let min_rows = 32usize.min(cur_rows);
        let remove = (rows as usize).min(cur_rows.saturating_sub(min_rows));
        if remove == 0 {
            return 0;
        }
        self.body_bgra.truncate((cur_rows - remove) * row_bytes);
        if let Some(last) = self.undo_history.last_mut() {
            last.added_rows = last.added_rows.saturating_sub(remove);
        }
        remove as u32
    }

    pub fn frame_count(&self) -> usize {
        self.frame_count
    }

    pub fn total_width(&self) -> u32 {
        match self.direction {
            ScrollDirection::Vertical => self.width,
            ScrollDirection::Horizontal => self.total_axis_extent(),
        }
    }

    pub fn total_height(&self) -> u32 {
        match self.direction {
            ScrollDirection::Vertical => self.total_axis_extent(),
            ScrollDirection::Horizontal => self.width,
        }
    }

    /// Attempts to match and append newly scrolled rows (or columns when `Horizontal`) from `frame`.
    pub fn push_frame(&mut self, frame: CapturedImage) -> StitchOutcome {
        let frame = match self.direction {
            ScrollDirection::Vertical => frame,
            ScrollDirection::Horizontal => transpose_image(&frame),
        };
        if frame.width != self.width
            || frame.height != self.frame_height
            || self.width == 0
            || self.frame_height < 32
        {
            return StitchOutcome::NoMatch;
        }

        let h = self.frame_height as usize;
        let max_static = h / 3;
        let active_x = active_horizontal_span(&self.prev_frame, &frame);

        let mut top_skip = 0usize;
        while top_skip < max_static
            && row_mad_span(&self.prev_frame, &frame, top_skip, active_x) < 2.0
        {
            top_skip += 1;
        }

        let mut bot_skip = 0usize;
        while bot_skip < max_static
            && row_mad_span(&self.prev_frame, &frame, h - 1 - bot_skip, active_x) < 2.0
        {
            bot_skip += 1;
        }

        let moving_top = top_skip;
        let moving_bottom = h.saturating_sub(bot_skip);
        if moving_bottom <= moving_top + 24 {
            return StitchOutcome::Unchanged;
        }
        let moving_h = moving_bottom - moving_top;

        // Check whether the moving region actually changed enough to represent a scroll.
        let mut total_diff = 0.0_f64;
        let mut sample_rows = 0usize;
        for y in (moving_top..moving_bottom).step_by(3) {
            total_diff += row_mad_span(&self.prev_frame, &frame, y, active_x) as f64;
            sample_rows += 1;
        }
        if sample_rows == 0 || (total_diff / sample_rows as f64) < 1.5 {
            return StitchOutcome::Unchanged;
        }

        let band_h = (moving_h / 4).clamp(16, 48);
        if moving_h <= band_h + 4 {
            return StitchOutcome::NoMatch;
        }

        // Anchor band sits near the bottom of the moving region in `prev_frame` (or shifts upward
        // if that bottom band happens to be completely flat/blank).
        let mut anchor_y = moving_bottom - band_h;
        if band_std_hint_span(&self.prev_frame, anchor_y, band_h, active_x) < 3.0 {
            let mid = moving_top + (moving_h - band_h) / 2;
            if band_std_hint_span(&self.prev_frame, mid, band_h, active_x) > 3.0 {
                anchor_y = mid;
            }
        }

        let max_dy = anchor_y.saturating_sub(moving_top);
        if max_dy < 4 {
            return StitchOutcome::NoMatch;
        }

        // Exhaustive 1-px vertical scan on compact row signatures avoids coarse-grid aliasing
        // on sharp 1-px text/borders while staying well under 1 ms per frame.
        let prev_sigs = build_row_sigs_span(&self.prev_frame, active_x);
        let curr_sigs = build_row_sigs_span(&frame, active_x);
        let mut top_candidates: [(u32, usize); 3] = [(u32::MAX, 4); 3];
        let y_step = if band_h >= 24 { 2 } else { 1 };

        for dy in 4..=max_dy {
            let cur_y = anchor_y - dy;
            let mut sum = 0u32;
            let worst_top = top_candidates[2].0;
            for r in (0..band_h).step_by(y_step) {
                let pa = &prev_sigs[anchor_y + r];
                let pb = &curr_sigs[cur_y + r];
                for c in 0..SIG_COLS {
                    sum += pa[c].abs_diff(pb[c]) as u32;
                }
                if sum > worst_top {
                    break;
                }
            }
            if sum < top_candidates[2].0 {
                top_candidates[2] = (sum, dy);
                top_candidates.sort_unstable_by_key(|item| item.0);
            }
        }

        // Verify top signature matches (plus +/-1 px neighbors) with denser full-frame sampling.
        let mut best_dy = top_candidates[0].1;
        let mut best_mad = f32::INFINITY;
        for &(_, cand_dy) in &top_candidates {
            if cand_dy == 0 {
                continue;
            }
            let lo = cand_dy.saturating_sub(1).max(4);
            let hi = (cand_dy + 1).min(max_dy);
            for dy in lo..=hi {
                let cur_y = anchor_y - dy;
                let mad =
                    band_mad_span(&self.prev_frame, anchor_y, &frame, cur_y, band_h, active_x);
                if mad < best_mad {
                    best_mad = mad;
                    best_dy = dy;
                }
            }
        }

        if best_mad > 14.0 {
            return StitchOutcome::NoMatch;
        }

        let row_bytes = (self.width as usize) * 4;
        // On the first scroll that exhibits a static sticky footer, trim that footer off the end of frame 1's body.
        let trim_rows = if self.footer_bgra.is_empty() && bot_skip > 0 {
            bot_skip.min(self.body_bgra.len() / row_bytes)
        } else {
            0
        };
        let next_body_rows = (self.body_bgra.len() / row_bytes) - trim_rows + best_dy;
        let next_total_rows = next_body_rows + bot_skip;
        if next_total_rows > self.max_height as usize {
            return StitchOutcome::MaxHeightReached;
        }

        if self.undo_history.len() >= 32 {
            self.undo_history.remove(0);
        }
        self.undo_history.push(StitchSnapshot {
            body_len: self.body_bgra.len(),
            footer_bgra: self.footer_bgra.clone(),
            prev_frame: self.prev_frame.clone(),
            frame_count: self.frame_count,
            added_rows: best_dy,
            moving_bottom,
            trim_rows,
        });

        if trim_rows > 0 {
            self.body_bgra
                .truncate(self.body_bgra.len() - trim_rows * row_bytes);
        }

        let append_start = (moving_bottom - best_dy) * row_bytes;
        let append_end = moving_bottom * row_bytes;
        self.body_bgra
            .extend_from_slice(&frame.bgra[append_start..append_end]);

        if bot_skip > 0 {
            let foot_start = moving_bottom * row_bytes;
            let foot_end = h * row_bytes;
            self.footer_bgra.clear();
            self.footer_bgra
                .extend_from_slice(&frame.bgra[foot_start..foot_end]);
        }

        self.prev_frame = frame;
        self.frame_count += 1;

        StitchOutcome::Stitched {
            added_rows: best_dy as u32,
            total_height: self.total_axis_extent(),
        }
    }

    /// Produces the stitched tall/wide `CapturedImage` combining accumulated body and sticky footer.
    pub fn current_image(&self) -> CapturedImage {
        let mut bgra = Vec::with_capacity(self.body_bgra.len() + self.footer_bgra.len());
        bgra.extend_from_slice(&self.body_bgra);
        bgra.extend_from_slice(&self.footer_bgra);
        let raw = CapturedImage {
            width: self.width,
            height: self.total_axis_extent(),
            bgra,
        };
        match self.direction {
            ScrollDirection::Vertical => raw,
            ScrollDirection::Horizontal => transpose_image(&raw),
        }
    }
}

/// Involutive pixel transpose `(x, y) <-> (y, x)` allowing horizontal stitching to reuse the
/// exact vertical matcher + sticky band detection with zero duplicated heuristics.
fn transpose_image(img: &CapturedImage) -> CapturedImage {
    let w = img.width as usize;
    let h = img.height as usize;
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        for x in 0..w {
            let src = (y * w + x) * 4;
            let dst = (x * h + y) * 4;
            out[dst..dst + 4].copy_from_slice(&img.bgra[src..src + 4]);
        }
    }
    CapturedImage {
        width: img.height,
        height: img.width,
        bgra: out,
    }
}

const SIG_COLS: usize = 24;

fn horizontal_sample_bounds(w: usize) -> (usize, usize) {
    if w >= 120 {
        let left_margin = (w / 40).min(12);
        let right_margin = (w / 16).clamp(18, 28);
        (left_margin, w.saturating_sub(right_margin))
    } else {
        (0, w)
    }
}

fn active_horizontal_span(a: &CapturedImage, b: &CapturedImage) -> (usize, usize) {
    let w = a.width as usize;
    let h = a.height as usize;
    let (base_lo, base_hi) = horizontal_sample_bounds(w);
    let span = base_hi.saturating_sub(base_lo);
    if span < 80 || h < 16 {
        return (base_lo, base_hi);
    }
    let y_step = (h / 24).clamp(1, 8);
    let col_mad = |x: usize| -> f32 {
        let mut sum = 0.0_f32;
        let mut cnt = 0usize;
        for y in (0..h).step_by(y_step) {
            sum += (luma_at(a, x, y) - luma_at(b, x, y)).abs();
            cnt += 1;
        }
        if cnt == 0 {
            0.0
        } else {
            sum / cnt as f32
        }
    };

    let max_trim = (span * 35) / 100;
    let mut left_trim = 0usize;
    while left_trim + 2 < max_trim && col_mad(base_lo + left_trim) < 2.0 {
        left_trim += 2;
    }
    let mut right_trim = 0usize;
    while right_trim + 2 < max_trim && col_mad(base_hi - 1 - right_trim) < 2.0 {
        right_trim += 2;
    }
    let lo = base_lo + left_trim;
    let hi = base_hi.saturating_sub(right_trim);
    if hi.saturating_sub(lo) >= 48 {
        (lo, hi)
    } else {
        (base_lo, base_hi)
    }
}

fn build_row_sigs_span(
    img: &CapturedImage,
    (x_start, x_end): (usize, usize),
) -> Vec<[u8; SIG_COLS]> {
    let w = img.width as usize;
    let h = img.height as usize;
    let mut sigs = Vec::with_capacity(h);
    if w == 0 {
        return sigs;
    }
    let span = x_end.saturating_sub(x_start).max(1);
    for y in 0..h {
        let mut row = [0u8; SIG_COLS];
        for (i, slot) in row.iter_mut().enumerate() {
            let x = (x_start + ((i * 2 + 1) * span) / (SIG_COLS * 2)).min(w - 1);
            *slot = luma_at(img, x, y).round().clamp(0.0, 255.0) as u8;
        }
        sigs.push(row);
    }
    sigs
}

#[inline]
fn luma_at(img: &CapturedImage, x: usize, y: usize) -> f32 {
    let idx = (y * img.width as usize + x) * 4;
    let b = img.bgra[idx] as f32;
    let g = img.bgra[idx + 1] as f32;
    let r = img.bgra[idx + 2] as f32;
    0.114 * b + 0.587 * g + 0.299 * r
}

fn row_mad_span(
    a: &CapturedImage,
    b: &CapturedImage,
    y: usize,
    (x_start, x_end): (usize, usize),
) -> f32 {
    let span = x_end.saturating_sub(x_start);
    let step = (span / 32).clamp(1, 4);
    let mut sum = 0.0_f32;
    let mut cnt = 0usize;
    for x in (x_start..x_end).step_by(step) {
        sum += (luma_at(a, x, y) - luma_at(b, x, y)).abs();
        cnt += 1;
    }
    if cnt == 0 {
        0.0
    } else {
        sum / cnt as f32
    }
}

fn band_mad_span(
    a: &CapturedImage,
    ay0: usize,
    b: &CapturedImage,
    by0: usize,
    band_h: usize,
    (x_start, x_end): (usize, usize),
) -> f32 {
    let span = x_end.saturating_sub(x_start);
    let x_step = (span / 48).clamp(1, 4);
    let y_step = if band_h >= 24 { 2 } else { 1 };
    let mut sum = 0.0_f32;
    let mut cnt = 0usize;
    for dy in (0..band_h).step_by(y_step) {
        for x in (x_start..x_end).step_by(x_step) {
            sum += (luma_at(a, x, ay0 + dy) - luma_at(b, x, by0 + dy)).abs();
            cnt += 1;
        }
    }
    if cnt == 0 {
        f32::INFINITY
    } else {
        sum / cnt as f32
    }
}

fn band_std_hint_span(
    img: &CapturedImage,
    y0: usize,
    band_h: usize,
    (x_start, x_end): (usize, usize),
) -> f32 {
    let span = x_end.saturating_sub(x_start);
    let x_step = (span / 24).clamp(1, 8);
    let mut min_l = f32::INFINITY;
    let mut max_l = f32::NEG_INFINITY;
    for dy in (0..band_h).step_by(3) {
        for x in (x_start..x_end).step_by(x_step) {
            let l = luma_at(img, x, y0 + dy);
            min_l = min_l.min(l);
            max_l = max_l.max(l);
        }
    }
    (max_l - min_l).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Rect;

    fn make_textured_canvas(w: u32, h: u32) -> CapturedImage {
        let mut img = CapturedImage::new_filled(w, h, [0, 0, 0, 255]).unwrap();
        for y in 0..h {
            for x in 0..w {
                // Non-periodic gradient + stripes + localized bars so every row offset is unique.
                let r = ((x * 3 + y * 5 + (y / 7) * 29) % 256) as u8;
                let g = ((x * 7 + (y * y) / 17) % 256) as u8;
                let b = (((y * 11) ^ (x * 13)) % 256) as u8;
                let idx = ((y * w + x) * 4) as usize;
                img.bgra[idx..idx + 4].copy_from_slice(&[b, g, r, 255]);
            }
        }
        img
    }

    #[test]
    fn stitches_clean_vertical_scroll_frames() {
        let full = make_textured_canvas(120, 320);
        let f1 = full.crop(Rect::new(0, 0, 120, 140)).unwrap();
        let f2 = full.crop(Rect::new(0, 90, 120, 140)).unwrap();
        let f3 = full.crop(Rect::new(0, 180, 120, 140)).unwrap();

        let mut stitcher = ScrollStitcher::new(f1);
        assert_eq!(
            stitcher.push_frame(f2),
            StitchOutcome::Stitched {
                added_rows: 90,
                total_height: 230
            }
        );
        assert_eq!(
            stitcher.push_frame(f3),
            StitchOutcome::Stitched {
                added_rows: 90,
                total_height: 320
            }
        );
        assert_eq!(stitcher.frame_count(), 3);
        let stitched = stitcher.current_image();
        assert_eq!(stitched.width, 120);
        assert_eq!(stitched.height, 320);
        assert_eq!(stitched.bgra, full.bgra);
    }

    #[test]
    fn stitches_with_sticky_header_and_footer() {
        let moving_full = make_textured_canvas(120, 192);
        let make_sticky_frame = |moving_y: i32| -> CapturedImage {
            let mut frame = CapturedImage::new_filled(120, 140, [30, 30, 30, 255]).unwrap();
            let header = CapturedImage::new_filled(120, 24, [60, 40, 20, 255]).unwrap();
            let body = moving_full.crop(Rect::new(0, moving_y, 120, 96)).unwrap();
            let footer = CapturedImage::new_filled(120, 20, [20, 50, 70, 255]).unwrap();
            frame.blit_at(&header, 0, 0);
            frame.blit_at(&body, 0, 24);
            frame.blit_at(&footer, 0, 120);
            frame
        };

        let f1 = make_sticky_frame(0);
        let f2 = make_sticky_frame(48);
        let f3 = make_sticky_frame(96);

        let mut stitcher = ScrollStitcher::new(f1);
        assert_eq!(
            stitcher.push_frame(f2),
            StitchOutcome::Stitched {
                added_rows: 48,
                total_height: 188
            }
        );
        assert_eq!(
            stitcher.push_frame(f3),
            StitchOutcome::Stitched {
                added_rows: 48,
                total_height: 236
            }
        );
        let out = stitcher.current_image();
        assert_eq!(out.height, 236); // 24 header + 192 moving + 20 footer (no duplicated header/footer)
    }

    #[test]
    fn unchanged_frame_returns_unchanged() {
        let full = make_textured_canvas(100, 120);
        let mut stitcher = ScrollStitcher::new(full.clone());
        assert_eq!(stitcher.push_frame(full), StitchOutcome::Unchanged);
        assert_eq!(stitcher.total_height(), 120);
    }

    #[test]
    fn stitches_browser_page_with_moving_right_scrollbar() {
        let full = make_textured_canvas(320, 260);
        let with_scrollbar = |scroll_y: i32, thumb_y: i32| -> CapturedImage {
            let mut frame = full.crop(Rect::new(0, scroll_y, 320, 140)).unwrap();
            let track = CapturedImage::new_filled(16, 140, [240, 240, 240, 255]).unwrap();
            let thumb = CapturedImage::new_filled(12, 36, [120, 120, 120, 255]).unwrap();
            frame.blit_at(&track, 304, 0);
            frame.blit_at(&thumb, 306, thumb_y);
            frame
        };

        let f1 = with_scrollbar(0, 8);
        let f2 = with_scrollbar(60, 48);
        let f3 = with_scrollbar(120, 88);

        let mut stitcher = ScrollStitcher::new(f1);
        assert_eq!(
            stitcher.push_frame(f2),
            StitchOutcome::Stitched {
                added_rows: 60,
                total_height: 200
            }
        );
        assert_eq!(
            stitcher.push_frame(f3),
            StitchOutcome::Stitched {
                added_rows: 60,
                total_height: 260
            }
        );
        assert!(stitcher.can_undo());
        assert!(stitcher.undo_last_frame());
        assert_eq!(stitcher.total_height(), 200);
        assert_eq!(stitcher.frame_count(), 2);
    }

    #[test]
    fn stitches_clean_horizontal_scroll_frames() {
        let full = make_textured_canvas(320, 120);
        let f1 = full.crop(Rect::new(0, 0, 140, 120)).unwrap();
        let f2 = full.crop(Rect::new(90, 0, 140, 120)).unwrap();
        let f3 = full.crop(Rect::new(180, 0, 140, 120)).unwrap();

        let mut stitcher = ScrollStitcher::with_direction(f1, ScrollDirection::Horizontal);
        assert_eq!(
            stitcher.push_frame(f2),
            StitchOutcome::Stitched {
                added_rows: 90,
                total_height: 230
            }
        );
        assert_eq!(
            stitcher.push_frame(f3),
            StitchOutcome::Stitched {
                added_rows: 90,
                total_height: 320
            }
        );
        assert_eq!(stitcher.total_width(), 320);
        assert_eq!(stitcher.total_height(), 120);
        let stitched = stitcher.current_image();
        assert_eq!(stitched.width, 320);
        assert_eq!(stitched.height, 120);
        assert_eq!(stitched.bgra, full.bgra);
    }

    #[test]
    fn stitches_with_wide_sticky_left_sidebar() {
        let full = make_textured_canvas(400, 260);
        let sidebar = CapturedImage::new_filled(110, 140, [32, 38, 48, 255]).unwrap();
        let make_frame = |scroll_y: i32| -> CapturedImage {
            let mut f = full.crop(Rect::new(0, scroll_y, 400, 140)).unwrap();
            f.blit_at(&sidebar, 0, 0);
            f
        };

        let mut stitcher = ScrollStitcher::new(make_frame(0));
        assert_eq!(
            stitcher.push_frame(make_frame(50)),
            StitchOutcome::Stitched {
                added_rows: 50,
                total_height: 190
            }
        );
        assert_eq!(
            stitcher.push_frame(make_frame(100)),
            StitchOutcome::Stitched {
                added_rows: 50,
                total_height: 240
            }
        );
        assert_eq!(stitcher.total_height(), 240);
    }

    #[test]
    fn adjusts_last_seam_and_trims_tail_rows() {
        let full = make_textured_canvas(200, 300);
        let f1 = full.crop(Rect::new(0, 0, 200, 140)).unwrap();
        let f2 = full.crop(Rect::new(0, 60, 200, 140)).unwrap();

        let mut stitcher = ScrollStitcher::new(f1);
        assert_eq!(stitcher.last_added_rows(), None);
        assert_eq!(
            stitcher.push_frame(f2),
            StitchOutcome::Stitched {
                added_rows: 60,
                total_height: 200
            }
        );
        assert_eq!(stitcher.last_added_rows(), Some(60));

        // Trim 6 rows off the last seam overlap.
        assert_eq!(stitcher.adjust_last_seam(-6), Some((54, 194)));
        assert_eq!(stitcher.total_height(), 194);
        assert_eq!(stitcher.last_added_rows(), Some(54));

        // Expand back by 10 rows.
        assert_eq!(stitcher.adjust_last_seam(10), Some((64, 204)));
        assert_eq!(stitcher.total_height(), 204);

        // Trim 12 rows directly from tail.
        assert_eq!(stitcher.trim_tail_rows(12), 12);
        assert_eq!(stitcher.total_height(), 192);
    }
}
