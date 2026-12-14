use std::path::{Path, PathBuf};

use anyhow::{anyhow, bail, Context, Result};
use input_hook::Modifiers;
use pin_ui::{SettingsDraft, WatermarkMode, WatermarkOptions};
use serde::{Deserialize, Serialize};
use windows::core::w;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, SYSTEMTIME};
use windows::Win32::System::Registry::{
    RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    KEY_SET_VALUE, REG_SZ,
};
use windows::Win32::System::SystemInformation::GetLocalTime;

use crate::{default_save_dir, OcrEngineKind};

fn default_pin_clipboard_hotkey() -> String {
    "F3".to_string()
}

fn default_toggle_pins_hotkey() -> String {
    "Shift+F3".to_string()
}

fn default_record_hotkey() -> String {
    "Ctrl+Alt+G".to_string()
}

fn default_record_format() -> String {
    "gif".to_string()
}

fn default_true() -> bool {
    true
}

fn default_translate_model() -> String {
    "gpt-4o-mini".to_string()
}

fn default_translate_target_lang() -> String {
    "简体中文".to_string()
}

fn default_filename_template() -> String {
    "FlashPin_{yyyyMMdd}_{HHmmss}_{w}x{h}".to_string()
}

fn default_watermark_text() -> String {
    "FlashPin · {date}".to_string()
}

fn default_watermark_mode() -> String {
    "tile".to_string()
}

fn default_watermark_opacity() -> u8 {
    22
}

pub const DEFAULT_UPDATE_MANIFEST_URL: &str =
    "https://github.com/DDSSY/flashpin/releases/latest/download/latest.json";

