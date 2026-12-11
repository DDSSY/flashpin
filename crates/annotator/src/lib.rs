pub mod beautify;
pub mod render;
pub mod watermark;

use capture::Rect;

pub use beautify::{beautify_image, BeautifyOptions, BeautifyPreset, WindowFrameStyle};
pub use render::{apply_rounded_corners, render_annotations, render_pixel_effects_only};
pub use watermark::{
    apply_watermark, expand_watermark_tokens, expand_watermark_tokens_now, WatermarkMode,
    WatermarkOptions,
};

/// Chaikin's corner-cutting polyline smoothing (preserving exact start & end points)
/// so freehand/highlighter mouse strokes look fluid.
pub fn smooth_polyline(points: &[(f32, f32)], passes: usize) -> Vec<(f32, f32)> {
    if points.len() <= 2 || passes == 0 {
        return points.to_vec();
    }
    let mut cur = points.to_vec();
    for _ in 0..passes.min(4) {
        if cur.len() <= 2 {
            break;
        }
        let mut next = Vec::with_capacity(cur.len() * 2);
        next.push(cur[0]);
        for pair in cur.windows(2) {
            let p0 = pair[0];
            let p1 = pair[1];
            next.push((0.75 * p0.0 + 0.25 * p1.0, 0.75 * p0.1 + 0.25 * p1.1));
            next.push((0.25 * p0.0 + 0.75 * p1.0, 0.25 * p0.1 + 0.75 * p1.1));
        }
        if let Some(&last) = cur.last() {
            next.push(last);
        }
        cur = next;
    }
    cur
}

/// Interactive annotation tools supported inside the snip overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnnotationTool {
    Select,
    Rectangle,
    Ellipse,
    Arrow,
    Freehand,
    Highlighter,
    Mosaic,
    Blur,
    Spotlight,
    Loupe,
    Text,
    StepNumber,
    Eraser,
}

impl AnnotationTool {
    /// Human-readable Chinese label shown in tooltips.
    pub fn label(self) -> &'static str {
        match self {
            Self::Select => "选择/编辑标注",
            Self::Rectangle => "矩形",
            Self::Ellipse => "椭圆",
            Self::Arrow => "箭头",
            Self::Freehand => "画笔",
            Self::Highlighter => "荧光笔",
            Self::Mosaic => "马赛克",
            Self::Blur => "高斯模糊",
            Self::Spotlight => "聚光灯",
            Self::Loupe => "放大镜",
            Self::Text => "文字",
            Self::StepNumber => "序号",
            Self::Eraser => "橡皮擦",
        }
    }
}

/// Interactive resize/endpoint handle for selected vector annotations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnnotationHandle {
    RectTopLeft,
    RectTopRight,
    RectBottomLeft,
    RectBottomRight,
    ArrowStart,
    ArrowEnd,
    LoupeSource,
    LoupeTarget,
    LoupeRadius,
}

/// RGBA color representation used for vector/step/text annotations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RgbaColor {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl RgbaColor {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Standard 6-color toolbar palette: Red, Orange, Yellow, Green, Cyan, White.
    pub const PALETTE: [Self; 6] = [
        Self::new(0xEF, 0x44, 0x44, 0xFF),
        Self::new(0xF9, 0x73, 0x16, 0xFF),
        Self::new(0xEA, 0xB3, 0x08, 0xFF),
        Self::new(0x22, 0xC5, 0x5E, 0xFF),
        Self::new(0x0E, 0xA5, 0xE9, 0xFF),
        Self::new(0xFF, 0xFF, 0xFF, 0xFF),
    ];
}

/// Annotation shape geometry in **crop-local physical pixels**
/// (origin `(0, 0)` is top-left of the selected snip region).
#[derive(Debug, Clone, PartialEq)]
pub enum AnnotationShape {
    Rectangle {
        rect: Rect,
        filled: bool,
    },
    Ellipse {
        rect: Rect,
        filled: bool,
    },
    Arrow {
        start: (f32, f32),
        end: (f32, f32),
    },
    Freehand {
        points: Vec<(f32, f32)>,
    },
    Highlighter {
        points: Vec<(f32, f32)>,
    },
    Mosaic {
        rect: Rect,
        block_size: u32,
    },
    Blur {
        rect: Rect,
        radius: u32,
    },
    Spotlight {
        rect: Rect,
        dim_alpha: u8,
    },
    Loupe {
        source: (f32, f32),
        target: (f32, f32),
        radius: f32,
        zoom: f32,
    },
    Text {
        pos: (f32, f32),
        content: String,
        font_size: f32,
    },
    StepNumber {
        center: (f32, f32),
        number: u32,
        radius: f32,
    },
}

/// Styled annotation primitive stored in the undo/redo stack.
#[derive(Debug, Clone, PartialEq)]
pub struct AnnotationItem {
    pub color: RgbaColor,
    pub stroke_px: f32,
    pub dashed: bool,
    pub shadow: bool,
    pub shape: AnnotationShape,
}

