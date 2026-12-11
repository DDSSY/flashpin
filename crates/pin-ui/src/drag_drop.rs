use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use capture::CapturedImage;
use windows::core::{IUnknown, IUnknown_Vtbl, Interface, BOOL, GUID, HRESULT, PCWSTR};
use windows::Win32::Foundation::{
    DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, E_NOINTERFACE, E_POINTER,
    S_OK,
};
use windows::Win32::System::Com::IDataObject;
use windows::Win32::System::Ole::{
    DoDragDrop, IDropSource, IDropSource_Vtbl, OleInitialize, OleUninitialize, DROPEFFECT,
    DROPEFFECT_COPY, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::{BHID_DataObject, IShellItem, SHCreateItemFromParsingName};

const DRAG_STAGING_TTL: Duration = Duration::from_secs(30 * 60);

#[repr(C)]
struct RawDropSource {
    vtbl: *const IDropSource_Vtbl,
    refs: AtomicU32,
}

static RAW_DROP_SOURCE_VTBL: IDropSource_Vtbl = IDropSource_Vtbl {
    base__: IUnknown_Vtbl {
        QueryInterface: raw_query_interface,
        AddRef: raw_add_ref,
        Release: raw_release,
    },
    QueryContinueDrag: raw_query_continue_drag,
    GiveFeedback: raw_give_feedback,
};

unsafe extern "system" fn raw_query_interface(
    this: *mut c_void,
    iid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if ppv.is_null() || iid.is_null() {
        return E_POINTER;
    }
    let want = *iid;
    if want == IUnknown::IID || want == IDropSource::IID {
        *ppv = this;
        let _ = raw_add_ref(this);
        S_OK
    } else {
        *ppv = std::ptr::null_mut();
        E_NOINTERFACE
    }
}

unsafe extern "system" fn raw_add_ref(this: *mut c_void) -> u32 {
    let obj = &*(this as *const RawDropSource);
    obj.refs.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn raw_release(this: *mut c_void) -> u32 {
    let obj = &*(this as *const RawDropSource);
    let prev = obj.refs.fetch_sub(1, Ordering::Release);
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        drop(Box::from_raw(this as *mut RawDropSource));
    }
    prev - 1
}

unsafe extern "system" fn raw_query_continue_drag(
    _this: *mut c_void,
    escape_pressed: BOOL,
    key_state: MODIFIERKEYS_FLAGS,
) -> HRESULT {
    if escape_pressed.as_bool() {
        DRAGDROP_S_CANCEL
    } else if (key_state.0 & MK_LBUTTON.0) == 0 {
        DRAGDROP_S_DROP
    } else {
        S_OK
    }
}

unsafe extern "system" fn raw_give_feedback(_this: *mut c_void, _effect: DROPEFFECT) -> HRESULT {
    DRAGDROP_S_USEDEFAULTCURSORS
}

fn create_drop_source() -> IDropSource {
    let boxed = Box::new(RawDropSource {
        vtbl: &RAW_DROP_SOURCE_VTBL,
        refs: AtomicU32::new(1),
    });
    unsafe { IDropSource::from_raw(Box::into_raw(boxed) as *mut c_void) }
}

struct OleInitGuard {
    active: bool,
}

impl Drop for OleInitGuard {
    fn drop(&mut self) {
        if self.active {
            unsafe {
                OleUninitialize();
            }
        }
    }
}

/// Strips Windows `\\?\` verbatim prefix from `canonicalize()` results so Shell & third-party apps
/// (Chrome, WeChat, DingTalk, Explorer) accept `CF_HDROP` paths uniformly.
pub fn strip_extended_path_prefix(path: &Path) -> PathBuf {
    let raw = path.to_string_lossy();
    if let Some(unc_tail) = raw.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{unc_tail}"))
    } else if let Some(drive_tail) = raw.strip_prefix(r"\\?\") {
        PathBuf::from(drive_tail)
    } else {
        path.to_path_buf()
    }
}

