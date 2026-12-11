use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;
use capture::CapturedImage;
use pin_ui::HistoryEntryView;

const MAX_HISTORY_ITEMS: usize = 50;
const THUMB_MAX_SIDE: u32 = 320;

fn thumb_path_for(image_path: &Path) -> PathBuf {
    let stem = image_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("thumb");
    image_path.with_file_name(format!("{stem}_thumb.png"))
}

fn save_thumbnail_png(img: &CapturedImage, dst: &Path) {
    if img.width <= THUMB_MAX_SIDE && img.height <= THUMB_MAX_SIDE {
        return;
    }
    if img.width == 0 || img.height == 0 {
        return;
    }
    let scale = (THUMB_MAX_SIDE as f32 / img.width.max(img.height) as f32).min(1.0);
    let tw = ((img.width as f32 * scale).round() as u32).max(1);
    let th = ((img.height as f32 * scale).round() as u32).max(1);
    let src_w = img.width as usize;
    let src_h = img.height as usize;

    let mut bgra = Vec::with_capacity((tw * th * 4) as usize);
    for py in 0..th {
        let y0 = ((py as f32 * src_h as f32) / th as f32).floor() as usize;
        let y1 = (((py + 1) as f32 * src_h as f32) / th as f32)
            .ceil()
            .min(src_h as f32) as usize;
        let y_end = y1.max(y0 + 1).min(src_h);
        for px in 0..tw {
            let x0 = ((px as f32 * src_w as f32) / tw as f32).floor() as usize;
            let x1 = (((px + 1) as f32 * src_w as f32) / tw as f32)
                .ceil()
                .min(src_w as f32) as usize;
            let x_end = x1.max(x0 + 1).min(src_w);

            let (mut b_sum, mut g_sum, mut r_sum, mut cnt) = (0u32, 0u32, 0u32, 0u32);
            let step_y = ((y_end - y0) / 4).max(1);
            let step_x = ((x_end - x0) / 4).max(1);
            let mut sy = y0;
            while sy < y_end {
                let row_off = sy * src_w;
                let mut sx = x0;
                while sx < x_end {
                    let idx = (row_off + sx) * 4;
                    b_sum += img.bgra[idx] as u32;
                    g_sum += img.bgra[idx + 1] as u32;
                    r_sum += img.bgra[idx + 2] as u32;
                    cnt += 1;
                    sx += step_x;
                }
                sy += step_y;
            }
            let cnt = cnt.max(1);
            bgra.push((b_sum / cnt) as u8);
            bgra.push((g_sum / cnt) as u8);
            bgra.push((r_sum / cnt) as u8);
            bgra.push(255);
        }
    }
    if let Ok(thumb) = CapturedImage::new(tw, th, bgra) {
        let _ = thumb.save_png(dst);
    }
}

/// Persistent local store for recent screenshots, pins, long captures, and OCR snippets.
pub(crate) struct HistoryStore {
    root: PathBuf,
    max_items: usize,
}