impl AnnotationItem {
    /// Creates an annotation item with solid stroke and no drop shadow.
    pub fn new(color: RgbaColor, stroke_px: f32, shape: AnnotationShape) -> Self {
        Self {
            color,
            stroke_px,
            dashed: false,
            shadow: false,
            shape,
        }
    }

    /// Returns `(min_x, min_y, max_x, max_y)` in crop-local physical pixels.
    pub fn bounding_rect(&self) -> (f32, f32, f32, f32) {
        match &self.shape {
            AnnotationShape::Rectangle { rect, .. }
            | AnnotationShape::Ellipse { rect, .. }
            | AnnotationShape::Mosaic { rect, .. }
            | AnnotationShape::Blur { rect, .. }
            | AnnotationShape::Spotlight { rect, .. } => (
                rect.x as f32,
                rect.y as f32,
                rect.right() as f32,
                rect.bottom() as f32,
            ),
            AnnotationShape::Arrow { start, end } => {
                let pad = (self.stroke_px * 2.5).max(8.0);
                (
                    start.0.min(end.0) - pad,
                    start.1.min(end.1) - pad,
                    start.0.max(end.0) + pad,
                    start.1.max(end.1) + pad,
                )
            }
            AnnotationShape::Freehand { points } | AnnotationShape::Highlighter { points } => {
                if points.is_empty() {
                    return (0.0, 0.0, 0.0, 0.0);
                }
                let pad = match &self.shape {
                    AnnotationShape::Highlighter { .. } => (self.stroke_px * 2.4).max(7.0),
                    _ => self.stroke_px.max(2.0),
                };
                let mut x0 = f32::INFINITY;
                let mut y0 = f32::INFINITY;
                let mut x1 = f32::NEG_INFINITY;
                let mut y1 = f32::NEG_INFINITY;
                for &(x, y) in points {
                    x0 = x0.min(x);
                    y0 = y0.min(y);
                    x1 = x1.max(x);
                    y1 = y1.max(y);
                }
                (x0 - pad, y0 - pad, x1 + pad, y1 + pad)
            }
            AnnotationShape::Text {
                pos,
                content,
                font_size,
            } => {
                let fs = font_size.max(12.0);
                let est_w: f32 = content
                    .chars()
                    .map(|c| if c.is_ascii() { fs * 0.58 } else { fs })
                    .sum::<f32>()
                    .max(fs * 2.0);
                let est_h = fs * 1.35;
                (pos.0, pos.1, pos.0 + est_w, pos.1 + est_h)
            }
            AnnotationShape::StepNumber { center, radius, .. } => (
                center.0 - radius,
                center.1 - radius,
                center.0 + radius,
                center.1 + radius,
            ),
            AnnotationShape::Loupe {
                source,
                target,
                radius,
                zoom,
            } => {
                let r = radius.clamp(32.0, 180.0);
                let sr = (r / zoom.clamp(1.5, 5.0)).clamp(10.0, r * 0.7);
                (
                    (target.0 - r).min(source.0 - sr),
                    (target.1 - r).min(source.1 - sr),
                    (target.0 + r).max(source.0 + sr),
                    (target.1 + r).max(source.1 + sr),
                )
            }
        }
    }