fn default_update_manifest_url() -> String {
    DEFAULT_UPDATE_MANIFEST_URL.to_string()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct AppConfig {
    pub snip_hotkey: String,
    pub ocr_hotkey: String,
    #[serde(default = "default_pin_clipboard_hotkey")]
    pub pin_clipboard_hotkey: String,
    #[serde(default = "default_toggle_pins_hotkey")]
    pub toggle_pins_hotkey: String,
    #[serde(default = "default_record_hotkey")]
    pub record_hotkey: String,
    pub ocr_engine: String,
    pub save_dir: String,
    pub auto_start: bool,
    pub resident_ocr: bool,
    #[serde(default)]
    pub capture_cursor: bool,
    #[serde(default)]
    pub last_snip_rect: Option<[i32; 4]>,
    #[serde(default = "default_record_format")]
    pub record_format: String,
    #[serde(default = "default_true")]
    pub record_highlight_clicks: bool,
    #[serde(default)]
    pub translate_api_url: String,
    #[serde(default)]
    pub translate_api_key: String,
    #[serde(default = "default_translate_model")]
    pub translate_model: String,
    #[serde(default = "default_translate_target_lang")]
    pub translate_target_lang: String,
    #[serde(default = "default_true")]
    pub ocr_fast_mode: bool,
    #[serde(default = "default_true")]
    pub ocr_use_gpu: bool,
    #[serde(default = "default_true")]
    pub translate_fast_mode: bool,
    #[serde(default = "default_filename_template")]
    pub filename_template: String,
    #[serde(default)]
    pub play_capture_sound: bool,
    #[serde(default = "default_true")]
    pub show_capture_toast: bool,
    #[serde(default)]
    pub record_system_audio: bool,
    #[serde(default)]
    pub record_microphone: bool,
    #[serde(default = "default_watermark_text")]
    pub watermark_text: String,
    #[serde(default = "default_watermark_mode")]
    pub watermark_mode: String,
    #[serde(default = "default_watermark_opacity")]
    pub watermark_opacity: u8,
    #[serde(default = "default_update_manifest_url")]
    pub update_manifest_url: String,
    #[serde(default = "default_true")]
    pub auto_check_update: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            snip_hotkey: "Ctrl+Alt+S".to_string(),
            ocr_hotkey: "Ctrl+Alt+O".to_string(),
            pin_clipboard_hotkey: default_pin_clipboard_hotkey(),
            toggle_pins_hotkey: default_toggle_pins_hotkey(),
            record_hotkey: default_record_hotkey(),
            ocr_engine: "paddle".to_string(),
            save_dir: default_save_dir().display().to_string(),
            auto_start: false,
            resident_ocr: true,
            capture_cursor: false,
            last_snip_rect: None,
            record_format: default_record_format(),
            record_highlight_clicks: true,
            translate_api_url: String::new(),
            translate_api_key: String::new(),
            translate_model: default_translate_model(),
            translate_target_lang: default_translate_target_lang(),
            ocr_fast_mode: true,
            ocr_use_gpu: true,
            translate_fast_mode: true,
            filename_template: default_filename_template(),
            play_capture_sound: false,
            show_capture_toast: true,
            record_system_audio: false,
            record_microphone: false,
            watermark_text: default_watermark_text(),
            watermark_mode: default_watermark_mode(),
            watermark_opacity: default_watermark_opacity(),
            update_manifest_url: default_update_manifest_url(),
            auto_check_update: true,
        }
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        if let Ok(exe) = std::env::current_exe() {
            if let Some(dir) = exe.parent() {
                let portable = dir.join("config.json");
                if portable.is_file() {
                    return portable;
                }
            }
        }
        std::env::var_os("APPDATA")
            .map(|p| PathBuf::from(p).join("FlashPin").join("config.json"))
            .unwrap_or_else(|| std::env::temp_dir().join("flashpin-config.json"))
    }

    fn legacy_config_path() -> Option<PathBuf> {
        std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join("pixpin-rs").join("config.json"))
    }

    pub fn load() -> Self {
        let primary = Self::config_path();
        if let Ok((cfg, dirty)) = Self::load_from_with_migration(&primary) {
            if dirty {
                let _ = cfg.save_to(&primary);
            }
            return cfg;
        }
        // Seamless one-time migration for upgrades from PixPin-RS.
        if let Some(legacy) = Self::legacy_config_path() {
            if legacy != primary && legacy.is_file() {
                if let Ok((cfg, _)) = Self::load_from_with_migration(&legacy) {
                    let _ = cfg.save_to(&primary);
                    return cfg;
                }
            }
        }
        Self::default()
    }

    pub fn load_from(path: &Path) -> Result<Self> {
        Ok(Self::load_from_with_migration(path)?.0)
    }

    fn load_from_with_migration(path: &Path) -> Result<(Self, bool)> {
        let raw = std::fs::read_to_string(path)?;
        let mut cfg: Self = serde_json::from_str(&raw)?;
        if cfg.update_manifest_url.trim().is_empty() {
            cfg.update_manifest_url = default_update_manifest_url();
        }
        let dirty = cfg.migrate_legacy_branding();
        Ok((cfg, dirty))
    }

    fn migrate_legacy_branding(&mut self) -> bool {
        let mut changed = false;

        let mut tpl = self.filename_template.clone();
        while let Some(pos) = tpl.to_ascii_lowercase().find("pixpin") {
            tpl.replace_range(pos..pos + 6, "FlashPin");
            changed = true;
        }
        if changed {
            self.filename_template = tpl;
        }

        let dir_trimmed = self.save_dir.trim().trim_end_matches(['\\', '/']);
        let lower_dir = dir_trimmed.to_ascii_lowercase();
        if lower_dir == "pixpin-rs"
            || lower_dir.ends_with("\\pixpin-rs")
            || lower_dir.ends_with("/pixpin-rs")
        {
            self.save_dir = default_save_dir().display().to_string();
            changed = true;
        }

        changed
    }

    pub fn save_to(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)?;
        std::fs::write(path, json).with_context(|| format!("failed to write {}", path.display()))
    }

    pub fn save(&self) -> Result<()> {
        self.save_to(&Self::config_path())
    }

    pub fn ocr_engine_kind(&self) -> OcrEngineKind {
        let _ = &self.ocr_engine;
        OcrEngineKind::Paddle
    }

    #[allow(dead_code)]
    pub fn set_ocr_engine_kind(&mut self, kind: OcrEngineKind) {
        self.ocr_engine = match kind {
            OcrEngineKind::Auto => "auto",
            OcrEngineKind::Paddle => "paddle",
            OcrEngineKind::Windows => "windows",
        }
        .to_string();
    }

    pub fn to_settings_draft(&self) -> SettingsDraft {
        SettingsDraft {
            snip_hotkey: self.snip_hotkey.clone(),
            ocr_hotkey: self.ocr_hotkey.clone(),
            pin_clipboard_hotkey: self.pin_clipboard_hotkey.clone(),
            toggle_pins_hotkey: self.toggle_pins_hotkey.clone(),
            record_hotkey: self.record_hotkey.clone(),
            ocr_engine: self.ocr_engine.clone(),
            save_dir: self.save_dir.clone(),
            auto_start: self.auto_start,
            resident_ocr: self.resident_ocr,
            capture_cursor: self.capture_cursor,
            record_format: self.record_format.clone(),
            record_highlight_clicks: self.record_highlight_clicks,
            translate_api_url: self.translate_api_url.clone(),
            translate_api_key: self.translate_api_key.clone(),
            translate_model: self.translate_model.clone(),
            translate_target_lang: self.translate_target_lang.clone(),
            ocr_fast_mode: self.ocr_fast_mode,
            ocr_use_gpu: self.ocr_use_gpu,
            translate_fast_mode: self.translate_fast_mode,
            filename_template: self.filename_template.clone(),
            play_capture_sound: self.play_capture_sound,
            show_capture_toast: self.show_capture_toast,
            record_system_audio: self.record_system_audio,
            record_microphone: self.record_microphone,
            watermark_text: self.watermark_text.clone(),
            watermark_mode: self.watermark_mode.clone(),
            watermark_opacity: self.watermark_opacity,
            update_manifest_url: self.update_manifest_url.clone(),
            auto_check_update: self.auto_check_update,
        }
    }

    pub fn default_watermark(&self) -> WatermarkOptions {
        WatermarkOptions {
            enabled: false,
            text: if self.watermark_text.trim().is_empty() {
                default_watermark_text()
            } else {
                self.watermark_text.clone()
            },
            mode: WatermarkMode::from_str_lossy(&self.watermark_mode),
            opacity: self.watermark_opacity.clamp(5, 100),
            ..WatermarkOptions::default()
        }
    }

    pub fn from_settings_draft(draft: &SettingsDraft) -> Result<Self> {
        let _ = parse_hotkey(&draft.snip_hotkey)
            .with_context(|| format!("截图快捷键无效: '{}'", draft.snip_hotkey))?;
        let _ = parse_hotkey(&draft.ocr_hotkey)
            .with_context(|| format!("OCR 快捷键无效: '{}'", draft.ocr_hotkey))?;
        let _ = parse_hotkey(&draft.pin_clipboard_hotkey)
            .with_context(|| format!("贴剪贴板快捷键无效: '{}'", draft.pin_clipboard_hotkey))?;
        let _ = parse_hotkey(&draft.toggle_pins_hotkey)
            .with_context(|| format!("隐藏/显示贴图快捷键无效: '{}'", draft.toggle_pins_hotkey))?;
        let _ = parse_hotkey(&draft.record_hotkey)
            .with_context(|| format!("区域录屏快捷键无效: '{}'", draft.record_hotkey))?;
        let _ = &draft.ocr_engine;
        let engine = "paddle".to_string();
        let save_dir = if draft.save_dir.trim().is_empty() {
            default_save_dir().display().to_string()
        } else {
            draft.save_dir.trim().to_string()
        };
        let record_format = if draft.record_format.eq_ignore_ascii_case("mp4") {
            "mp4".to_string()
        } else {
            "gif".to_string()
        };
        let prev = Self::load();
        Ok(Self {
            snip_hotkey: draft.snip_hotkey.trim().to_string(),
            ocr_hotkey: draft.ocr_hotkey.trim().to_string(),
            pin_clipboard_hotkey: draft.pin_clipboard_hotkey.trim().to_string(),
            toggle_pins_hotkey: draft.toggle_pins_hotkey.trim().to_string(),
            record_hotkey: draft.record_hotkey.trim().to_string(),
            ocr_engine: engine,
            save_dir,
            auto_start: draft.auto_start,
            resident_ocr: draft.resident_ocr,
            capture_cursor: draft.capture_cursor,
            last_snip_rect: prev.last_snip_rect,
            record_format,
            record_highlight_clicks: draft.record_highlight_clicks,
            translate_api_url: draft.translate_api_url.trim().to_string(),
            translate_api_key: draft.translate_api_key.trim().to_string(),
            translate_model: if draft.translate_model.trim().is_empty() {
                default_translate_model()
            } else {
                draft.translate_model.trim().to_string()
            },
            translate_target_lang: if draft.translate_target_lang.trim().is_empty() {
                default_translate_target_lang()
            } else {
                draft.translate_target_lang.trim().to_string()
            },
            ocr_fast_mode: draft.ocr_fast_mode,
            ocr_use_gpu: draft.ocr_use_gpu,
            translate_fast_mode: draft.translate_fast_mode,
            filename_template: if draft.filename_template.trim().is_empty() {
                default_filename_template()
            } else {
                draft.filename_template.trim().to_string()
            },
            play_capture_sound: draft.play_capture_sound,
            show_capture_toast: draft.show_capture_toast,
            record_system_audio: draft.record_system_audio,
            record_microphone: draft.record_microphone,
            watermark_text: if draft.watermark_text.trim().is_empty() {
                default_watermark_text()
            } else {
                draft.watermark_text.trim().to_string()
            },
            watermark_mode: WatermarkMode::from_str_lossy(&draft.watermark_mode)
                .as_str()
                .to_string(),
            watermark_opacity: draft.watermark_opacity.clamp(5, 100),
            update_manifest_url: if draft.update_manifest_url.trim().is_empty() {
                default_update_manifest_url()
            } else {
                draft.update_manifest_url.trim().to_string()
            },
            auto_check_update: draft.auto_check_update,
        })
    }
}