impl HistoryStore {
    pub fn default_store() -> Self {
        let root = if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                if dir.join("config.json").is_file() {
                    dir.join("history")
                } else {
                    appdata_history_dir()
                }
            } else {
                appdata_history_dir()
            }
        } else {
            appdata_history_dir()
        };
        Self::with_root(root, MAX_HISTORY_ITEMS)
    }

    pub fn with_root(root: PathBuf, max_items: usize) -> Self {
        Self {
            root,
            max_items: max_items.max(1),
        }
    }

    fn index_path(&self) -> PathBuf {
        self.root.join("index.json")
    }

    pub fn list(&self) -> Vec<HistoryEntryView> {
        let Ok(raw) = std::fs::read_to_string(self.index_path()) else {
            return Vec::new();
        };
        let mut items: Vec<HistoryEntryView> = serde_json::from_str(&raw).unwrap_or_default();
        items.retain(|e| e.image_path.is_file());
        items
    }

    fn save_index(&self, items: &[HistoryEntryView]) -> Result<()> {
        std::fs::create_dir_all(&self.root)?;
        let json = serde_json::to_string_pretty(items)?;
        std::fs::write(self.index_path(), json)?;
        Ok(())
    }

    /// Saves `img` as a PNG in the history directory, records metadata, and prunes oldest entries.
    pub fn record_image(
        &self,
        img: &CapturedImage,
        kind: &str,
        ocr_text: Option<&str>,
    ) -> Result<HistoryEntryView> {
        std::fs::create_dir_all(&self.root)?;
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let id = format!("{now_ms}_{}", std::process::id());
        let image_path = self.root.join(format!("{id}.png"));
        img.save_png(&image_path)?;
        save_thumbnail_png(img, &thumb_path_for(&image_path));

        let entry = HistoryEntryView {
            id,
            timestamp_label: format_local_utc8((now_ms / 1000) as i64),
            kind: kind.to_string(),
            width: img.width,
            height: img.height,
            image_path,
            ocr_text: ocr_text.unwrap_or_default().to_string(),
        };

        let mut items = self.list();
        items.insert(0, entry.clone());
        while items.len() > self.max_items {
            if let Some(removed) = items.pop() {
                let _ = std::fs::remove_file(&removed.image_path);
                let _ = std::fs::remove_file(thumb_path_for(&removed.image_path));
            }
        }
        self.save_index(&items)?;
        Ok(entry)
    }

    pub fn update_ocr_text(&self, id: &str, ocr_text: &str) -> Result<()> {
        let mut items = self.list();
        if let Some(item) = items.iter_mut().find(|e| e.id == id) {
            item.ocr_text = ocr_text.to_string();
            self.save_index(&items)?;
        }
        Ok(())
    }

    pub fn delete(&self, id: &str) -> Result<()> {
        let mut items = self.list();
        if let Some(pos) = items.iter().position(|e| e.id == id) {
            let removed = items.remove(pos);
            let _ = std::fs::remove_file(&removed.image_path);
            let _ = std::fs::remove_file(thumb_path_for(&removed.image_path));
            self.save_index(&items)?;
        }
        Ok(())
    }

    pub fn clear_all(&self) -> Result<()> {
        for entry in self.list() {
            let _ = std::fs::remove_file(&entry.image_path);
            let _ = std::fs::remove_file(thumb_path_for(&entry.image_path));
        }
        if self.index_path().is_file() {
            let _ = std::fs::remove_file(self.index_path());
        }
        Ok(())
    }
}

fn appdata_history_dir() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(|p| PathBuf::from(p).join("FlashPin").join("history"))
        .unwrap_or_else(|| std::env::temp_dir().join("flashpin-history"))
}

fn format_local_utc8(unix_secs: i64) -> String {
    let secs = unix_secs + 8 * 3600;
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;

    // Howard Hinnant's civil-from-days algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02} {hour:02}:{min:02}:{sec:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_lists_prunes_and_deletes_history_entries() {
        let dir = std::env::temp_dir().join(format!("flashpin_hist_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        let store = HistoryStore::with_root(dir.clone(), 2);
        let img = CapturedImage::new_filled(16, 16, [10, 20, 30, 255]).unwrap();
        let big = CapturedImage::new_filled(640, 480, [10, 20, 30, 255]).unwrap();

        let e1 = store.record_image(&big, "截图", Some("第一条")).unwrap();
        assert!(thumb_path_for(&e1.image_path).is_file());
        std::thread::sleep(std::time::Duration::from_millis(5));
        let e2 = store.record_image(&img, "贴图", None).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let e3 = store.record_image(&img, "长截图", Some("第三条")).unwrap();

        let listed = store.list();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, e3.id);
        assert_eq!(listed[1].id, e2.id);
        assert!(!e1.image_path.exists());
        assert!(!thumb_path_for(&e1.image_path).exists());

        store.update_ocr_text(&e2.id, "更新识别").unwrap();
        assert_eq!(store.list()[1].ocr_text, "更新识别");

        store.delete(&e2.id).unwrap();
        assert_eq!(store.list().len(), 1);

        store.clear_all().unwrap();
        assert!(store.list().is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