    /// Returns `true` if `pt` hits this annotation within `tolerance` pixels.
    pub fn hit_test(&self, pt: (f32, f32), tolerance: f32) -> bool {
        let tol = tolerance.max(4.0);
        match &self.shape {
            AnnotationShape::Rectangle { rect, filled } => {
                let l = rect.x as f32;
                let t = rect.y as f32;
                let r = rect.right() as f32;
                let b = rect.bottom() as f32;
                if *filled {
                    return pt.0 >= l - tol
                        && pt.0 <= r + tol
                        && pt.1 >= t - tol
                        && pt.1 <= b + tol;
                }
                if pt.0 < l - tol || pt.0 > r + tol || pt.1 < t - tol || pt.1 > b + tol {
                    return false;
                }
                let band = (self.stroke_px * 0.5 + tol).max(6.0);
                (pt.0 - l).abs() <= band
                    || (pt.0 - r).abs() <= band
                    || (pt.1 - t).abs() <= band
                    || (pt.1 - b).abs() <= band
            }
            AnnotationShape::Ellipse { rect, filled } => {
                let l = rect.x as f32;
                let t = rect.y as f32;
                let r = rect.right() as f32;
                let b = rect.bottom() as f32;
                if *filled {
                    return pt.0 >= l - tol
                        && pt.0 <= r + tol
                        && pt.1 >= t - tol
                        && pt.1 <= b + tol;
                }
                if pt.0 < l - tol || pt.0 > r + tol || pt.1 < t - tol || pt.1 > b + tol {
                    return false;
                }
                let band = (self.stroke_px * 0.5 + tol).max(6.0);
                (pt.0 - l).abs() <= band
                    || (pt.0 - r).abs() <= band
                    || (pt.1 - t).abs() <= band
                    || (pt.1 - b).abs() <= band
            }
            AnnotationShape::Mosaic { rect, .. }
            | AnnotationShape::Blur { rect, .. }
            | AnnotationShape::Spotlight { rect, .. } => {
                pt.0 >= rect.x as f32 - tol
                    && pt.0 <= rect.right() as f32 + tol
                    && pt.1 >= rect.y as f32 - tol
                    && pt.1 <= rect.bottom() as f32 + tol
            }
            AnnotationShape::Arrow { start, end } => {
                dist_to_segment(pt, *start, *end) <= (self.stroke_px + tol).max(8.0)
            }
            AnnotationShape::Freehand { points } => {
                hit_polyline(pt, points, (self.stroke_px * 0.5 + tol).max(7.0))
            }
            AnnotationShape::Highlighter { points } => {
                hit_polyline(pt, points, (self.stroke_px * 2.4 + tol).max(10.0))
            }
            AnnotationShape::Text { .. } => {
                let (x0, y0, x1, y1) = self.bounding_rect();
                pt.0 >= x0 - tol && pt.0 <= x1 + tol && pt.1 >= y0 - tol && pt.1 <= y1 + tol
            }
            AnnotationShape::StepNumber { center, radius, .. } => {
                let dx = pt.0 - center.0;
                let dy = pt.1 - center.1;
                (dx * dx + dy * dy).sqrt() <= *radius + tol
            }
            AnnotationShape::Loupe {
                source,
                target,
                radius,
                zoom,
            } => {
                let r = radius.clamp(32.0, 180.0);
                let sr = (r / zoom.clamp(1.5, 5.0)).clamp(10.0, r * 0.7);
                let dt = ((pt.0 - target.0).powi(2) + (pt.1 - target.1).powi(2)).sqrt();
                let ds = ((pt.0 - source.0).powi(2) + (pt.1 - source.1).powi(2)).sqrt();
                dt <= r + tol
                    || ds <= sr + tol
                    || dist_to_segment(pt, *source, *target) <= tol + 4.0
            }
        }
    }

    /// Translates this annotation by `(dx, dy)` crop-local pixels.
    pub fn translate(&mut self, dx: f32, dy: f32) {
        let idx = dx.round() as i32;
        let idy = dy.round() as i32;
        match &mut self.shape {
            AnnotationShape::Rectangle { rect, .. }
            | AnnotationShape::Ellipse { rect, .. }
            | AnnotationShape::Mosaic { rect, .. }
            | AnnotationShape::Blur { rect, .. }
            | AnnotationShape::Spotlight { rect, .. } => {
                rect.x += idx;
                rect.y += idy;
            }
            AnnotationShape::Arrow { start, end } => {
                start.0 += dx;
                start.1 += dy;
                end.0 += dx;
                end.1 += dy;
            }
            AnnotationShape::Freehand { points } | AnnotationShape::Highlighter { points } => {
                for p in points {
                    p.0 += dx;
                    p.1 += dy;
                }
            }
            AnnotationShape::Text { pos, .. } => {
                pos.0 += dx;
                pos.1 += dy;
            }
            AnnotationShape::StepNumber { center, .. } => {
                center.0 += dx;
                center.1 += dy;
            }
            AnnotationShape::Loupe { source, target, .. } => {
                source.0 += dx;
                source.1 += dy;
                target.0 += dx;
                target.1 += dy;
            }
        }
    }

    /// Returns editable control-point positions for this annotation in crop-local pixels.
    pub fn handles(&self) -> Vec<(AnnotationHandle, (f32, f32))> {
        match &self.shape {
            AnnotationShape::Rectangle { rect, .. }
            | AnnotationShape::Ellipse { rect, .. }
            | AnnotationShape::Mosaic { rect, .. }
            | AnnotationShape::Blur { rect, .. }
            | AnnotationShape::Spotlight { rect, .. } => vec![
                (
                    AnnotationHandle::RectTopLeft,
                    (rect.x as f32, rect.y as f32),
                ),
                (
                    AnnotationHandle::RectTopRight,
                    (rect.right() as f32, rect.y as f32),
                ),
                (
                    AnnotationHandle::RectBottomLeft,
                    (rect.x as f32, rect.bottom() as f32),
                ),
                (
                    AnnotationHandle::RectBottomRight,
                    (rect.right() as f32, rect.bottom() as f32),
                ),
            ],
            AnnotationShape::Arrow { start, end } => vec![
                (AnnotationHandle::ArrowStart, *start),
                (AnnotationHandle::ArrowEnd, *end),
            ],
            AnnotationShape::Loupe {
                source,
                target,
                radius,
                ..
            } => vec![
                (AnnotationHandle::LoupeSource, *source),
                (AnnotationHandle::LoupeTarget, *target),
                (
                    AnnotationHandle::LoupeRadius,
                    (target.0 + radius.clamp(32.0, 180.0), target.1),
                ),
            ],
            _ => Vec::new(),
        }
    }

