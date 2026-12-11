use std::sync::Arc;

use annotator::AnnotationTool;
use capture::{CapturedImage, Rect};
use ocr::{OcrLine, OcrResult};

/// Constrains `end` cleanly when `shift` is held:
/// - Rectangle / Ellipse / Mosaic / Blur / Spotlight snap to 1:1 square/circle;
/// - Arrow snaps angle to 45° increments.
pub fn constrain_drag_end(
    tool: AnnotationTool,
    start: (f32, f32),
    end: (f32, f32),
    shift: bool,
) -> (f32, f32) {
    if !shift {
        return end;
    }
    let dx = end.0 - start.0;
    let dy = end.1 - start.1;
    match tool {
        AnnotationTool::Rectangle
        | AnnotationTool::Ellipse
        | AnnotationTool::Mosaic
        | AnnotationTool::Blur
        | AnnotationTool::Spotlight => {
            let side = dx.abs().max(dy.abs());
            (
                start.0 + if dx >= 0.0 { side } else { -side },
                start.1 + if dy >= 0.0 { side } else { -side },
            )
        }
        AnnotationTool::Arrow => {
            let len = (dx * dx + dy * dy).sqrt();
            if len < 1e-3 {
                return end;
            }
            let step = std::f32::consts::FRAC_PI_4;
            let angle = (dy.atan2(dx) / step).round() * step;
            let (s, c) = angle.sin_cos();
            (start.0 + len * c, start.1 + len * s)
        }
        _ => end,
    }
}

/// Callback used by overlay & pin windows to translate OCR text.
pub type TranslateTextFn = Arc<dyn Fn(&str) -> anyhow::Result<String> + Send + Sync>;

/// Streaming callback emitting incremental delta tokens or progressive block patches.
pub type TranslateStreamFn =
    Arc<dyn Fn(&str, &mut dyn FnMut(&str)) -> anyhow::Result<String> + Send + Sync>;

/// Outcome returned when the fullscreen snip overlay exits.
#[derive(Debug, Clone)]
pub enum SnipAction {
    CopyImage {
        image: CapturedImage,
        screen_rect: Rect,
    },
    PinImage {
        image: CapturedImage,
        screen_rect: Rect,
        ocr_result: Option<OcrResult>,
    },
    SaveImage {
        image: CapturedImage,
        screen_rect: Rect,
    },
    StartScroll {
        screen_rect: Rect,
    },
    StartRecord {
        screen_rect: Rect,
    },
    CopyText(String),
    CopyColor(String),
    Cancelled,
}

/// Display & clipboard format used by the live pixel magnifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorFormat {
    #[default]
    Hex,
    Rgb,
    Hsl,
}

impl ColorFormat {
    pub fn next(self) -> Self {
        match self {
            Self::Hex => Self::Rgb,
            Self::Rgb => Self::Hsl,
            Self::Hsl => Self::Hex,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Hex => "HEX",
            Self::Rgb => "RGB",
            Self::Hsl => "HSL",
        }
    }
}

/// Interactive handle on an active selection box.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeHandle {
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
    Move,
}

pub const ALL_CORNER_AND_EDGE_HANDLES: [ResizeHandle; 8] = [
    ResizeHandle::TopLeft,
    ResizeHandle::Top,
    ResizeHandle::TopRight,
    ResizeHandle::Right,
    ResizeHandle::BottomRight,
    ResizeHandle::Bottom,
    ResizeHandle::BottomLeft,
    ResizeHandle::Left,
];

