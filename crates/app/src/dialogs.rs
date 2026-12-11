use std::path::{Path, PathBuf};

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    FileOpenDialog, FileSaveDialog, IFileOpenDialog, IFileSaveDialog, IShellItem,
    SHCreateItemFromParsingName, FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, FOS_PICKFOLDERS,
    SIGDN_FILESYSPATH,
};

fn pwstr_to_path(p: PWSTR) -> Option<PathBuf> {
    if p.is_null() {
        return None;
    }
    unsafe {
        let mut len = 0usize;
        while *p.0.add(len) != 0 {
            len += 1;
        }
        let slice = std::slice::from_raw_parts(p.0, len);
        let s = String::from_utf16_lossy(slice);
        CoTaskMemFree(Some(p.0 as *const _));
        (!s.is_empty()).then(|| PathBuf::from(s))
    }
}

fn run_sta<T: Send + 'static>(f: impl FnOnce() -> Option<T> + Send + 'static) -> Option<T> {
    std::thread::spawn(move || unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let res = f();
        CoUninitialize();
        res
    })
    .join()
    .ok()
    .flatten()
}

/// Opens the native Windows "Save As" dialog for PNG / JPEG / BMP screenshots.
pub(crate) fn pick_save_image_path(default_path: &Path) -> Option<PathBuf> {
    let default_dir = default_path.parent().map(Path::to_path_buf);
    let default_name = default_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("flashpin.png")
        .to_string();

    run_sta(move || unsafe {
        let dlg: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_ALL).ok()?;
        let _ = dlg.SetTitle(w!("保存截图"));
        let opts = dlg.GetOptions().unwrap_or_default();
        let _ = dlg.SetOptions(opts | FOS_OVERWRITEPROMPT | FOS_FORCEFILESYSTEM);

        let filters = [
            COMDLG_FILTERSPEC {
                pszName: w!("PNG 图片 (*.png)"),
                pszSpec: w!("*.png"),
            },
            COMDLG_FILTERSPEC {
                pszName: w!("JPEG 图片 (*.jpg)"),
                pszSpec: w!("*.jpg"),
            },
            COMDLG_FILTERSPEC {
                pszName: w!("BMP 位图 (*.bmp)"),
                pszSpec: w!("*.bmp"),
            },
        ];
        let _ = dlg.SetFileTypes(&filters);
        let _ = dlg.SetFileTypeIndex(1);
        let _ = dlg.SetDefaultExtension(w!("png"));

        let wide_name: Vec<u16> = default_name
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let _ = dlg.SetFileName(PCWSTR::from_raw(wide_name.as_ptr()));

        if let Some(dir) = default_dir {
            let _ = std::fs::create_dir_all(&dir);
            let wide_dir: Vec<u16> = dir
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            if let Ok(folder) = SHCreateItemFromParsingName::<_, _, IShellItem>(
                PCWSTR::from_raw(wide_dir.as_ptr()),
                None,
            ) {
                let _ = dlg.SetFolder(&folder);
            }
        }

        if dlg.Show(None).is_err() {
            return None;
        }
        let item = dlg.GetResult().ok()?;
        let path_pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        pwstr_to_path(path_pwstr)
    })
}