/// Formats a save filename using placeholders `{yyyyMMdd}`, `{HHmmss}`, `{w}`, `{h}`, `{kind}`
/// using local wall-clock time and sanitizing Windows-illegal filename characters.
pub(crate) fn format_save_filename(
    template: &str,
    kind: &str,
    width: u32,
    height: u32,
    ext: &str,
) -> String {
    let st: SYSTEMTIME = unsafe { GetLocalTime() };
    format_save_filename_with_parts(
        template, kind, width, height, ext, st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute,
        st.wSecond,
    )
}

#[allow(clippy::too_many_arguments)]
fn format_save_filename_with_parts(
    template: &str,
    kind: &str,
    width: u32,
    height: u32,
    ext: &str,
    year: u16,
    month: u16,
    day: u16,
    hour: u16,
    min: u16,
    sec: u16,
) -> String {
    let tpl = if template.trim().is_empty() {
        default_filename_template()
    } else {
        template.trim().to_string()
    };
    let date_s = format!("{year:04}{month:02}{day:02}");
    let time_s = format!("{hour:02}{min:02}{sec:02}");
    let expanded = tpl
        .replace("{yyyyMMdd}", &date_s)
        .replace("{HHmmss}", &time_s)
        .replace("{w}", &width.to_string())
        .replace("{h}", &height.to_string())
        .replace("{kind}", kind);
    let sanitized: String = expanded
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let stem = sanitized.trim().trim_end_matches(['.', ' ']);
    let clean_stem = if stem.is_empty() { "FlashPin" } else { stem };
    let clean_ext = ext.trim().trim_start_matches('.');
    if clean_ext.is_empty() {
        clean_stem.to_string()
    } else {
        format!("{clean_stem}.{clean_ext}")
    }
}