/// Normalizes a reversed or clamped drag gesture into a valid `Rect` inside `[0, bounds_w) x [0, bounds_h)`.
pub fn normalize_drag_rect(
    start: (f32, f32),
    end: (f32, f32),
    bounds_w: f32,
    bounds_h: f32,
) -> Option<Rect> {
    if bounds_w <= 0.0 || bounds_h <= 0.0 {
        return None;
    }
    let x0 = start.0.min(end.0).clamp(0.0, bounds_w);
    let y0 = start.1.min(end.1).clamp(0.0, bounds_h);
    let x1 = start.0.max(end.0).clamp(0.0, bounds_w);
    let y1 = start.1.max(end.1).clamp(0.0, bounds_h);

    let ix0 = x0.floor() as i32;
    let iy0 = y0.floor() as i32;
    let ix1 = x1.ceil() as i32;
    let iy1 = y1.ceil() as i32;

    let rect = Rect::new(ix0, iy0, ix1 - ix0, iy1 - iy0);
    (rect.width >= 2 && rect.height >= 2).then_some(rect)
}

/// Returns which resize/move handle of `rect` contains `pt` (in image-local pixels).
pub fn hit_test_resize_handle(rect: Rect, pt: (f32, f32), margin: f32) -> Option<ResizeHandle> {
    if !rect.is_valid() {
        return None;
    }
    let l = rect.x as f32;
    let t = rect.y as f32;
    let r = rect.right() as f32;
    let b = rect.bottom() as f32;
    let cx = (l + r) * 0.5;
    let cy = (t + b) * 0.5;

    let near = |ax: f32, ay: f32| (pt.0 - ax).abs() <= margin && (pt.1 - ay).abs() <= margin;

    if near(l, t) {
        return Some(ResizeHandle::TopLeft);
    }
    if near(r, t) {
        return Some(ResizeHandle::TopRight);
    }
    if near(r, b) {
        return Some(ResizeHandle::BottomRight);
    }
    if near(l, b) {
        return Some(ResizeHandle::BottomLeft);
    }
    if near(cx, t) {
        return Some(ResizeHandle::Top);
    }
    if near(r, cy) {
        return Some(ResizeHandle::Right);
    }
    if near(cx, b) {
        return Some(ResizeHandle::Bottom);
    }
    if near(l, cy) {
        return Some(ResizeHandle::Left);
    }

    let near_left = (pt.0 - l).abs() <= margin && pt.1 >= t - margin && pt.1 <= b + margin;
    let near_right = (pt.0 - r).abs() <= margin && pt.1 >= t - margin && pt.1 <= b + margin;
    let near_top = (pt.1 - t).abs() <= margin && pt.0 >= l - margin && pt.0 <= r + margin;
    let near_bottom = (pt.1 - b).abs() <= margin && pt.0 >= l - margin && pt.0 <= r + margin;

    if near_top {
        return Some(ResizeHandle::Top);
    }
    if near_bottom {
        return Some(ResizeHandle::Bottom);
    }
    if near_left {
        return Some(ResizeHandle::Left);
    }
    if near_right {
        return Some(ResizeHandle::Right);
    }

    if pt.0 >= l && pt.0 <= r && pt.1 >= t && pt.1 <= b {
        return Some(ResizeHandle::Move);
    }
    None
}

/// Applies a pixel delta to `rect` for the active `ResizeHandle`, clamped inside `[0, bounds_w] x [0, bounds_h]`.
pub fn apply_resize_handle(
    rect: Rect,
    handle: ResizeHandle,
    delta: (f32, f32),
    bounds_w: f32,
    bounds_h: f32,
) -> Rect {
    let max_w = bounds_w.max(2.0) as i32;
    let max_h = bounds_h.max(2.0) as i32;
    let dx = delta.0.round() as i32;
    let dy = delta.1.round() as i32;
    let min_size = 4;

    if handle == ResizeHandle::Move {
        let new_x = (rect.x + dx).clamp(0, (max_w - rect.width).max(0));
        let new_y = (rect.y + dy).clamp(0, (max_h - rect.height).max(0));
        return Rect::new(new_x, new_y, rect.width, rect.height);
    }

    let mut l = rect.x;
    let mut t = rect.y;
    let mut r = rect.right();
    let mut b = rect.bottom();

    match handle {
        ResizeHandle::TopLeft => {
            l = (l + dx).clamp(0, r - min_size);
            t = (t + dy).clamp(0, b - min_size);
        }
        ResizeHandle::Top => {
            t = (t + dy).clamp(0, b - min_size);
        }
        ResizeHandle::TopRight => {
            r = (r + dx).clamp(l + min_size, max_w);
            t = (t + dy).clamp(0, b - min_size);
        }
        ResizeHandle::Right => {
            r = (r + dx).clamp(l + min_size, max_w);
        }
        ResizeHandle::BottomRight => {
            r = (r + dx).clamp(l + min_size, max_w);
            b = (b + dy).clamp(t + min_size, max_h);
        }
        ResizeHandle::Bottom => {
            b = (b + dy).clamp(t + min_size, max_h);
        }
        ResizeHandle::BottomLeft => {
            l = (l + dx).clamp(0, r - min_size);
            b = (b + dy).clamp(t + min_size, max_h);
        }
        ResizeHandle::Left => {
            l = (l + dx).clamp(0, r - min_size);
        }
        ResizeHandle::Move => {}
    }

    Rect::new(l, t, r - l, b - t)
}

