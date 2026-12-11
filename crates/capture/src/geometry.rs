use serde::{Deserialize, Serialize};

use crate::monitor::MonitorInfo;

/// 2D point in virtual desktop physical pixels (can be negative on left/top secondary displays).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}

impl Point {
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

/// Half-open rectangle `[x, x + width) x [y, y + height)` in physical pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub const fn right(self) -> i32 {
        self.x + self.width
    }

    pub const fn bottom(self) -> i32 {
        self.y + self.height
    }

    pub const fn is_valid(self) -> bool {
        self.width > 0 && self.height > 0
    }

    pub const fn contains_point(self, p: Point) -> bool {
        self.is_valid()
            && p.x >= self.x
            && p.x < self.right()
            && p.y >= self.y
            && p.y < self.bottom()
    }

    pub const fn contains_rect(self, other: Rect) -> bool {
        self.is_valid()
            && other.is_valid()
            && other.x >= self.x
            && other.y >= self.y
            && other.right() <= self.right()
            && other.bottom() <= self.bottom()
    }

    pub fn intersect(self, other: Rect) -> Option<Rect> {
        if !self.is_valid() || !other.is_valid() {
            return None;
        }
        let x1 = self.x.max(other.x);
        let y1 = self.y.max(other.y);
        let x2 = self.right().min(other.right());
        let y2 = self.bottom().min(other.bottom());
        if x2 > x1 && y2 > y1 {
            Some(Rect::new(x1, y1, x2 - x1, y2 - y1))
        } else {
            None
        }
    }

    pub fn union(self, other: Rect) -> Rect {
        if !self.is_valid() {
            return other;
        }
        if !other.is_valid() {
            return self;
        }
        let x1 = self.x.min(other.x);
        let y1 = self.y.min(other.y);
        let x2 = self.right().max(other.right());
        let y2 = self.bottom().max(other.bottom());
        Rect::new(x1, y1, x2 - x1, y2 - y1)
    }

    /// Manhattan distance from `p` to the closest point inside (or on the boundary of) this rect.
    pub fn manhattan_distance_to_point(self, p: Point) -> i64 {
        let clamped_x = p.x.clamp(self.x, (self.right() - 1).max(self.x));
        let clamped_y = p.y.clamp(self.y, (self.bottom() - 1).max(self.y));
        (clamped_x as i64 - p.x as i64).abs() + (clamped_y as i64 - p.y as i64).abs()
    }
}

/// Multi-monitor virtual desktop layout.
#[derive(Debug, Clone, Default)]
pub struct VirtualDesktop {
    monitors: Vec<MonitorInfo>,
    whole_rect: Option<Rect>,
}

impl VirtualDesktop {
    pub fn from_monitors(monitors: Vec<MonitorInfo>) -> Self {
        let mut whole: Option<Rect> = None;
        for m in &monitors {
            whole = Some(match whole {
                Some(acc) => acc.union(m.rect),
                None => m.rect,
            });
        }
        Self {
            monitors,
            whole_rect: whole,
        }
    }

    pub fn monitors(&self) -> &[MonitorInfo] {
        &self.monitors
    }

    pub fn whole_rect(&self) -> Option<Rect> {
        self.whole_rect
    }

    pub fn primary_monitor(&self) -> Option<&MonitorInfo> {
        self.monitors
            .iter()
            .find(|m| m.is_primary)
            .or_else(|| self.monitors.first())
    }

    /// Finds the monitor containing `point`; if `find_nearest` is true and `point` is outside all monitors,
    /// selects the monitor with minimal Manhattan distance (matching `PixScreenManager::screenAt`).
    pub fn monitor_at(&self, point: Point, find_nearest: bool) -> Option<&MonitorInfo> {
        if let Some(m) = self.monitors.iter().find(|m| m.rect.contains_point(point)) {
            return Some(m);
        }
        if !find_nearest {
            return None;
        }
        self.monitors
            .iter()
            .min_by_key(|m| m.rect.manhattan_distance_to_point(point))
    }
}

/// Converts a virtual-desktop physical `rect` into monitor-local coordinates if it overlaps `monitor_rect`.
pub fn physical_to_monitor_local(rect: Rect, monitor_rect: Rect) -> Option<Rect> {
    let inter = rect.intersect(monitor_rect)?;
    Some(Rect::new(
        inter.x - monitor_rect.x,
        inter.y - monitor_rect.y,
        inter.width,
        inter.height,
    ))
}

/// Clamps `rect` to fit inside `desktop_rect`, preserving positive size if overlapping.
pub fn clamp_rect_to_desktop(rect: Rect, desktop_rect: Rect) -> Option<Rect> {
    rect.intersect(desktop_rect)
}

