use capture::CapturedImage;
use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Bounding rectangle in image pixel coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct OcrRect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

/// Word/token recognized by an OCR engine with its bounding box.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OcrWord {
    pub text: String,
    pub rect: OcrRect,
}

/// Line of text recognized by an OCR engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OcrLine {
    pub text: String,
    pub rect: OcrRect,
    pub words: Vec<OcrWord>,
}

/// Complete OCR output including full cleaned text and line/word bounding boxes
/// (supporting future PixPin-style drag-to-select text on screenshots and pin windows).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OcrResult {
    pub engine: String,
    pub language: String,
    pub angle_deg: Option<f64>,
    pub text: String,
    pub lines: Vec<OcrLine>,
}

#[derive(Debug, Error)]
pub enum OcrError {
    #[error("OCR engine not configured: {0}")]
    NotConfigured(String),
    #[error("OCR language not available: {0}")]
    LanguageUnavailable(String),
    #[error("invalid image for OCR: {0}")]
    InvalidImage(String),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("OCR runtime error: {0}")]
    Runtime(String),
    #[error("windows API error: {0}")]
    Windows(#[from] windows::core::Error),
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, OcrError>;

/// Unified OCR engine abstraction so Windows built-in OCR and offline PaddleOCR ONNX
/// can be swapped or combined seamlessly.
pub trait OcrEngine: Send + Sync {
    fn name(&self) -> &str;
    fn recognize(&self, image: &CapturedImage) -> Result<OcrResult>;
}