/// Computes the `(x, y)` anchor for the floating toolbar (in logical UI coordinates).
/// Places below `sel`, flips above if near bottom edge, and clamps inside viewport.
pub fn toolbar_position(
    sel: Rect,
    viewport_w: f32,
    viewport_h: f32,
    toolbar_w: f32,
    toolbar_h: f32,
) -> (f32, f32) {
    let gap = 8.0_f32;
    let max_x = (viewport_w - toolbar_w - gap).max(gap);
    let desired_x = (sel.right() as f32 - toolbar_w).max(sel.x as f32);
    let x = desired_x.clamp(gap, max_x);

    let below_y = sel.bottom() as f32 + gap;
    let y = if below_y + toolbar_h <= viewport_h - gap {
        below_y
    } else {
        let above_y = sel.y as f32 - toolbar_h - gap;
        if above_y >= gap {
            above_y
        } else {
            (sel.bottom() as f32 - toolbar_h - gap)
                .clamp(gap, (viewport_h - toolbar_h - gap).max(gap))
        }
    };

    (x, y)
}

/// Reads the BGRA pixel at `(x, y)` and formats it as uppercase `#RRGGBB`.
pub fn pixel_hex_at(image: &CapturedImage, x: u32, y: u32) -> Option<String> {
    if x >= image.width || y >= image.height {
        return None;
    }
    let idx = ((y as usize) * (image.width as usize) + (x as usize)) * 4;
    let px = image.bgra.get(idx..idx + 4)?;
    Some(format!("#{:02X}{:02X}{:02X}", px[2], px[1], px[0]))
}

/// Reads the BGRA pixel at `(x, y)` and formats it according to `fmt`.
pub fn format_pixel_color(
    image: &CapturedImage,
    x: u32,
    y: u32,
    fmt: ColorFormat,
) -> Option<String> {
    if x >= image.width || y >= image.height {
        return None;
    }
    let idx = ((y as usize) * (image.width as usize) + (x as usize)) * 4;
    let px = image.bgra.get(idx..idx + 4)?;
    let (r, g, b) = (px[2], px[1], px[0]);
    Some(match fmt {
        ColorFormat::Hex => format!("#{:02X}{:02X}{:02X}", r, g, b),
        ColorFormat::Rgb => format!("rgb({r}, {g}, {b})"),
        ColorFormat::Hsl => {
            let rf = r as f32 / 255.0;
            let gf = g as f32 / 255.0;
            let bf = b as f32 / 255.0;
            let max = rf.max(gf).max(bf);
            let min = rf.min(gf).min(bf);
            let l = (max + min) * 0.5;
            let d = max - min;
            let (h, s) = if d <= 1e-6 {
                (0.0, 0.0)
            } else {
                let s = d / (1.0 - (2.0 * l - 1.0).abs()).max(1e-6);
                let mut h = if (max - rf).abs() < 1e-6 {
                    ((gf - bf) / d) + if gf < bf { 6.0 } else { 0.0 }
                } else if (max - gf).abs() < 1e-6 {
                    ((bf - rf) / d) + 2.0
                } else {
                    ((rf - gf) / d) + 4.0
                };
                h *= 60.0;
                (h, s)
            };
            format!(
                "hsl({:.0}, {:.0}%, {:.0}%)",
                h.round(),
                (s * 100.0).round(),
                (l * 100.0).round()
            )
        }
    })
}

