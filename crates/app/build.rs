use std::path::PathBuf;

fn find_msvc_rc() -> PathBuf {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("rc.exe");
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    for kits_root in [
        r"C:\Program Files (x86)\Windows Kits\10\bin",
        r"C:\Program Files\Windows Kits\10\bin",
    ] {
        let root = PathBuf::from(kits_root);
        if let Ok(entries) = std::fs::read_dir(&root) {
            let mut versions: Vec<PathBuf> = entries
                .filter_map(|e| e.ok().map(|entry| entry.path()))
                .filter(|p| p.is_dir())
                .collect();
            versions.sort();
            for ver_dir in versions.into_iter().rev() {
                for arch in ["x64", "x86"] {
                    let candidate = ver_dir.join(arch).join("rc.exe");
                    if candidate.is_file() {
                        return candidate;
                    }
                }
            }
        }
    }
    PathBuf::from("rc.exe")
}

fn find_windres() -> PathBuf {
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            let candidate = dir.join("windres.exe");
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    let mingw_default = PathBuf::from(r"C:\Users\sunsi\Tools\mingw64\bin\windres.exe");
    if mingw_default.is_file() {
        return mingw_default;
    }
    PathBuf::from("windres")
}

fn main() {
    println!("cargo:rerun-if-changed=assets/flashpin.ico");

    let manifest_dir = PathBuf::from(
        std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR should be set by Cargo"),
    );
    let src_ico = manifest_dir.join("assets").join("flashpin.ico");
    if !src_ico.is_file() {
        panic!("missing application icon resource at {}", src_ico.display());
    }

    let pkg_ver = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "1.0.0".to_string());
    let parts: Vec<u16> = pkg_ver
        .split(['.', '-', '+'])
        .filter_map(|p| p.parse::<u16>().ok())
        .collect();
    let v_major = parts.first().copied().unwrap_or(1);
    let v_minor = parts.get(1).copied().unwrap_or(0);
    let v_patch = parts.get(2).copied().unwrap_or(0);
    let ver_comma = format!("{v_major},{v_minor},{v_patch},0");

    // Copy into ASCII-only OUT_DIR so GNU windres handles paths reliably on Windows.
    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR should be set by Cargo"));
    let dst_ico = out_dir.join("flashpin.ico");
    std::fs::copy(&src_ico, &dst_ico).expect("failed to copy flashpin.ico into OUT_DIR");

    let rc_content = format!(
        r#"1 ICON "flashpin.ico"

1 VERSIONINFO
FILEVERSION {ver_comma}
PRODUCTVERSION {ver_comma}
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "FlashPin\0"
      VALUE "FileDescription", "FlashPin - Screenshot, Pin, OCR & AI Translate\0"
      VALUE "FileVersion", "{pkg_ver}\0"
      VALUE "InternalName", "flashpin\0"
      VALUE "OriginalFilename", "flashpin.exe\0"
      VALUE "ProductName", "FlashPin\0"
      VALUE "ProductVersion", "{pkg_ver}\0"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0409, 1200
  END
END
"#
    );

    let rc_path = out_dir.join("app.rc");
    std::fs::write(&rc_path, rc_content).expect("failed to write app.rc");

    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_env == "msvc" {
        let res_path = out_dir.join("app_icon.res");
        let rc_exe = find_msvc_rc();
        let status = std::process::Command::new(&rc_exe)
            .current_dir(&out_dir)
            .args(["/nologo", "/c65001", "/fo", "app_icon.res", "app.rc"])
            .status()
            .unwrap_or_else(|e| panic!("failed to launch {}: {e}", rc_exe.display()));
        if !status.success() {
            panic!("{} failed with exit status {status}", rc_exe.display());
        }
        println!("cargo:rustc-link-arg-bin=flashpin={}", res_path.display());
    } else {
        let obj_path = out_dir.join("app_icon.o");
        let windres = find_windres();
        let status = std::process::Command::new(&windres)
            .current_dir(&out_dir)
            .args([
                "--preprocessor=cmd.exe",
                "--preprocessor-arg=/c",
                "--preprocessor-arg=type",
                "--use-temp-file",
                "-c",
                "65001",
                "-O",
                "coff",
                "-i",
                "app.rc",
                "-o",
                "app_icon.o",
            ])
            .status()
            .unwrap_or_else(|e| panic!("failed to launch {}: {e}", windres.display()));
        if !status.success() {
            panic!("{} failed with exit status {status}", windres.display());
        }

        println!("cargo:rustc-link-arg-bin=flashpin={}", obj_path.display());
    }
}
