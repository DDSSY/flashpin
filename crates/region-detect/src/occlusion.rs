use capture::Rect;

const MAX_OCCLUSION_PIECES: usize = 256;

/// Subtracts `cut` from `rect`, returning up to 4 non-overlapping uncovered strips.
pub fn subtract_rect(rect: Rect, cut: Rect) -> Vec<Rect> {
    if !rect.is_valid() {
        return Vec::new();
    }
    let Some(overlap) = rect.intersect(cut) else {
        return vec![rect];
    };

    let mut out = Vec::with_capacity(4);

    if overlap.y > rect.y {
        out.push(Rect::new(rect.x, rect.y, rect.width, overlap.y - rect.y));
    }
    if rect.bottom() > overlap.bottom() {
        out.push(Rect::new(
            rect.x,
            overlap.bottom(),
            rect.width,
            rect.bottom() - overlap.bottom(),
        ));
    }
    if overlap.x > rect.x {
        out.push(Rect::new(
            rect.x,
            overlap.y,
            overlap.x - rect.x,
            overlap.height,
        ));
    }
    if rect.right() > overlap.right() {
        out.push(Rect::new(
            overlap.right(),
            overlap.y,
            rect.right() - overlap.right(),
            overlap.height,
        ));
    }

    out
}

/// Returns `true` when `target` is completely covered by the union of `occluders`.
pub fn is_fully_covered(target: Rect, occluders: &[Rect]) -> bool {
    if !target.is_valid() {
        return true;
    }

    let mut pieces = vec![target];
    for &occ in occluders {
        if !occ.is_valid() {
            continue;
        }
        if occ.contains_rect(target) {
            return true;
        }
        let mut next = Vec::with_capacity(pieces.len());
        for piece in pieces {
            next.extend(subtract_rect(piece, occ));
        }
        if next.is_empty() {
            return true;
        }
        if next.len() > MAX_OCCLUSION_PIECES {
            return false;
        }
        pieces = next;
    }

    pieces.is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn occlusion_culling_removes_fully_covered_window() {
        let target = Rect::new(100, 100, 400, 300);
        // Two side-by-side windows completely cover `target`.
        let occluders = vec![Rect::new(0, 0, 300, 500), Rect::new(300, 50, 300, 450)];
        assert!(is_fully_covered(target, &occluders));
    }

    #[test]
    fn occlusion_culling_keeps_partially_visible_window() {
        let target = Rect::new(100, 100, 400, 300);
        // Leaves right edge [480..500] uncovered.
        let occluders = vec![Rect::new(80, 80, 400, 350)];
        assert!(!is_fully_covered(target, &occluders));
    }
}