/// Returns `(width, height)` after applying a clockwise monitor rotation (`0`/`90`/`180`/`270`).
pub const fn rotated_dimensions(width: u32, height: u32, rotation_deg: u16) -> (u32, u32) {
    match rotation_deg % 360 {
        90 | 270 => (height, width),
        _ => (width, height),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake_monitor(name: &str, rect: Rect, primary: bool) -> MonitorInfo {
        MonitorInfo {
            hmonitor_raw: 0,
            device_name: name.to_string(),
            friendly_name: String::new(),
            rect,
            work_rect: rect,
            is_primary: primary,
            hdr_enabled: false,
            sdr_white_nits: 80,
            rotation_deg: 0,
        }
    }

    #[test]
    fn negative_coord_virtual_desktop_union_and_intersect() {
        let left = fake_monitor("LEFT", Rect::new(-1920, 0, 1920, 1080), false);
        let main = fake_monitor("MAIN", Rect::new(0, 0, 2560, 1440), true);
        let desktop = VirtualDesktop::from_monitors(vec![left, main]);

        assert_eq!(desktop.whole_rect(), Some(Rect::new(-1920, 0, 4480, 1440)));
        assert_eq!(
            desktop.monitors()[0]
                .rect
                .intersect(Rect::new(-100, 100, 300, 200)),
            Some(Rect::new(-100, 100, 100, 200))
        );
        assert_eq!(
            desktop.monitors()[1]
                .rect
                .intersect(Rect::new(-100, 100, 300, 200)),
            Some(Rect::new(0, 100, 200, 200))
        );
    }

    #[test]
    fn nearest_monitor_uses_manhattan_distance() {
        let left = fake_monitor("LEFT", Rect::new(-1920, 0, 1920, 1080), false);
        let main = fake_monitor("MAIN", Rect::new(0, 0, 2560, 1440), true);
        let desktop = VirtualDesktop::from_monitors(vec![left, main]);

        // Inside left monitor
        assert_eq!(
            desktop
                .monitor_at(Point::new(-500, 500), true)
                .map(|m| m.device_name.as_str()),
            Some("LEFT")
        );
        // Outside bottom-left dead zone under LEFT (y=1200, x=-50 -> 121 px from LEFT, 50 px from MAIN)
        assert_eq!(
            desktop
                .monitor_at(Point::new(-50, 1200), true)
                .map(|m| m.device_name.as_str()),
            Some("MAIN")
        );
        assert!(desktop.monitor_at(Point::new(-50, 1200), false).is_none());
    }

    #[test]
    fn mixed_dpi_negative_coord_and_rotated_monitor_helpers() {
        let portrait_left = MonitorInfo {
            hmonitor_raw: 1,
            device_name: "PORTRAIT".into(),
            friendly_name: "Portrait".into(),
            rect: Rect::new(-1080, -300, 1080, 1920),
            work_rect: Rect::new(-1080, -300, 1080, 1920),
            is_primary: false,
            hdr_enabled: true,
            sdr_white_nits: 240,
            rotation_deg: 270,
        };
        let main_150dpi = MonitorInfo {
            hmonitor_raw: 2,
            device_name: "MAIN".into(),
            friendly_name: "Main 4K".into(),
            rect: Rect::new(0, 0, 3840, 2160),
            work_rect: Rect::new(0, 0, 3840, 2100),
            is_primary: true,
            hdr_enabled: false,
            sdr_white_nits: 80,
            rotation_deg: 0,
        };
        let desktop =
            VirtualDesktop::from_monitors(vec![portrait_left.clone(), main_150dpi.clone()]);
        let whole = desktop.whole_rect().unwrap();
        assert_eq!(whole, Rect::new(-1080, -300, 4920, 2460));

        // Cross-monitor snip from (-200, 100) size 500x300 splits cleanly into monitor-local rects.
        let snip = Rect::new(-200, 100, 500, 300);
        let on_left = physical_to_monitor_local(snip, portrait_left.rect).unwrap();
        assert_eq!(on_left, Rect::new(880, 400, 200, 300));
        let on_main = physical_to_monitor_local(snip, main_150dpi.rect).unwrap();
        assert_eq!(on_main, Rect::new(0, 100, 300, 300));

        // Out-of-bounds clamp and rotated screen dimension mapping.
        assert_eq!(
            clamp_rect_to_desktop(Rect::new(-1200, -500, 400, 400), whole),
            Some(Rect::new(-1080, -300, 280, 200))
        );
        assert_eq!(rotated_dimensions(1920, 1080, 90), (1080, 1920));
        assert_eq!(rotated_dimensions(1920, 1080, 270), (1080, 1920));
        assert_eq!(rotated_dimensions(1920, 1080, 180), (1920, 1080));
    }
}