/// Starts a synchronous Windows OLE file drag-and-drop operation (`DROPEFFECT_COPY`)
/// backed by the native Windows Shell `IDataObject` (`CF_HDROP`).
/// Returns `Ok(true)` if the target accepted the drop, or `Ok(false)` if cancelled.
pub fn start_file_drag(path: &Path) -> anyhow::Result<bool> {
    if !path.is_file() {
        anyhow::bail!("待拖出的图片文件不存在: {}", path.display());
    }
    let resolved = strip_extended_path_prefix(
        &std::fs::canonicalize(path)
            .with_context(|| format!("解析文件路径失败: {}", path.display()))?,
    );
    let wide: Vec<u16> = resolved
        .as_os_str()
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let ole_ok = OleInitialize(None).is_ok();
        let _ole_guard = OleInitGuard { active: ole_ok };

        let shell_item: IShellItem =
            SHCreateItemFromParsingName(PCWSTR::from_raw(wide.as_ptr()), None)
                .context("创建 Shell 文件项失败")?;
        let data_obj: IDataObject = shell_item
            .BindToHandler(None, &BHID_DataObject)
            .context("绑定 Shell IDataObject 失败")?;

        let drop_source: IDropSource = create_drop_source();
        let mut effect = DROPEFFECT_NONE;
        let hr = DoDragDrop(&data_obj, &drop_source, DROPEFFECT_COPY, &mut effect);
        Ok(hr == DRAGDROP_S_DROP && effect != DROPEFFECT_NONE)
    }
}

/// Encodes `img` into `%TEMP%\FlashPinDrag\FlashPin_<prefix>_<epoch_ms>.png` and prunes
/// staged drag files older than 30 minutes (leaving recent files intact for async uploaders).
pub fn stage_temp_drag_png(img: &CapturedImage, prefix: &str) -> anyhow::Result<PathBuf> {
    let dir = std::env::temp_dir().join("FlashPinDrag");
    stage_temp_drag_png_in_dir(img, prefix, &dir, DRAG_STAGING_TTL, SystemTime::now())
}

/// Stages `img` to a temporary PNG and starts a native Windows OLE file drag-and-drop operation.
pub fn start_image_drag(img: &CapturedImage, prefix: &str) -> anyhow::Result<bool> {
    let path = stage_temp_drag_png(img, prefix)?;
    start_file_drag(&path)
}

fn stage_temp_drag_png_in_dir(
    img: &CapturedImage,
    prefix: &str,
    dir: &Path,
    ttl: Duration,
    now: SystemTime,
) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(dir)
        .with_context(|| format!("创建拖拽缓存目录失败: {}", dir.display()))?;
    prune_stale_files(dir, ttl, now);

    let safe_prefix: String = prefix
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    let tag = if safe_prefix.is_empty() {
        "image"
    } else {
        safe_prefix.as_str()
    };
    let epoch_ms = now
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let out_path = dir.join(format!("FlashPin_{tag}_{epoch_ms}.png"));
    img.save_png(&out_path)
        .with_context(|| format!("写入临时拖拽 PNG 失败: {}", out_path.display()))?;
    Ok(out_path)
}

fn prune_stale_files(dir: &Path, ttl: Duration, now: SystemTime) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = meta.modified() else {
            continue;
        };
        if let Ok(age) = now.duration_since(modified) {
            if age > ttl {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_extended_path_prefix_handles_verbatim_paths() {
        assert_eq!(
            strip_extended_path_prefix(Path::new(r"\\?\C:\Users\demo\pic.png")),
            PathBuf::from(r"C:\Users\demo\pic.png")
        );
        assert_eq!(
            strip_extended_path_prefix(Path::new(r"\\?\UNC\server\share\pic.png")),
            PathBuf::from(r"\\server\share\pic.png")
        );
        assert_eq!(
            strip_extended_path_prefix(Path::new(r"D:\Normal\pic.png")),
            PathBuf::from(r"D:\Normal\pic.png")
        );
    }

    #[test]
    fn stage_temp_drag_png_writes_valid_png_and_prunes_stale_files() {
        let dir = std::env::temp_dir().join("flashpin_test_drag_staging");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let stale = dir.join("stale.png");
        std::fs::write(&stale, b"old").unwrap();

        let now = SystemTime::now();
        let img = CapturedImage::new_filled(16, 16, [40, 120, 220, 255]).unwrap();
        // Use TTL=0 with a slight future timestamp so `stale.png` is guaranteed older than TTL.
        let future = now + Duration::from_secs(5);
        let staged = stage_temp_drag_png_in_dir(&img, "pin", &dir, Duration::from_secs(1), future)
            .expect("stage PNG");

        assert!(staged.is_file());
        assert!(
            !stale.exists(),
            "stale file older than TTL should be pruned"
        );
        let bytes = std::fs::read(&staged).unwrap();
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