/// Opens the native Windows "Save As" dialog for animated GIF recordings.
pub(crate) fn pick_save_gif_path(default_path: &Path) -> Option<PathBuf> {
    let default_dir = default_path.parent().map(Path::to_path_buf);
    let default_name = default_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("flashpin_rec.gif")
        .to_string();

    run_sta(move || unsafe {
        let dlg: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_ALL).ok()?;
        let _ = dlg.SetTitle(w!("保存 GIF 录屏"));
        let opts = dlg.GetOptions().unwrap_or_default();
        let _ = dlg.SetOptions(opts | FOS_OVERWRITEPROMPT | FOS_FORCEFILESYSTEM);

        let filters = [COMDLG_FILTERSPEC {
            pszName: w!("GIF 动图 (*.gif)"),
            pszSpec: w!("*.gif"),
        }];
        let _ = dlg.SetFileTypes(&filters);
        let _ = dlg.SetFileTypeIndex(1);
        let _ = dlg.SetDefaultExtension(w!("gif"));

        let wide_name: Vec<u16> = default_name
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let _ = dlg.SetFileName(PCWSTR::from_raw(wide_name.as_ptr()));

        if let Some(dir) = default_dir {
            let _ = std::fs::create_dir_all(&dir);
            let wide_dir: Vec<u16> = dir
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            if let Ok(folder) = SHCreateItemFromParsingName::<_, _, IShellItem>(
                PCWSTR::from_raw(wide_dir.as_ptr()),
                None,
            ) {
                let _ = dlg.SetFolder(&folder);
            }
        }

        if dlg.Show(None).is_err() {
            return None;
        }
        let item = dlg.GetResult().ok()?;
        let path_pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        pwstr_to_path(path_pwstr)
    })
}

/// Opens the native Windows "Save As" dialog for H.264 MP4 recordings.
pub(crate) fn pick_save_mp4_path(default_path: &Path) -> Option<PathBuf> {
    let default_dir = default_path.parent().map(Path::to_path_buf);
    let default_name = default_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("flashpin_rec.mp4")
        .to_string();

    run_sta(move || unsafe {
        let dlg: IFileSaveDialog = CoCreateInstance(&FileSaveDialog, None, CLSCTX_ALL).ok()?;
        let _ = dlg.SetTitle(w!("保存 MP4 录屏"));
        let opts = dlg.GetOptions().unwrap_or_default();
        let _ = dlg.SetOptions(opts | FOS_OVERWRITEPROMPT | FOS_FORCEFILESYSTEM);

        let filters = [COMDLG_FILTERSPEC {
            pszName: w!("MP4 视频 (*.mp4)"),
            pszSpec: w!("*.mp4"),
        }];
        let _ = dlg.SetFileTypes(&filters);
        let _ = dlg.SetFileTypeIndex(1);
        let _ = dlg.SetDefaultExtension(w!("mp4"));

        let wide_name: Vec<u16> = default_name
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let _ = dlg.SetFileName(PCWSTR::from_raw(wide_name.as_ptr()));

        if let Some(dir) = default_dir {
            let _ = std::fs::create_dir_all(&dir);
            let wide_dir: Vec<u16> = dir
                .to_string_lossy()
                .encode_utf16()
                .chain(std::iter::once(0))
                .collect();
            if let Ok(folder) = SHCreateItemFromParsingName::<_, _, IShellItem>(
                PCWSTR::from_raw(wide_dir.as_ptr()),
                None,
            ) {
                let _ = dlg.SetFolder(&folder);
            }
        }

        if dlg.Show(None).is_err() {
            return None;
        }
        let item = dlg.GetResult().ok()?;
        let path_pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        pwstr_to_path(path_pwstr)
    })
}

/// Opens the native Windows folder picker dialog.
pub(crate) fn pick_folder(initial_dir: &str) -> Option<String> {
    let init = initial_dir.trim().to_string();
    run_sta(move || unsafe {
        let dlg: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_ALL).ok()?;
        let _ = dlg.SetTitle(w!("选择默认保存目录"));
        let opts = dlg.GetOptions().unwrap_or_default();
        let _ = dlg.SetOptions(opts | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM);

        if !init.is_empty() {
            let wide_dir: Vec<u16> = init.encode_utf16().chain(std::iter::once(0)).collect();
            if let Ok(folder) = SHCreateItemFromParsingName::<_, _, IShellItem>(
                PCWSTR::from_raw(wide_dir.as_ptr()),
                None,
            ) {
                let _ = dlg.SetFolder(&folder);
            }
        }

        if dlg.Show(None).is_err() {
            return None;
        }
        let item = dlg.GetResult().ok()?;
        let path_pwstr = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        pwstr_to_path(path_pwstr).map(|p| p.display().to_string())
    })
    .filter(|s| !s.is_empty())
}
