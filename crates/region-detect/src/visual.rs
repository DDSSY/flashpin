use capture::{CapturedImage, Point, Rect};

#[derive(Clone, Copy)]
struct EdgePeak {
    pos: usize,
    score: f32,
}

/// Fast (< 1 ms) local gradient-based visual box detector inside a large UIA/Win32 container.
/// Ideal for snapping modal dialogs, cards, images, chat bubbles, or code blocks inside
/// Electron / Chromium / custom-drawn windows where accessibility hierarchies miss web containers.
pub fn detect_visual_box_at(
    img: &CapturedImage,
    desktop_origin: Point,
    cursor: Point,
    container: Rect,
) -> Option<Rect> {
    if img.width < 64 || img.height < 64 || container.width < 180 || container.height < 140 {
        return None;
    }

    let img_rect = Rect::new(
        desktop_origin.x,
        desktop_origin.y,
        img.width as i32,
        img.height as i32,
    );
    let bounds = container.intersect(img_rect)?;
    if bounds.width < 180 || bounds.height < 140 {
        return None;
    }
    if !bounds.contains_point(cursor) {
        return None;
    }

    let lx0 = (bounds.x - desktop_origin.x) as usize;
    let ly0 = (bounds.y - desktop_origin.y) as usize;
    let lx1 = (bounds.right() - desktop_origin.x) as usize;
    let ly1 = (bounds.bottom() - desktop_origin.y) as usize;
    let cx = (cursor.x - desktop_origin.x) as usize;
    let cy = (cursor.y - desktop_origin.y) as usize;

    // Large scan radius covers tall/wide web modals even when hovering near top or bottom controls.
    let rx0 = cx.saturating_sub(1200).max(lx0 + 2);
    let rx1 = (cx + 1200).min(lx1.saturating_sub(2));
    let ry0 = cy.saturating_sub(1000).max(ly0 + 2);
    let ry1 = (cy + 1000).min(ly1.saturating_sub(2));
    if cx <= rx0 + 12 || cx + 12 >= rx1 || cy <= ry0 + 10 || cy + 10 >= ry1 {
        return None;
    }

    let probe_half = 48usize;
    let h_lo = cx.saturating_sub(probe_half).max(rx0);
    let h_hi = (cx + probe_half).min(rx1);
    let v_lo = cy.saturating_sub(probe_half).max(ry0);
    let v_hi = (cy + probe_half).min(ry1);

    // 1. Collect up to 6 strongest border peaks in each of the 4 directions (never stop on weak inner lines).
    let top_peaks = collect_axis_peaks(img, ry0, cy.saturating_sub(8), h_lo, h_hi, true);
    let bot_peaks = collect_axis_peaks(img, cy + 8, ry1, h_lo, h_hi, true);
    let left_peaks = collect_axis_peaks(img, rx0, cx.saturating_sub(10), v_lo, v_hi, false);
    let right_peaks = collect_axis_peaks(img, cx + 10, rx1, v_lo, v_hi, false);

    if top_peaks.is_empty()
        || bot_peaks.is_empty()
        || left_peaks.is_empty()
        || right_peaks.is_empty()
    {
        return None;
    }

    // 2. Evaluate full-perimeter closure across candidate 4-tuples and pick the strongest true dialog/card.
    let container_area = (bounds.width as i64) * (bounds.height as i64);
    let mut best: Option<(f32, usize, usize, usize, usize)> = None;

    for tp in &top_peaks {
        for bp in &bot_peaks {
            let bh = bp.pos.saturating_sub(tp.pos) as i32;
            if bh < 134 {
                continue;
            }
            for lp in &left_peaks {
                for rp in &right_peaks {
                    let bw = rp.pos.saturating_sub(lp.pos) as i32;
                    if bw < 174 {
                        continue;
                    }
                    let box_area = (bw as i64) * (bh as i64);
                    if box_area * 100 >= container_area * 92 {
                        continue;
                    }

                    let h_span_lo = lp.pos + 6;
                    let h_span_hi = rp.pos.saturating_sub(6);
                    let v_span_lo = tp.pos + 6;
                    let v_span_hi = bp.pos.saturating_sub(6);
                    if h_span_hi <= h_span_lo + 16 || v_span_hi <= v_span_lo + 16 {
                        continue;
                    }

                    let (top_mean, top_coh) = edge_metrics(img, tp.pos, h_span_lo, h_span_hi, true);
                    if top_coh < 0.72 || top_mean < 14.0 {
                        continue;
                    }
                    let (bot_mean, bot_coh) = edge_metrics(img, bp.pos, h_span_lo, h_span_hi, true);
                    if bot_coh < 0.72 || bot_mean < 14.0 {
                        continue;
                    }
                    let (left_mean, left_coh) =
                        edge_metrics(img, lp.pos, v_span_lo, v_span_hi, false);
                    if left_coh < 0.72 || left_mean < 14.0 {
                        continue;
                    }
                    let (right_mean, right_coh) =
                        edge_metrics(img, rp.pos, v_span_lo, v_span_hi, false);
                    if right_coh < 0.72 || right_mean < 14.0 {
                        continue;
                    }

                    let mean_4 = (top_mean + bot_mean + left_mean + right_mean) * 0.25;
                    if mean_4 < 20.0 {
                        continue;
                    }
                    let min_coh = top_coh.min(bot_coh).min(left_coh).min(right_coh);
                    let area_ratio = (box_area as f32 / (180.0 * 140.0)).max(1.0);
                    let score = mean_4 * min_coh * (1.0 + 0.18 * area_ratio.ln());

                    if best.is_none_or(|(best_score, ..)| score > best_score) {
                        best = Some((score, lp.pos, rp.pos, tp.pos, bp.pos));
                    }
                }
            }
        }
    }

    let (_, raw_lx, raw_rx, raw_ty, raw_by) = best?;

    // 3. Snap each winning border within ±2px to the exact 1px step edge.
    let lx = refine_border_1px(
        img,
        raw_lx,
        raw_ty + 6,
        raw_by.saturating_sub(6),
        false,
        lx0,
        lx1,
    );
    let rx = refine_border_1px(
        img,
        raw_rx,
        raw_ty + 6,
        raw_by.saturating_sub(6),
        false,
        lx0,
        lx1,
    );
    let ty = refine_border_1px(
        img,
        raw_ty,
        raw_lx + 6,
        raw_rx.saturating_sub(6),
        true,
        ly0,
        ly1,
    );
    let by = refine_border_1px(
        img,
        raw_by,
        raw_lx + 6,
        raw_rx.saturating_sub(6),
        true,
        ly0,
        ly1,
    );

    let bw = rx.saturating_sub(lx) as i32;
    let bh = by.saturating_sub(ty) as i32;
    if bw < 180 || bh < 140 {
        return None;
    }

    let result = Rect::new(
        desktop_origin.x + lx as i32,
        desktop_origin.y + ty as i32,
        bw,
        bh,
    );
    result.contains_point(cursor).then_some(result)
}