/// Parses hotkey strings such as `"Ctrl+Alt+S"`, `"F1"`, `"Alt+A"`, `"Ctrl+Shift+O"`.
pub(crate) fn parse_hotkey(spec: &str) -> Result<(Modifiers, u32)> {
    let parts: Vec<&str> = spec
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if parts.is_empty() {
        bail!("hotkey specification is empty");
    }

    let mut mods = Modifiers {
        no_repeat: true,
        ..Default::default()
    };
    let mut key_token: Option<&str> = None;

    for part in parts {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods.ctrl = true,
            "alt" => mods.alt = true,
            "shift" => mods.shift = true,
            "win" | "super" => mods.win = true,
            _ => {
                if key_token.is_some() {
                    bail!("multiple primary keys in hotkey '{spec}'");
                }
                key_token = Some(part);
            }
        }
    }

    let token = key_token.ok_or_else(|| anyhow!("missing primary key in hotkey '{spec}'"))?;
    let vk = parse_virtual_key(token)?;
    Ok((mods, vk))
}

fn parse_virtual_key(token: &str) -> Result<u32> {
    let upper = token.trim().to_ascii_uppercase();
    if upper.len() == 1 {
        let ch = upper.as_bytes()[0];
        if ch.is_ascii_uppercase() || ch.is_ascii_digit() {
            return Ok(ch as u32);
        }
    }

    if let Some(num_str) = upper.strip_prefix('F') {
        if let Ok(n) = num_str.parse::<u32>() {
            if (1..=12).contains(&n) {
                return Ok(0x70 + (n - 1)); // VK_F1..VK_F12
            }
        }
    }

    match upper.as_str() {
        "PRINTSCREEN" | "PRTSC" | "SNAPSHOT" => Ok(0x2C),
        "SPACE" => Ok(0x20),
        _ => bail!("unsupported key '{token}' (use A-Z, 0-9, F1-F12, or PrintScreen)"),
    }
}

