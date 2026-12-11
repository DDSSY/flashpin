pub mod occlusion;
pub mod uia;
pub mod visual;
pub mod win32;

use capture::{Point, Rect};
use serde::{Deserialize, Serialize};

pub use visual::detect_visual_box_at;
pub use win32::{Win32RegionDetector, WindowEntry};

/// Detected window, child control, or monitor region under the cursor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedRegion {
    pub rect: Rect,
    pub title: String,
    pub process_name: String,
}

pub trait RegionDetector: Send + Sync {
    fn snapshot_desktop(&mut self);
    fn detect_at(&mut self, point: Point) -> Option<DetectedRegion>;
    fn step_parent(&mut self) -> Option<Rect>;
    fn step_child(&mut self, point: Point) -> Option<Rect>;
    fn poll_refinement(&mut self, _point: Point) -> Option<DetectedRegion> {
        None
    }
    fn has_pending_refinement(&self) -> bool {
        false
    }
}
