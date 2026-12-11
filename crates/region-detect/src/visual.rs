use capture::{CapturedImage, Point, Rect};

/// Fast (< 1 ms) local gradient-based visual box detector inside a large UIA/Win32 container.
/// Ideal for snapping cards, images, chat bubbles, or code blocks inside Electron / Chromium / custom-drawn windows
/// where accessibility hierarchies only expose a single top-level client pane.
pub fn detect_visual_box_at(
    img: &CapturedImage,
    desktop_origin: Point,
    cursor: Point,
    container: Rect,
) -> Option<Rect> {
    if img.width < 64 || img.height < 64 || container.width < 80 || container.height < 60 {
        return None;
    }

    let img_rect = Rect::new(
        desktop_origin.x,
        desktop_origin.y,
        img.width as i32,
        img.height as i32,
    );
    let bounds = container.intersect(img_rect)?;
    if bounds.width < 80 || bounds.height < 60 {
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

    // Limit scan window around cursor to keep hover detection sub-millisecond on 4K displays.
    let rx0 = cx.saturating_sub(460).max(lx0 + 2);
    let rx1 = (cx + 460).min(lx1.saturating_sub(2));
    let ry0 = cy.saturating_sub(360).max(ly0 + 2);
    let ry1 = (cy + 360).min(ly1.saturating_sub(2));
    if cx <= rx0 + 12 || cx + 12 >= rx1 || cy <= ry0 + 10 || cy + 10 >= ry1 {
        return None;
    }

    let h_span_half = 24usize;
    let h_lo = cx.saturating_sub(h_span_half).max(rx0);
    let h_hi = (cx + h_span_half).min(rx1);
    let v_span_half = 18usize;
    let v_lo = cy.saturating_sub(v_span_half).max(ry0);
    let v_hi = (cy + v_span_half).min(ry1);

    // 1. Walk outward vertically from cursor to find top/bottom horizontal borders.
    let mut top_y = None;
    let mut top_score = 0.0_f32;
    for y in (ry0..=cy.saturating_sub(8)).rev().step_by(2) {
        let s = horiz_edge_score(img, y, h_lo, h_hi);
        if s >= 12.0 {
            top_y = Some(y);
            top_score = s;
            break;
        }
    }

    let mut bot_y = None;
    let mut bot_score = 0.0_f32;
    for y in ((cy + 8)..=ry1).step_by(2) {
        let s = horiz_edge_score(img, y, h_lo, h_hi);
        if s >= 12.0 {
            bot_y = Some(y);
            bot_score = s;
            break;
        }
    }

    // Refine vertical span to stay inside found top/bottom if both exist.
    let refined_v_lo = top_y
        .map(|y| y + 4)
        .unwrap_or(v_lo)
        .min(cy.saturating_sub(4));
    let refined_v_hi = bot_y
        .map(|y| y.saturating_sub(4))
        .unwrap_or(v_hi)
        .max(cy + 4);

    // 2. Walk outward horizontally from cursor to find left/right vertical borders.
    let mut left_x = None;
    let mut left_score = 0.0_f32;
    for x in (rx0..=cx.saturating_sub(10)).rev().step_by(2) {
        let s = vert_edge_score(img, x, refined_v_lo, refined_v_hi);
        if s >= 12.0 {
            left_x = Some(x);
            left_score = s;
            break;
        }
    }

    let mut right_x = None;
    let mut right_score = 0.0_f32;
    for x in ((cx + 10)..=rx1).step_by(2) {
        let s = vert_edge_score(img, x, refined_v_lo, refined_v_hi);
        if s >= 12.0 {
            right_x = Some(x);
            right_score = s;
            break;
        }
    }

    let (Some(lx), Some(rx), Some(ty), Some(by)) = (left_x, right_x, top_y, bot_y) else {
        return None;
    };
    let bw = rx.saturating_sub(lx) as i32;
    let bh = by.saturating_sub(ty) as i32;
    if bw < 40 || bh < 28 {
        return None;
    }

    // Require strong contrast on at least 3 edges and ensure box is meaningfully smaller than container.
    let strong_sides = [left_score, right_score, top_score, bot_score]
        .iter()
        .filter(|&&s| s >= 14.0)
        .count();
    if strong_sides < 3 {
        return None;
    }

    let box_area = (bw as i64) * (bh as i64);
    let container_area = (bounds.width as i64) * (bounds.height as i64);
    if box_area * 100 >= container_area * 92 {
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

#[inline]
fn luma_at(img: &CapturedImage, x: usize, y: usize) -> f32 {
    let idx = (y * img.width as usize + x) * 4;
    let b = img.bgra[idx] as f32;
    let g = img.bgra[idx + 1] as f32;
    let r = img.bgra[idx + 2] as f32;
    0.114 * b + 0.587 * g + 0.299 * r
}

fn horiz_edge_score(img: &CapturedImage, y: usize, x0: usize, x1: usize) -> f32 {
    if y < 2 || y + 2 >= img.height as usize || x1 <= x0 + 4 {
        return 0.0;
    }
    let step = ((x1 - x0) / 16).clamp(1, 4);
    let mut sum = 0.0_f32;
    let mut coherent = 0usize;
    let mut total = 0usize;
    for x in (x0..=x1).step_by(step) {
        let d = (luma_at(img, x, y - 2) - luma_at(img, x, y + 2)).abs();
        sum += d;
        if d >= 10.0 {
            coherent += 1;
        }
        total += 1;
    }
    if total == 0 || coherent * 10 < total * 7 {
        return 0.0;
    }
    sum / total as f32
}

fn vert_edge_score(img: &CapturedImage, x: usize, y0: usize, y1: usize) -> f32 {
    if x < 2 || x + 2 >= img.width as usize || y1 <= y0 + 4 {
        return 0.0;
    }
    let step = ((y1 - y0) / 16).clamp(1, 4);
    let mut sum = 0.0_f32;
    let mut coherent = 0usize;
    let mut total = 0usize;
    for y in (y0..=y1).step_by(step) {
        let d = (luma_at(img, x - 2, y) - luma_at(img, x + 2, y)).abs();
        sum += d;
        if d >= 10.0 {
            coherent += 1;
        }
        total += 1;
    }
    if total == 0 || coherent * 10 < total * 7 {
        return 0.0;
    }
    sum / total as f32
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
}