fn collect_axis_peaks(
    img: &CapturedImage,
    start: usize,
    end: usize,
    span_lo: usize,
    span_hi: usize,
    is_horiz: bool,
) -> Vec<EdgePeak> {
    if end <= start || span_hi <= span_lo + 4 {
        return Vec::new();
    }

    // Group adjacent hits (within 8px) into local peaks, then enforce >= 20px spacing.
    let mut raw_peaks: Vec<EdgePeak> = Vec::new();
    for pos in (start..=end).step_by(2) {
        let (mean, coh) = edge_metrics(img, pos, span_lo, span_hi, is_horiz);
        if mean >= 12.0 && coh >= 0.70 {
            let score = mean * coh;
            if let Some(last) = raw_peaks.last_mut() {
                if pos.saturating_sub(last.pos) <= 8 {
                    if score > last.score {
                        last.pos = pos;
                        last.score = score;
                    }
                    continue;
                }
            }
            raw_peaks.push(EdgePeak { pos, score });
        }
    }

    raw_peaks.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let mut chosen: Vec<EdgePeak> = Vec::with_capacity(6);
    for cand in raw_peaks {
        if chosen.iter().all(|p| p.pos.abs_diff(cand.pos) >= 20) {
            chosen.push(cand);
            if chosen.len() >= 6 {
                break;
            }
        }
    }
    chosen
}

fn refine_border_1px(
    img: &CapturedImage,
    approx: usize,
    span_lo: usize,
    span_hi: usize,
    is_horiz: bool,
    min_bound: usize,
    max_bound: usize,
) -> usize {
    if span_hi <= span_lo + 4 {
        return approx;
    }
    let lo = approx.saturating_sub(2).max(min_bound + 1);
    let hi = (approx + 2).min(max_bound.saturating_sub(1));
    let step = ((span_hi - span_lo) / 15).max(1);
    let mut best_pos = approx;
    let mut best_grad = -1.0_f32;
    for pos in lo..=hi {
        let mut sum = 0.0_f32;
        let mut count = 0usize;
        for s in (span_lo..=span_hi).step_by(step) {
            let d = if is_horiz {
                pixel_contrast_at(img, s, pos - 1, s, pos)
            } else {
                pixel_contrast_at(img, pos - 1, s, pos, s)
            };
            sum += d;
            count += 1;
        }
        let avg = if count > 0 { sum / count as f32 } else { 0.0 };
        if avg > best_grad {
            best_grad = avg;
            best_pos = pos;
        }
    }
    best_pos
}