/// Returns indices of `OcrLine`s (in crop-local pixel coordinates) that intersect `selection_local`.
pub fn select_ocr_lines_in_rect(lines: &[OcrLine], selection_local: Rect) -> Vec<usize> {
    if !selection_local.is_valid() {
        return Vec::new();
    }
    let sl = selection_local.x as f32;
    let st = selection_local.y as f32;
    let sr = selection_local.right() as f32;
    let sb = selection_local.bottom() as f32;

    lines
        .iter()
        .enumerate()
        .filter_map(|(idx, line)| {
            let ll = line.rect.x;
            let lt = line.rect.y;
            let lr = line.rect.x + line.rect.width;
            let lb = line.rect.y + line.rect.height;
            let overlaps = lr > sl && ll < sr && lb > st && lt < sb;
            overlaps.then_some(idx)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocr::OcrRect;

    #[test]
    fn selection_rect_normalizes_reversed_drag_and_clamps() {
        let rect = normalize_drag_rect((500.0, 400.0), (-20.0, 120.0), 1920.0, 1080.0).unwrap();
        assert_eq!(rect, Rect::new(0, 120, 500, 280));
        assert!(normalize_drag_rect((10.0, 10.0), (10.5, 10.5), 100.0, 100.0).is_none());
    }

    #[test]
    fn toolbar_anchor_flips_above_when_near_bottom_edge() {
        let sel = Rect::new(800, 980, 300, 80);
        let (x, y) = toolbar_position(sel, 1920.0, 1080.0, 320.0, 36.0);
        assert!(x >= 8.0 && x + 320.0 <= 1912.0);
        assert!(y < sel.y as f32);
    }

    #[test]
    fn pixel_hex_color_reads_bgra_as_rgb_hex() {
        let mut img = CapturedImage::new_filled(4, 4, [0, 0, 0, 255]).unwrap();
        // Pixel (2, 1): B=0x33, G=0x77, R=0xAB -> #AB7733
        let idx = (4 + 2) * 4;
        img.bgra[idx..idx + 4].copy_from_slice(&[0x33, 0x77, 0xAB, 0xFF]);
        assert_eq!(pixel_hex_at(&img, 2, 1).as_deref(), Some("#AB7733"));
        assert_eq!(pixel_hex_at(&img, 4, 0), None);
    }

    #[test]
    fn ocr_hit_test_selects_intersecting_lines() {
        let lines = vec![
            OcrLine {
                text: "Line 1".into(),
                rect: OcrRect {
                    x: 10.0,
                    y: 10.0,
                    width: 100.0,
                    height: 20.0,
                },
                words: Vec::new(),
            },
            OcrLine {
                text: "Line 2".into(),
                rect: OcrRect {
                    x: 10.0,
                    y: 50.0,
                    width: 100.0,
                    height: 20.0,
                },
                words: Vec::new(),
            },
        ];
        let hit = select_ocr_lines_in_rect(&lines, Rect::new(20, 45, 50, 20));
        assert_eq!(hit, vec![1]);
    }

    #[test]
    fn shift_constraints_snap_square_and_45deg_arrow() {
        let sq = constrain_drag_end(AnnotationTool::Rectangle, (10.0, 20.0), (50.0, 35.0), true);
        assert_eq!(sq, (50.0, 60.0));

        let arr = constrain_drag_end(AnnotationTool::Arrow, (0.0, 0.0), (100.0, 10.0), true);
        assert!((arr.1).abs() < 1.0);
        assert!(arr.0 > 99.0);

        let diag = constrain_drag_end(AnnotationTool::Arrow, (0.0, 0.0), (100.0, 90.0), true);
        assert!((diag.0 - diag.1).abs() < 1.0);
    }
}