pub(crate) fn apply_auto_start(enabled: bool) -> Result<()> {
    let mut hkey = HKEY::default();
    let status = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run"),
            None,
            KEY_SET_VALUE,
            &mut hkey,
        )
    };
    if status != ERROR_SUCCESS {
        bail!("RegOpenKeyExW failed with error {}", status.0);
    }

    let res = if enabled {
        let exe = std::env::current_exe()?;
        let val = format!("\"{}\"", exe.display());
        let wide: Vec<u16> = val.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes =
            unsafe { std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2) };
        let err = unsafe { RegSetValueExW(hkey, w!("FlashPin"), None, REG_SZ, Some(bytes)) };
        let _ = unsafe { RegDeleteValueW(hkey, w!("PixPin-RS")) };
        if err != ERROR_SUCCESS {
            Err(anyhow!("RegSetValueExW failed with error {}", err.0))
        } else {
            Ok(())
        }
    } else {
        let _ = unsafe { RegDeleteValueW(hkey, w!("PixPin-RS")) };
        let err = unsafe { RegDeleteValueW(hkey, w!("FlashPin")) };
        if err != ERROR_SUCCESS && err != ERROR_FILE_NOT_FOUND {
            Err(anyhow!("RegDeleteValueW failed with error {}", err.0))
        } else {
            Ok(())
        }
    };

    unsafe {
        let _ = RegCloseKey(hkey);
    }
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_custom_hotkey_combinations() {
        let (m1, vk1) = parse_hotkey("Ctrl+Alt+S").unwrap();
        assert!(m1.ctrl && m1.alt && !m1.shift);
        assert_eq!(vk1, b'S' as u32);

        let (m2, vk2) = parse_hotkey("F1").unwrap();
        assert!(!m2.ctrl && !m2.alt);
        assert_eq!(vk2, 0x70);

        let (m3, vk3) = parse_hotkey("Ctrl+Shift+F12").unwrap();
        assert!(m3.ctrl && m3.shift);
        assert_eq!(vk3, 0x7B);

        assert!(parse_hotkey("Ctrl+Alt").is_err());
        assert!(parse_hotkey("").is_err());
    }

    #[test]
    fn config_json_roundtrip_in_temp() {
        let path =
            std::env::temp_dir().join(format!("flashpin_cfg_test_{}.json", std::process::id()));
        let cfg = AppConfig {
            snip_hotkey: "F1".to_string(),
            ocr_hotkey: "Alt+O".to_string(),
            pin_clipboard_hotkey: "F3".to_string(),
            toggle_pins_hotkey: "Shift+F3".to_string(),
            record_hotkey: "Ctrl+Alt+G".to_string(),
            ocr_engine: "paddle".to_string(),
            save_dir: r"C:\Temp\FlashPin".to_string(),
            auto_start: true,
            resident_ocr: false,
            capture_cursor: true,
            last_snip_rect: Some([10, 20, 300, 200]),
            record_format: "mp4".to_string(),
            record_highlight_clicks: true,
            translate_api_url: "https://api.example.com/v1/chat/completions".to_string(),
            translate_api_key: "sk-test".to_string(),
            translate_model: "gpt-4o-mini".to_string(),
            translate_target_lang: "简体中文".to_string(),
            ocr_fast_mode: true,
            ocr_use_gpu: true,
            translate_fast_mode: false,
            filename_template: default_filename_template(),
            play_capture_sound: false,
            show_capture_toast: false,
            record_system_audio: true,
            record_microphone: true,
            watermark_text: "内部资料 · {date}".to_string(),
            watermark_mode: "bottom_right".to_string(),
            watermark_opacity: 35,
            update_manifest_url: "https://example.com/latest.json".to_string(),
            auto_check_update: true,
        };
        cfg.save_to(&path).unwrap();
        let loaded = AppConfig::load_from(&path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert_eq!(loaded, cfg);
    }

    #[test]
    fn format_save_filename_expands_and_sanitizes() {
        let name = format_save_filename_with_parts(
            "FlashPin_{kind}:{yyyyMMdd}_{HHmmss}/{w}x{h}",
            "snip",
            1920,
            1080,
            "png",
            2026,
            12,
            8,
            9,
            5,
            3,
        );
        assert_eq!(name, "FlashPin_snip_20261208_090503_1920x1080.png");
    }

    #[test]
    fn migrates_legacy_pixpin_branding_on_load() {
        let path = std::env::temp_dir().join(format!(
            "flashpin_cfg_migrate_test_{}.json",
            std::process::id()
        ));
        let legacy_json = r#"{
            "save_dir": "C:\\Users\\demo\\Pictures\\pixpin-rs",
            "filename_template": "PixPin_{yyyyMMdd}_{HHmmss}_{w}x{h}"
        }"#;
        std::fs::write(&path, legacy_json).unwrap();
        let loaded = AppConfig::load_from(&path).unwrap();
        let _ = std::fs::remove_file(&path);

        assert_eq!(
            loaded.filename_template,
            "FlashPin_{yyyyMMdd}_{HHmmss}_{w}x{h}"
        );
        assert_eq!(loaded.save_dir, default_save_dir().display().to_string());
        assert!(loaded.show_capture_toast);
    }
}