    /// Hit-tests editable resize/endpoint handles on this annotation.
    pub fn hit_test_handle(&self, pt: (f32, f32), tolerance: f32) -> Option<AnnotationHandle> {
        let tol = tolerance.max(6.0);
        self.handles().into_iter().find_map(|(h, pos)| {
            let dx = pt.0 - pos.0;
            let dy = pt.1 - pos.1;
            ((dx * dx + dy * dy).sqrt() <= tol).then_some(h)
        })
    }

    /// Mutates this annotation's geometry by dragging `handle` to crop-local `pt`.
    pub fn apply_handle_drag(&mut self, handle: AnnotationHandle, pt: (f32, f32)) {
        match &mut self.shape {
            AnnotationShape::Rectangle { rect, .. }
            | AnnotationShape::Ellipse { rect, .. }
            | AnnotationShape::Mosaic { rect, .. }
            | AnnotationShape::Blur { rect, .. }
            | AnnotationShape::Spotlight { rect, .. } => {
                let px = pt.0.round() as i32;
                let py = pt.1.round() as i32;
                let mut l = rect.x;
                let mut t = rect.y;
                let mut r = rect.right();
                let mut b = rect.bottom();
                match handle {
                    AnnotationHandle::RectTopLeft => {
                        l = px.min(r - 4);
                        t = py.min(b - 4);
                    }
                    AnnotationHandle::RectTopRight => {
                        r = px.max(l + 4);
                        t = py.min(b - 4);
                    }
                    AnnotationHandle::RectBottomLeft => {
                        l = px.min(r - 4);
                        b = py.max(t + 4);
                    }
                    AnnotationHandle::RectBottomRight => {
                        r = px.max(l + 4);
                        b = py.max(t + 4);
                    }
                    _ => {}
                }
                *rect = Rect::new(l, t, (r - l).max(4), (b - t).max(4));
            }
            AnnotationShape::Arrow { start, end } => match handle {
                AnnotationHandle::ArrowStart => *start = pt,
                AnnotationHandle::ArrowEnd => *end = pt,
                _ => {}
            },
            AnnotationShape::Loupe {
                source,
                target,
                radius,
                ..
            } => match handle {
                AnnotationHandle::LoupeSource => *source = pt,
                AnnotationHandle::LoupeTarget => *target = pt,
                AnnotationHandle::LoupeRadius => {
                    let d = ((pt.0 - target.0).powi(2) + (pt.1 - target.1).powi(2)).sqrt();
                    *radius = d.clamp(32.0, 180.0);
                }
                _ => {}
            },
            _ => {}
        }
    }
}

fn dist_to_segment(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let abx = b.0 - a.0;
    let aby = b.1 - a.1;
    let len2 = abx * abx + aby * aby;
    if len2 <= 1e-6 {
        return ((p.0 - a.0).powi(2) + (p.1 - a.1).powi(2)).sqrt();
    }
    let t = (((p.0 - a.0) * abx + (p.1 - a.1) * aby) / len2).clamp(0.0, 1.0);
    let cx = a.0 + abx * t;
    let cy = a.1 + aby * t;
    ((p.0 - cx).powi(2) + (p.1 - cy).powi(2)).sqrt()
}

fn hit_polyline(pt: (f32, f32), points: &[(f32, f32)], max_dist: f32) -> bool {
    if points.is_empty() {
        return false;
    }
    if points.len() == 1 {
        return dist_to_segment(pt, points[0], points[0]) <= max_dist;
    }
    points
        .windows(2)
        .any(|pair| dist_to_segment(pt, pair[0], pair[1]) <= max_dist)
}

const MAX_UNDO_SNAPSHOTS: usize = 64;

/// Snapshot-backed undo/redo stack for crop-local annotations.
#[derive(Debug, Default, Clone)]
pub struct AnnotationStack {
    items: Vec<AnnotationItem>,
    undo_snapshots: Vec<Vec<AnnotationItem>>,
    redo_snapshots: Vec<Vec<AnnotationItem>>,
    revision: u64,
    custom_next_step: Option<u32>,
}

impl AnnotationStack {
    pub fn new() -> Self {
        Self::default()
    }

    fn record_undo(&mut self) {
        if self.undo_snapshots.len() >= MAX_UNDO_SNAPSHOTS {
            self.undo_snapshots.remove(0);
        }
        self.undo_snapshots.push(self.items.clone());
        self.redo_snapshots.clear();
    }

    /// Monotonically incremented whenever items are added, removed, moved, or recolored.
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Pushes a new annotation and clears any previously undone items.
    pub fn push(&mut self, item: AnnotationItem) {
        self.record_undo();
        if matches!(item.shape, AnnotationShape::StepNumber { .. }) {
            if let Some(next) = &mut self.custom_next_step {
                *next = next.saturating_add(1);
            }
        }
        self.items.push(item);
        self.revision = self.revision.wrapping_add(1);
    }

    /// Saves a snapshot right before a live interactive drag mutation begins.
    pub fn snapshot_before_drag(&mut self) {
        self.record_undo();
    }