#[inline]
fn pixel_contrast_at(img: &CapturedImage, x1: usize, y1: usize, x2: usize, y2: usize) -> f32 {
    let i1 = (y1 * img.width as usize + x1) * 4;
    let i2 = (y2 * img.width as usize + x2) * 4;
    let b1 = img.bgra[i1] as f32;
    let g1 = img.bgra[i1 + 1] as f32;
    let r1 = img.bgra[i1 + 2] as f32;
    let b2 = img.bgra[i2] as f32;
    let g2 = img.bgra[i2 + 1] as f32;
    let r2 = img.bgra[i2 + 2] as f32;

    let luma1 = 0.114 * b1 + 0.587 * g1 + 0.299 * r1;
    let luma2 = 0.114 * b2 + 0.587 * g2 + 0.299 * r2;
    let luma_diff = (luma1 - luma2).abs();
    let max_ch_diff = (r1 - r2).abs().max((g1 - g2).abs()).max((b1 - b2).abs());
    luma_diff.max(max_ch_diff * 0.75)
}

fn edge_metrics(
    img: &CapturedImage,
    fixed_pos: usize,
    span_lo: usize,
    span_hi: usize,
    is_horiz: bool,
) -> (f32, f32) {
    if span_hi <= span_lo + 4 {
        return (0.0, 0.0);
    }
    if is_horiz {
        if fixed_pos < 2 || fixed_pos + 2 >= img.height as usize {
            return (0.0, 0.0);
        }
    } else if fixed_pos < 2 || fixed_pos + 2 >= img.width as usize {
        return (0.0, 0.0);
    }

    let step = ((span_hi - span_lo) / 23).max(1);
    let mut sum = 0.0_f32;
    let mut coherent = 0usize;
    let mut total = 0usize;
    for s in (span_lo..=span_hi).step_by(step) {
        let d = if is_horiz {
            pixel_contrast_at(img, s, fixed_pos - 2, s, fixed_pos + 2)
        } else {
            pixel_contrast_at(img, fixed_pos - 2, s, fixed_pos + 2, s)
        };
        sum += d;
        if d >= 10.0 {
            coherent += 1;
        }
        total += 1;
    }
    if total == 0 {
        return (0.0, 0.0);
    }
    (sum / total as f32, coherent as f32 / total as f32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snaps_tight_card_inside_large_container_and_rejects_flat_canvas() {
        let flat = CapturedImage::new_filled(600, 400, [245, 245, 245, 255]).unwrap();
        let container = Rect::new(0, 0, 600, 400);
        assert!(
            detect_visual_box_at(&flat, Point::new(0, 0), Point::new(260, 180), container)
                .is_none()
        );

        let mut img = flat;
        let card = CapturedImage::new_filled(200, 140, [42, 48, 60, 255]).unwrap();
        img.blit_at(&card, 160, 110);

        let hit = detect_visual_box_at(&img, Point::new(0, 0), Point::new(260, 180), container)
            .expect("should snap dark card inside container");
        assert!((hit.x - 160).abs() <= 4);
        assert!((hit.y - 110).abs() <= 4);
        assert!((hit.width - 200).abs() <= 6);
        assert!((hit.height - 140).abs() <= 6);
    }

    #[test]
    fn snaps_large_web_modal_with_internal_form_dividers_from_top_middle_and_bottom() {
        // Dimmed browser viewport backdrop (similar to modal mask over enterprise web app).
        let mut img = CapturedImage::new_filled(2200, 1300, [110, 114, 120, 255]).unwrap();
        let container = Rect::new(0, 0, 2200, 1300);

        // Centered 840x880 white dialog modal at (680, 210).
        let modal = CapturedImage::new_filled(840, 880, [255, 255, 255, 255]).unwrap();
        img.blit_at(&modal, 680, 210);

        // Internal gray header divider, two form field outlines, and footer bar inside modal.
        let header_line = CapturedImage::new_filled(800, 2, [225, 228, 232, 255]).unwrap();
        img.blit_at(&header_line, 700, 275);
        let small_box = CapturedImage::new_filled(190, 180, [242, 245, 248, 255]).unwrap();
        img.blit_at(&small_box, 730, 560);
        let footer_line = CapturedImage::new_filled(800, 2, [225, 228, 232, 255]).unwrap();
        img.blit_at(&footer_line, 700, 1015);
        let primary_btn = CapturedImage::new_filled(92, 34, [45, 110, 240, 255]).unwrap();
        img.blit_at(&primary_btn, 1380, 1035);

        for pt in [
            Point::new(1100, 245),  // near modal top header
            Point::new(820, 650),   // inside small inner form box
            Point::new(1280, 1050), // near modal bottom footer/buttons
        ] {
            let hit = detect_visual_box_at(&img, Point::new(0, 0), pt, container)
                .expect("should snap entire 840x880 modal instead of inner fragments");
            assert!(
                (hit.x - 680).abs() <= 4
                    && (hit.y - 210).abs() <= 4
                    && (hit.width - 840).abs() <= 6
                    && (hit.height - 880).abs() <= 6,
                "at {:?} expected ~840x880 modal at (680,210), got {:?}",
                pt,
                hit
            );
        }
    }
}
