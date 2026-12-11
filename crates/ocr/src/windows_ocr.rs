use capture::CapturedImage;
use windows::core::HSTRING;
use windows::Globalization::Language;
use windows::Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine as WinRtOcrEngine;
use windows::Security::Cryptography::CryptographicBuffer;
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};

use crate::model::{OcrEngine, OcrError, OcrLine, OcrRect, OcrResult, OcrWord, Result};
use crate::postprocess::clean_cjk_spacing;

fn ensure_com_initialized() -> Result<()> {
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if hr.is_err() && hr != RPC_E_CHANGED_MODE {
        hr.ok()?;
    }
    Ok(())
}

/// Lists OCR recognizer language tags installed on this Windows machine (e.g., `["zh-Hans-CN"]`).
pub fn available_languages() -> Result<Vec<String>> {
    ensure_com_initialized()?;
    let langs = WinRtOcrEngine::AvailableRecognizerLanguages()?;
    let mut out = Vec::with_capacity(langs.Size()? as usize);
    for lang in langs {
        out.push(lang.LanguageTag()?.to_string_lossy());
    }
    Ok(out)
}

/// Windows 10/11 built-in WinRT OCR (`Windows.Media.Ocr`).
pub struct WindowsOcrEngine {
    language_tag: String,
    engine: WinRtOcrEngine,
}

impl WindowsOcrEngine {
    /// Creates an OCR engine using the user's Windows profile languages, or an explicit BCP-47 language tag
    /// (e.g. `"zh-Hans-CN"`, `"en-US"`).
    pub fn new(language: Option<&str>) -> Result<Self> {
        ensure_com_initialized()?;
        let engine = match language {
            Some(tag) => {
                let lang = Language::CreateLanguage(&HSTRING::from(tag))?;
                if !WinRtOcrEngine::IsLanguageSupported(&lang)? {
                    return Err(OcrError::LanguageUnavailable(tag.to_string()));
                }
                WinRtOcrEngine::TryCreateFromLanguage(&lang)?
            }
            None => WinRtOcrEngine::TryCreateFromUserProfileLanguages()?,
        };

        let resolved_tag = engine
            .RecognizerLanguage()
            .and_then(|l| l.LanguageTag())
            .map(|h| h.to_string_lossy())
            .unwrap_or_else(|_| language.unwrap_or("profile-default").to_string());

        Ok(Self {
            language_tag: resolved_tag,
            engine,
        })
    }

    pub fn language_tag(&self) -> &str {
        &self.language_tag
    }
}

impl OcrEngine for WindowsOcrEngine {
    fn name(&self) -> &str {
        "windows-media-ocr"
    }

    fn recognize(&self, image: &CapturedImage) -> Result<OcrResult> {
        if image.width == 0 || image.height == 0 {
            return Err(OcrError::InvalidImage(
                "cannot run OCR on empty image".into(),
            ));
        }

        let max_dim = WinRtOcrEngine::MaxImageDimension()?;
        if image.width > max_dim || image.height > max_dim {
            return Err(OcrError::InvalidImage(format!(
                "image {}x{} exceeds Windows OCR max dimension {}",
                image.width, image.height, max_dim
            )));
        }

        let buffer = CryptographicBuffer::CreateFromByteArray(&image.bgra)?;
        let bitmap = SoftwareBitmap::CreateCopyWithAlphaFromBuffer(
            &buffer,
            BitmapPixelFormat::Bgra8,
            image.width as i32,
            image.height as i32,
            BitmapAlphaMode::Premultiplied,
        )?;

        let winrt_result = self.engine.RecognizeAsync(&bitmap)?.join()?;
        let angle_deg = winrt_result
            .TextAngle()
            .ok()
            .and_then(|opt| opt.Value().ok());

        let winrt_lines = winrt_result.Lines()?;
        let mut lines = Vec::with_capacity(winrt_lines.Size()? as usize);
        let mut full_lines_text = Vec::with_capacity(winrt_lines.Size()? as usize);

        for line in winrt_lines {
            let raw_line_text = line.Text()?.to_string_lossy();
            let cleaned_line = clean_cjk_spacing(&raw_line_text);
            full_lines_text.push(cleaned_line.clone());

            let winrt_words = line.Words()?;
            let mut words = Vec::with_capacity(winrt_words.Size()? as usize);
            let mut min_x = f32::MAX;
            let mut min_y = f32::MAX;
            let mut max_r = f32::MIN;
            let mut max_b = f32::MIN;

            for word in winrt_words {
                let wr = word.BoundingRect()?;
                min_x = min_x.min(wr.X);
                min_y = min_y.min(wr.Y);
                max_r = max_r.max(wr.X + wr.Width);
                max_b = max_b.max(wr.Y + wr.Height);
                words.push(OcrWord {
                    text: word.Text()?.to_string_lossy(),
                    rect: OcrRect {
                        x: wr.X,
                        y: wr.Y,
                        width: wr.Width,
                        height: wr.Height,
                    },
                });
            }

            let line_rect = if words.is_empty() {
                OcrRect {
                    x: 0.0,
                    y: 0.0,
                    width: 0.0,
                    height: 0.0,
                }
            } else {
                OcrRect {
                    x: min_x,
                    y: min_y,
                    width: (max_r - min_x).max(0.0),
                    height: (max_b - min_y).max(0.0),
                }
            };

            lines.push(OcrLine {
                text: cleaned_line,
                rect: line_rect,
                words,
            });
        }

        let text = full_lines_text.join("\n");

        Ok(OcrResult {
            engine: self.name().to_string(),
            language: self.language_tag.clone(),
            angle_deg,
            text,
            lines,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::OcrResult;

    #[test]
    fn lists_installed_windows_ocr_languages() {
        let langs = available_languages().expect("available_languages failed");
        assert!(
            !langs.is_empty(),
            "expected at least one Windows OCR language"
        );
    }

    #[test]
    fn ocr_result_serializes_cleanly() {
        let res = OcrResult {
            engine: "windows-media-ocr".into(),
            language: "zh-Hans-CN".into(),
            angle_deg: Some(0.0),
            text: "测试".into(),
            lines: vec![OcrLine {
                text: "测试".into(),
                rect: OcrRect {
                    x: 1.0,
                    y: 2.0,
                    width: 20.0,
                    height: 10.0,
                },
                words: vec![OcrWord {
                    text: "测试".into(),
                    rect: OcrRect {
                        x: 1.0,
                        y: 2.0,
                        width: 20.0,
                        height: 10.0,
                    },
                }],
            }],
        };
        let json = serde_json::to_string(&res).unwrap();
        assert!(json.contains("zh-Hans-CN"));
    }
}