    /// Translates an annotation live during drag (call `snapshot_before_drag` once before starting).
    pub fn translate_live(&mut self, index: usize, dx: f32, dy: f32) -> bool {
        let Some(item) = self.items.get_mut(index) else {
            return false;
        };
        item.translate(dx, dy);
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// Updates a resize/endpoint handle live during drag (call `snapshot_before_drag` once before starting).
    pub fn apply_handle_live(
        &mut self,
        index: usize,
        handle: AnnotationHandle,
        pt: (f32, f32),
    ) -> bool {
        let Some(item) = self.items.get_mut(index) else {
            return false;
        };
        item.apply_handle_drag(handle, pt);
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// Updates the string content of a `Text` annotation at `index`, pushing an undo snapshot.
    pub fn update_text(&mut self, index: usize, content: String) -> bool {
        let Some(item) = self.items.get(index) else {
            return false;
        };
        if let AnnotationShape::Text { content: old, .. } = &item.shape {
            if *old == content {
                return false;
            }
        } else {
            return false;
        }
        self.record_undo();
        if let Some(AnnotationItem {
            shape: AnnotationShape::Text {
                content: target, ..
            },
            ..
        }) = self.items.get_mut(index)
        {
            *target = content;
        }
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// Updates the font size of a `Text` annotation at `index`, pushing an undo snapshot.
    pub fn update_text_font_size(&mut self, index: usize, font_size: f32) -> bool {
        let clamped = font_size.clamp(10.0, 96.0);
        let Some(item) = self.items.get(index) else {
            return false;
        };
        if let AnnotationShape::Text { font_size: old, .. } = &item.shape {
            if (*old - clamped).abs() < 0.2 {
                return false;
            }
        } else {
            return false;
        }
        self.record_undo();
        if let Some(AnnotationItem {
            shape: AnnotationShape::Text {
                font_size: target, ..
            },
            ..
        }) = self.items.get_mut(index)
        {
            *target = clamped;
        }
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// Deletes the annotation at `index`, pushing an undo snapshot.
    pub fn remove_at(&mut self, index: usize) -> bool {
        if index >= self.items.len() {
            return false;
        }
        self.record_undo();
        self.items.remove(index);
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// Changes the color of the annotation at `index`, pushing an undo snapshot.
    pub fn set_color(&mut self, index: usize, color: RgbaColor) -> bool {
        let Some(existing) = self.items.get(index) else {
            return false;
        };
        if existing.color == color {
            return false;
        }
        self.record_undo();
        if let Some(item) = self.items.get_mut(index) {
            item.color = color;
        }
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// Hit-tests annotations from topmost to bottommost.
    pub fn hit_test(&self, pt: (f32, f32), tolerance: f32) -> Option<usize> {
        self.items
            .iter()
            .enumerate()
            .rev()
            .find_map(|(idx, item)| item.hit_test(pt, tolerance).then_some(idx))
    }

    /// Returns `true` if any active annotation alters background pixels (`Mosaic`, `Blur`, or `Loupe`).
    pub fn has_pixel_effects(&self) -> bool {
        self.items.iter().any(|item| {
            matches!(
                item.shape,
                AnnotationShape::Mosaic { .. }
                    | AnnotationShape::Blur { .. }
                    | AnnotationShape::Loupe { .. }
            )
        })
    }

    /// Undoes the most recent action, returning `true` if state changed.
    pub fn undo(&mut self) -> bool {
        if let Some(prev) = self.undo_snapshots.pop() {
            self.redo_snapshots.push(self.items.clone());
            self.items = prev;
            self.revision = self.revision.wrapping_add(1);
            true
        } else {
            false
        }
    }

    /// Re-applies the most recently undone action, returning `true` if state changed.
    pub fn redo(&mut self) -> bool {
        if let Some(next) = self.redo_snapshots.pop() {
            self.undo_snapshots.push(self.items.clone());
            self.items = next;
            self.revision = self.revision.wrapping_add(1);
            true
        } else {
            false
        }
    }

    /// Removes all annotations and undo/redo history.
    pub fn clear(&mut self) {
        self.items.clear();
        self.undo_snapshots.clear();
        self.redo_snapshots.clear();
        self.custom_next_step = None;
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_snapshots.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_snapshots.is_empty()
    }

    pub fn items(&self) -> &[AnnotationItem] {
        &self.items
    }

    /// Sets the starting/next number used for upcoming `StepNumber` annotations (`>= 1`).
    pub fn set_next_step_number(&mut self, next: u32) {
        self.custom_next_step = Some(next.max(1));
    }

    /// Peeks the next 1-based step number for the upcoming `StepNumber` annotation.
    pub fn peek_next_step_number(&self) -> u32 {
        self.next_step_number()
    }

    /// Returns the 1-based step number for the next `StepNumber` annotation.
    pub fn next_step_number(&self) -> u32 {
        if let Some(next) = self.custom_next_step {
            return next.max(1);
        }
        let count = self
            .items
            .iter()
            .filter(|item| matches!(item.shape, AnnotationShape::StepNumber { .. }))
            .count();
        (count as u32) + 1
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use capture::CapturedImage;

    #[test]
    fn annotation_stack_undo_redo_and_step_numbering() {
        let mut stack = AnnotationStack::new();
        assert!(!stack.can_undo());
        assert!(!stack.can_redo());
        assert_eq!(stack.next_step_number(), 1);

        let rect_item = AnnotationItem::new(
            RgbaColor::PALETTE[0],
            3.0,
            AnnotationShape::Rectangle {
                rect: Rect::new(4, 4, 20, 20),
                filled: false,
            },
        );
        let step1 = AnnotationItem::new(
            RgbaColor::PALETTE[0],
            2.0,
            AnnotationShape::StepNumber {
                center: (10.0, 10.0),
                number: stack.next_step_number(),
                radius: 12.0,
            },
        );
        stack.push(rect_item);
        stack.push(step1);
        assert_eq!(stack.next_step_number(), 2);
        assert!(stack.can_undo());
        assert!(!stack.can_redo());

        assert!(stack.undo());
        assert_eq!(stack.next_step_number(), 1);
        assert!(stack.can_redo());

        assert!(stack.redo());
        assert_eq!(stack.next_step_number(), 2);

        // Pushing a new item clears the redo history.
        assert!(stack.undo());
        assert!(stack.can_redo());
        stack.push(AnnotationItem::new(
            RgbaColor::PALETTE[1],
            3.0,
            AnnotationShape::Arrow {
                start: (0.0, 0.0),
                end: (12.0, 12.0),
            },
        ));
        assert!(!stack.can_redo());
        assert_eq!(stack.items().len(), 2);
    }

    #[test]
    fn stack_hit_test_move_delete_and_undo_redo() {
        let mut stack = AnnotationStack::new();
        stack.push(AnnotationItem::new(
            RgbaColor::PALETTE[0],
            3.0,
            AnnotationShape::StepNumber {
                center: (30.0, 30.0),
                number: 1,
                radius: 14.0,
            },
        ));
        assert_eq!(stack.hit_test((32.0, 28.0), 4.0), Some(0));
        assert_eq!(stack.hit_test((80.0, 80.0), 4.0), None);

        stack.snapshot_before_drag();
        assert!(stack.translate_live(0, 20.0, 10.0));
        assert_eq!(stack.hit_test((50.0, 40.0), 4.0), Some(0));
        assert!(stack.undo());
        assert_eq!(stack.hit_test((30.0, 30.0), 4.0), Some(0));

        assert!(stack.remove_at(0));
        assert!(stack.is_empty());
        assert!(stack.undo());
        assert_eq!(stack.items().len(), 1);
    }

    #[test]
    fn mosaic_averages_color_blocks() {
        let mut img = CapturedImage::new_filled(8, 8, [0, 0, 0, 255]).unwrap();
        for y in 0..8u32 {
            for x in 0..8u32 {
                let px = match (x >= 4, y >= 4) {
                    (false, false) => [200, 0, 0, 255],
                    (true, false) => [0, 200, 0, 255],
                    (false, true) => [0, 0, 200, 255],
                    (true, true) => [200, 200, 200, 255],
                };
                let idx = ((y * 8 + x) * 4) as usize;
                img.bgra[idx..idx + 4].copy_from_slice(&px);
            }
        }

        let out = render_annotations(
            &img,
            &[AnnotationItem::new(
                RgbaColor::PALETTE[0],
                1.0,
                AnnotationShape::Mosaic {
                    rect: Rect::new(0, 0, 8, 8),
                    block_size: 8,
                },
            )],
        );

        for chunk in out.bgra.as_chunks::<4>().0 {
            assert_eq!(chunk, &[100, 100, 100, 255]);
        }
    }

    #[test]
    fn blur_smooths_sharp_step_edge() {
        let mut img = CapturedImage::new_filled(16, 16, [0, 0, 0, 255]).unwrap();
        for y in 0..16u32 {
            for x in 8..16u32 {
                let idx = ((y * 16 + x) * 4) as usize;
                img.bgra[idx..idx + 4].copy_from_slice(&[240, 240, 240, 255]);
            }
        }
        let out = render_annotations(
            &img,
            &[AnnotationItem::new(
                RgbaColor::PALETTE[0],
                1.0,
                AnnotationShape::Blur {
                    rect: Rect::new(0, 0, 16, 16),
                    radius: 3,
                },
            )],
        );
        // Boundary pixel (7, 8) was 0 and must become intermediate gray after blur.
        let boundary = ((8 * 16 + 7) * 4) as usize;
        assert!(out.bgra[boundary] > 20 && out.bgra[boundary] < 220);
    }

    #[test]
    fn highlighter_blends_without_opaque_overwrite() {
        let base = CapturedImage::new_filled(24, 24, [100, 100, 100, 255]).unwrap();
        let out = render_annotations(
            &base,
            &[AnnotationItem::new(
                RgbaColor::new(255, 220, 0, 255),
                3.0,
                AnnotationShape::Highlighter {
                    points: vec![(4.0, 12.0), (20.0, 12.0)],
                },
            )],
        );
        let idx = (12 * 24 + 12) * 4;
        // Translucent blend preserves underlying blue channel (> 40) while raising red/green.
        assert!(out.bgra[idx] > 40 && out.bgra[idx] < 100);
        assert!(out.bgra[idx + 2] > 130 && out.bgra[idx + 2] < 240);
    }

    #[test]
    fn text_annotation_renders_and_does_not_oob() {
        let base = CapturedImage::new_filled(120, 48, [16, 24, 40, 255]).unwrap();
        let out = render_annotations(
            &base,
            &[AnnotationItem::new(
                RgbaColor::new(255, 255, 255, 255),
                2.0,
                AnnotationShape::Text {
                    pos: (8.0, 6.0),
                    content: "测试 Text 123".to_string(),
                    font_size: 20.0,
                },
            )],
        );
        let changed = out
            .bgra
            .as_chunks::<4>()
            .0
            .iter()
            .zip(base.bgra.as_chunks::<4>().0.iter())
            .filter(|(a, b)| a != b)
            .count();
        assert!(
            changed > 25,
            "expected rendered GDI text pixels > 25, got {changed}"
        );
    }

    #[test]
    fn rectangle_arrow_ellipse_step_render_without_oob() {
        let base = CapturedImage::new_filled(64, 64, [0, 0, 0, 255]).unwrap();
        let red = RgbaColor::new(255, 0, 0, 255);
        let items = vec![
            AnnotationItem::new(
                red,
                2.0,
                AnnotationShape::Rectangle {
                    rect: Rect::new(-4, 4, 24, 20),
                    filled: false,
                },
            ),
            AnnotationItem::new(
                RgbaColor::new(0, 255, 0, 255),
                2.5,
                AnnotationShape::Ellipse {
                    rect: Rect::new(30, 6, 28, 18),
                    filled: false,
                },
            ),
            AnnotationItem::new(
                RgbaColor::new(0, 180, 255, 255),
                3.0,
                AnnotationShape::Arrow {
                    start: (6.0, 48.0),
                    end: (38.0, 48.0),
                },
            ),
            AnnotationItem::new(
                RgbaColor::PALETTE[5],
                2.0,
                AnnotationShape::Freehand {
                    points: vec![(8.0, 56.0), (20.0, 58.0), (50.0, 56.0)],
                },
            ),
            AnnotationItem::new(
                RgbaColor::PALETTE[4],
                2.0,
                AnnotationShape::StepNumber {
                    center: (52.0, 50.0),
                    number: 12,
                    radius: 14.0,
                },
            ),
        ];

        let rendered = render_annotations(&base, &items);
        assert_eq!(rendered.width, 64);
        assert_eq!(rendered.height, 64);

        let rect_idx = (4 * 64 + 5) * 4;
        assert_eq!(&rendered.bgra[rect_idx..rect_idx + 4], &[0, 0, 255, 255]);

        let step_idx = (42 * 64 + 52) * 4;
        assert!(
            rendered.bgra[step_idx] > 0
                || rendered.bgra[step_idx + 1] > 0
                || rendered.bgra[step_idx + 2] > 0
        );
    }

    #[test]
    fn handles_resize_and_update_text_with_undo() {
        let mut stack = AnnotationStack::new();
        stack.push(AnnotationItem::new(
            RgbaColor::PALETTE[0],
            2.0,
            AnnotationShape::Rectangle {
                rect: Rect::new(10, 10, 40, 30),
                filled: true,
            },
        ));
        stack.push(AnnotationItem::new(
            RgbaColor::PALETTE[4],
            2.0,
            AnnotationShape::Text {
                pos: (15.0, 15.0),
                content: "Old".into(),
                font_size: 16.0,
            },
        ));

        let h = stack.items()[0].hit_test_handle((50.0, 40.0), 6.0);
        assert_eq!(h, Some(AnnotationHandle::RectBottomRight));
        stack.snapshot_before_drag();
        assert!(stack.apply_handle_live(0, AnnotationHandle::RectBottomRight, (80.0, 70.0)));
        assert!(matches!(
            stack.items()[0].shape,
            AnnotationShape::Rectangle {
                rect: Rect {
                    x: 10,
                    y: 10,
                    width: 70,
                    height: 60
                },
                filled: true
            }
        ));

        assert!(stack.update_text(1, "New".into()));
        assert!(matches!(
            &stack.items()[1].shape,
            AnnotationShape::Text { content, .. } if content == "New"
        ));
        assert!(stack.undo());
        assert!(matches!(
            &stack.items()[1].shape,
            AnnotationShape::Text { content, .. } if content == "Old"
        ));
    }

    #[test]
    fn dashed_shadow_step_start_and_font_size_with_undo() {
        let mut stack = AnnotationStack::new();
        stack.set_next_step_number(5);
        assert_eq!(stack.peek_next_step_number(), 5);
        stack.push(AnnotationItem::new(
            RgbaColor::PALETTE[0],
            2.0,
            AnnotationShape::StepNumber {
                center: (20.0, 20.0),
                number: stack.next_step_number(),
                radius: 12.0,
            },
        ));
        assert_eq!(stack.peek_next_step_number(), 6);

        let mut dashed_rect = AnnotationItem::new(
            RgbaColor::PALETTE[0],
            3.0,
            AnnotationShape::Rectangle {
                rect: Rect::new(6, 6, 40, 28),
                filled: false,
            },
        );
        dashed_rect.dashed = true;
        dashed_rect.shadow = true;
        stack.push(dashed_rect);

        stack.push(AnnotationItem::new(
            RgbaColor::PALETTE[4],
            2.0,
            AnnotationShape::Text {
                pos: (10.0, 40.0),
                content: "FontTest".into(),
                font_size: 20.0,
            },
        ));
        assert!(stack.update_text_font_size(2, 32.0));
        assert!(matches!(
            stack.items()[2].shape,
            AnnotationShape::Text { font_size, .. } if (font_size - 32.0).abs() < 0.1
        ));
        assert!(stack.undo());
        assert!(matches!(
            stack.items()[2].shape,
            AnnotationShape::Text { font_size, .. } if (font_size - 20.0).abs() < 0.1
        ));

        let base = CapturedImage::new_filled(80, 80, [240, 240, 240, 255]).unwrap();
        let rendered = render_annotations(&base, stack.items());
        assert_eq!(rendered.width, 80);
        // Solid corner pixel at (6, 6) should be painted red; middle gap along top should preserve background somewhere.
        let corner = (6 * 80 + 6) * 4;
        assert_ne!(&rendered.bgra[corner..corner + 3], &[240, 240, 240]);
    }

    #[test]
    fn chaikin_smooth_spotlight_and_rounded_corners() {
        let raw = vec![(0.0, 0.0), (20.0, 0.0), (20.0, 20.0)];
        let smoothed = smooth_polyline(&raw, 2);
        assert_eq!(smoothed.first().copied(), Some((0.0, 0.0)));
        assert_eq!(smoothed.last().copied(), Some((20.0, 20.0)));
        assert!(smoothed.len() > raw.len());

        let base = CapturedImage::new_filled(40, 40, [200, 200, 200, 255]).unwrap();
        let items = vec![AnnotationItem::new(
            RgbaColor::PALETTE[0],
            2.0,
            AnnotationShape::Spotlight {
                rect: Rect::new(10, 10, 20, 20),
                dim_alpha: 140,
            },
        )];
        let spot = render_annotations(&base, &items);
        // Inside spotlight remains untouched bright pixel.
        let inner = (20 * 40 + 20) * 4;
        assert_eq!(spot.bgra[inner], 200);
        // Outside spotlight is dimmed.
        assert!(spot.bgra[0] < 120);

        let rounded = apply_rounded_corners(&base, 12);
        assert_eq!(rounded.bgra[3], 0);
        assert_eq!(rounded.bgra[(20 * 40 + 20) * 4 + 3], 255);
    }

    #[test]
    fn loupe_magnifies_source_pixels_into_target_lens_and_supports_handles() {
        let mut base = CapturedImage::new_filled(160, 160, [220, 220, 220, 255]).unwrap();
        // Paint a solid crimson patch around source (32, 32)
        for y in 26..38usize {
            for x in 26..38usize {
                let idx = (y * 160 + x) * 4;
                base.bgra[idx] = 20;
                base.bgra[idx + 1] = 20;
                base.bgra[idx + 2] = 230;
                base.bgra[idx + 3] = 255;
            }
        }

        let mut stack = AnnotationStack::new();
        stack.push(AnnotationItem::new(
            RgbaColor::PALETTE[4],
            3.0,
            AnnotationShape::Loupe {
                source: (32.0, 32.0),
                target: (108.0, 108.0),
                radius: 40.0,
                zoom: 2.5,
            },
        ));
        assert!(stack.has_pixel_effects());

        let out = render_annotations(&base, stack.items());
        // Center of target lens (108, 108) must now show the magnified crimson patch.
        let center_idx = (108 * 160 + 108) * 4;
        assert!(out.bgra[center_idx + 2] > 200);
        assert!(out.bgra[center_idx] < 40);

        assert!(stack.hit_test((108.0, 108.0), 4.0).is_some());
        assert_eq!(
            stack.items()[0].hit_test_handle((148.0, 108.0), 6.0),
            Some(AnnotationHandle::LoupeRadius)
        );
        stack.snapshot_before_drag();
        assert!(stack.apply_handle_live(0, AnnotationHandle::LoupeRadius, (164.0, 108.0)));
        assert!(matches!(
            stack.items()[0].shape,
            AnnotationShape::Loupe { radius, .. } if (radius - 56.0).abs() < 0.5
        ));
        assert!(stack.translate_live(0, 4.0, -4.0));
        assert!(matches!(
            stack.items()[0].shape,
            AnnotationShape::Loupe { source, target, .. }
                if (source.0 - 36.0).abs() < 0.1 && (target.1 - 104.0).abs() < 0.1
        ));
    }
}
