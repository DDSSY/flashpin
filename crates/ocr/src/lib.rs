pub mod ctc;
pub mod dbnet;
pub mod model;
pub mod paddle;
pub mod postprocess;
pub mod qr;
pub mod redact;
pub mod windows_ocr;

pub use dbnet::DbNetParams;
pub use model::{OcrEngine, OcrError, OcrLine, OcrRect, OcrResult, OcrWord, Result};
pub use paddle::{default_models_dir, PaddleOnnxConfig, PaddleOnnxOcrEngine};
pub use postprocess::{clean_cjk_spacing, format_ocr_paragraphs, format_ocr_table_tsv};
pub use qr::detect_qr_codes;
pub use redact::{detect_sensitive_boxes, SensitiveKind, SensitiveMatch};
pub use windows_ocr::{available_languages, WindowsOcrEngine};
