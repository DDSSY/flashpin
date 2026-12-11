use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use capture::{CapturedImage, Rect};
use ort::environment::Environment;
use ort::session::{builder::GraphOptimizationLevel, Session};
use ort::value::Tensor;
use serde::{Deserialize, Serialize};

use crate::ctc::{ctc_greedy_decode, preprocess_rec_batch, preprocess_rec_crop, rec_resized_width};
use crate::dbnet::{postprocess_det, preprocess_det, DbNetParams};
use crate::model::{OcrEngine, OcrError, OcrLine, OcrRect, OcrResult, Result};

static ORT_ENV: OnceLock<std::result::Result<Environment, String>> = OnceLock::new();

fn default_drop_score() -> f32 {
    0.5
}

fn default_true() -> bool {
    true
}

fn default_intra_threads() -> usize {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    (cores / 2).clamp(2, 6)
}

/// Configuration for offline high-accuracy PaddleOCR (PP-OCRv4/v5) via `ort` (`load-dynamic`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PaddleOnnxConfig {
    /// Path to `onnxruntime.dll` loaded dynamically at runtime.
    pub onnxruntime_dll: PathBuf,
    /// DBNet text detection model (`.onnx`).
    pub det_model: PathBuf,
    /// SVTR/CRNN text recognition model (`.onnx`).
    pub rec_model: PathBuf,
    /// Optional textline orientation classifier model (`.onnx`).
    pub cls_model: Option<PathBuf>,
    /// Optional character dictionary file; when `None`, reads RapidOCR's embedded `character` metadata.
    pub dict_path: Option<PathBuf>,
    /// DBNet threshold and unclip parameters.
    #[serde(default)]
    pub det_params: DbNetParams,
    /// Minimum mean line confidence score (`0.0..=1.0`) kept in results.
    #[serde(default = "default_drop_score")]
    pub drop_score: f32,
    /// Intra-op CPU thread count per ONNX Runtime session.
    #[serde(default = "default_intra_threads")]
    pub intra_threads: usize,
    /// Prefer Windows DirectML GPU execution provider, automatically falling back to CPU.
    #[serde(default = "default_true")]
    pub use_gpu: bool,
}

/// Returns the default directory where `FlashPin` stores ONNX Runtime DLLs and OCR models.
pub fn default_models_dir() -> Option<PathBuf> {
    candidate_models_dirs()
        .into_iter()
        .find(|p| p.is_dir())
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA").map(|local_app_data| {
                PathBuf::from(local_app_data)
                    .join("FlashPin")
                    .join("models")
            })
        })
}

fn candidate_models_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for env_name in ["FLASHPIN_OCR_MODELS_DIR", "PIXPIN_OCR_MODELS_DIR"] {
        if let Some(override_dir) = std::env::var_os(env_name) {
            if !override_dir.is_empty() {
                dirs.push(PathBuf::from(override_dir));
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(exe_dir) = exe.parent() {
            dirs.push(exe_dir.join("models"));
            dirs.push(exe_dir.to_path_buf());
        }
    }
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        let base = PathBuf::from(local_app_data);
        dirs.push(base.join("FlashPin").join("models"));
        // Backward-compatible fallback for installations upgraded from PixPin-RS.
        dirs.push(base.join("pixpin-rs").join("models"));
    }
    dirs
}

impl PaddleOnnxConfig {
    /// Discovers `onnxruntime.dll`, `det`, and `rec` ONNX models under `models_dir`
    /// (or prioritized portable / user locations when `None`).
    pub fn discover(models_dir: Option<&Path>) -> Option<Self> {
        let candidates = match models_dir {
            Some(explicit) => vec![explicit.to_path_buf()],
            None => candidate_models_dirs(),
        };

        for dir in candidates {
            if let Some(cfg) = Self::discover_in_dir(&dir) {
                return Some(cfg);
            }
        }
        None
    }

    fn discover_in_dir(dir: &Path) -> Option<Self> {
        if !dir.is_dir() {
            return None;
        }

        let onnxruntime_dll = first_existing(dir, &["onnxruntime.dll"]).or_else(|| {
            std::env::current_exe()
                .ok()
                .and_then(|exe| exe.parent().map(|p| p.join("onnxruntime.dll")))
                .filter(|p| p.is_file())
        })?;

        let det_model = first_existing(
            dir,
            &[
                "PP-OCRv6_det_small.onnx",
                "PP-OCRv6_det_medium.onnx",
                "PP-OCRv6_det_tiny.onnx",
                "ch_PP-OCRv5_det_mobile.onnx",
                "ch_PP-OCRv5_det_server.onnx",
                "ch_PP-OCRv4_det_infer.onnx",
                "det.onnx",
            ],
        )?;

        let rec_model = first_existing(
            dir,
            &[
                "PP-OCRv6_rec_small.onnx",
                "PP-OCRv6_rec_medium.onnx",
                "PP-OCRv6_rec_tiny.onnx",
                "ch_PP-OCRv5_rec_mobile.onnx",
                "ch_PP-OCRv5_rec_server.onnx",
                "ch_PP-OCRv4_rec_infer.onnx",
                "rec.onnx",
            ],
        )?;

        let cls_model = first_existing(
            dir,
            &[
                "ch_PP-LCNet_x0_25_textline_ori_cls_mobile.onnx",
                "ch_PP-LCNet_x1_0_textline_ori_cls_server.onnx",
                "cls.onnx",
            ],
        );

        let dict_path = first_existing(dir, &["ppocrv5_dict.txt", "ppocr_keys_v1.txt", "dict.txt"]);

        Some(Self {
            onnxruntime_dll,
            det_model,
            rec_model,
            cls_model,
            dict_path,
            det_params: DbNetParams::default(),
            drop_score: default_drop_score(),
            intra_threads: default_intra_threads(),
            use_gpu: true,
        })
    }
}

fn first_existing(dir: &Path, candidates: &[&str]) -> Option<PathBuf> {
    candidates
        .iter()
        .map(|name| dir.join(name))
        .find(|path| path.is_file())
}

/// Offline high-accuracy PaddleOCR (PP-OCRv4/v5) engine powered by ONNX Runtime (`ort`).
pub struct PaddleOnnxOcrEngine {
    config: PaddleOnnxConfig,
    active_ep: &'static str,
    det_session: Mutex<Session>,
    rec_session: Mutex<Session>,
    charset: Vec<String>,
}

impl PaddleOnnxOcrEngine {
    /// Dynamically loads `onnxruntime.dll`, creates DBNet + SVTR sessions, and loads the character dictionary.
    pub fn new(config: PaddleOnnxConfig) -> Result<Self> {
        let env = init_ort_env(&config.onnxruntime_dll)?;

        let threads = config.intra_threads.max(1);
        let (det_session, det_ep) = build_session(env, &config.det_model, threads, config.use_gpu)?;
        let (rec_session, rec_ep) = build_session(env, &config.rec_model, threads, config.use_gpu)?;
        let active_ep = if det_ep == "DirectML" && rec_ep == "DirectML" {
            "DirectML"
        } else {
            "CPU"
        };
        let charset = load_charset(&rec_session, config.dict_path.as_deref())?;

        Ok(Self {
            config,
            active_ep,
            det_session: Mutex::new(det_session),
            rec_session: Mutex::new(rec_session),
            charset,
        })
    }

    pub fn config(&self) -> &PaddleOnnxConfig {
        &self.config
    }

    pub fn active_ep(&self) -> &'static str {
        self.active_ep
    }

    pub fn charset_len(&self) -> usize {
        self.charset.len()
    }
}

impl OcrEngine for PaddleOnnxOcrEngine {
    fn name(&self) -> &str {
        "paddle-onnx-ocr"
    }

    fn recognize(&self, image: &CapturedImage) -> Result<OcrResult> {
        if image.width == 0 || image.height == 0 {
            return Err(OcrError::InvalidImage(
                "image has zero width or height".into(),
            ));
        }

        let (det_tensor_data, det_h, det_w, _, _) =
            preprocess_det(image, self.config.det_params.limit_side_len);
        let det_tensor = Tensor::from_array(([1usize, 3, det_h, det_w], det_tensor_data))
            .map_err(|e| OcrError::Runtime(format!("failed to create det tensor: {e}")))?;

        let boxes = {
            let mut det_sess = self
                .det_session
                .lock()
                .map_err(|_| OcrError::Runtime("det session mutex poisoned".into()))?;
            let outputs = det_sess
                .run(ort::inputs![det_tensor])
                .map_err(|e| OcrError::Runtime(format!("det inference failed: {e}")))?;
            let (shape, prob_map) = outputs[0]
                .try_extract_tensor::<f32>()
                .map_err(|e| OcrError::Runtime(format!("det output extract failed: {e}")))?;
            let (out_h, out_w) = match shape.len() {
                4 => (shape[2].max(0) as usize, shape[3].max(0) as usize),
                3 => (shape[1].max(0) as usize, shape[2].max(0) as usize),
                2 => (shape[0].max(0) as usize, shape[1].max(0) as usize),
                _ => (det_h, det_w),
            };
            postprocess_det(
                prob_map,
                out_w,
                out_h,
                image.width,
                image.height,
                &self.config.det_params,
            )
        };

        let mut cropped_items: Vec<(usize, OcrRect, CapturedImage, usize)> = Vec::new();
        for (orig_idx, rect) in boxes.into_iter().enumerate() {
            let Some(crop_rect) = clamp_crop_rect(rect, image.width, image.height) else {
                continue;
            };
            let crop = image
                .crop(crop_rect)
                .map_err(|e| OcrError::InvalidImage(e.to_string()))?;
            let resized_w = rec_resized_width(crop.width, crop.height);
            cropped_items.push((orig_idx, rect, crop, resized_w));
        }

        if cropped_items.is_empty() {
            return Ok(OcrResult {
                engine: self.name().to_string(),
                language: infer_model_tag(&self.config.rec_model).to_string(),
                angle_deg: None,
                text: String::new(),
                lines: Vec::new(),
            });
        }

        // Group similar widths together so batched recognition minimizes wasted padding.
        cropped_items.sort_by_key(|item| item.3);

        const REC_BATCH_SIZE: usize = 8;
        let mut decoded_lines: Vec<(usize, OcrLine)> = Vec::with_capacity(cropped_items.len());
        let mut rec_sess = self
            .rec_session
            .lock()
            .map_err(|_| OcrError::Runtime("rec session mutex poisoned".into()))?;

        for batch_chunk in cropped_items.chunks(REC_BATCH_SIZE) {
            if batch_chunk.len() > 1 {
                let crops: Vec<CapturedImage> = batch_chunk.iter().map(|it| it.2.clone()).collect();
                let (rec_data, rec_h, padded_w, resized_ws) = preprocess_rec_batch(&crops);
                if let Ok(rec_tensor) =
                    Tensor::from_array(([crops.len(), 3, rec_h, padded_w], rec_data))
                {
                    if let Ok(outputs) = rec_sess.run(ort::inputs![rec_tensor]) {
                        if let Ok((shape, logits)) = outputs[0].try_extract_tensor::<f32>() {
                            if shape.len() == 3 && shape[0] as usize == crops.len() {
                                let time_steps = shape[1].max(0) as usize;
                                let num_classes = shape[2].max(0) as usize;
                                let item_stride = time_steps.saturating_mul(num_classes);
                                if item_stride > 0 && logits.len() >= crops.len() * item_stride {
                                    for (b, item) in batch_chunk.iter().enumerate() {
                                        let slice = &logits[b * item_stride..(b + 1) * item_stride];
                                        let decoded = ctc_greedy_decode(
                                            slice,
                                            time_steps,
                                            num_classes,
                                            &self.charset,
                                            item.1,
                                            padded_w,
                                            resized_ws[b],
                                        );
                                        if !decoded.text.trim().is_empty()
                                            && decoded.score >= self.config.drop_score
                                        {
                                            decoded_lines.push((
                                                item.0,
                                                OcrLine {
                                                    text: decoded.text,
                                                    rect: item.1,
                                                    words: decoded.words,
                                                },
                                            ));
                                        }
                                    }
                                    continue;
                                }
                            }
                        }
                    }
                }
            }

            // Single-item path (also serves as transparent fallback if a custom model fixes batch=1).
            for &(orig_idx, rect, ref crop, resized_w) in batch_chunk {
                let (rec_data, rec_h, rec_w) = preprocess_rec_crop(crop);
                let rec_tensor = Tensor::from_array(([1usize, 3, rec_h, rec_w], rec_data))
                    .map_err(|e| OcrError::Runtime(format!("failed to create rec tensor: {e}")))?;

                let outputs = rec_sess
                    .run(ort::inputs![rec_tensor])
                    .map_err(|e| OcrError::Runtime(format!("rec inference failed: {e}")))?;
                let (shape, logits) = outputs[0]
                    .try_extract_tensor::<f32>()
                    .map_err(|e| OcrError::Runtime(format!("rec output extract failed: {e}")))?;

                let (time_steps, num_classes) = match shape.len() {
                    3 => (shape[1].max(0) as usize, shape[2].max(0) as usize),
                    2 => (shape[0].max(0) as usize, shape[1].max(0) as usize),
                    _ => {
                        return Err(OcrError::Runtime(format!(
                            "unexpected rec output tensor rank: {:?}",
                            shape
                        )));
                    }
                };

                let decoded = ctc_greedy_decode(
                    logits,
                    time_steps,
                    num_classes,
                    &self.charset,
                    rect,
                    rec_w,
                    resized_w,
                );
                if !decoded.text.trim().is_empty() && decoded.score >= self.config.drop_score {
                    decoded_lines.push((
                        orig_idx,
                        OcrLine {
                            text: decoded.text,
                            rect,
                            words: decoded.words,
                        },
                    ));
                }
            }
        }
        drop(rec_sess);

        decoded_lines.sort_by_key(|(orig_idx, _)| *orig_idx);
        let lines: Vec<OcrLine> = decoded_lines.into_iter().map(|(_, line)| line).collect();

        let text = lines
            .iter()
            .map(|l| l.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");

        Ok(OcrResult {
            engine: self.name().to_string(),
            language: infer_model_tag(&self.config.rec_model).to_string(),
            angle_deg: None,
            text,
            lines,
        })
    }
}

fn infer_model_tag(rec_model: &Path) -> &'static str {
    let name = rec_model
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if name.contains("pp-ocrv6") {
        "multilingual-ppocrv6"
    } else if name.contains("pp-ocrv5") {
        "zh-en-ppocrv5"
    } else if name.contains("pp-ocrv4") {
        "zh-en-ppocrv4"
    } else {
        "paddle-onnx"
    }
}

fn init_ort_env(dll_path: &Path) -> Result<&'static Environment> {
    if !dll_path.is_file() {
        return Err(OcrError::NotConfigured(format!(
            "onnxruntime.dll not found at {}",
            dll_path.display()
        )));
    }
    let res = ORT_ENV.get_or_init(|| {
        ort::init_from(dll_path)
            .map_err(|e| format!("failed to load {}: {e}", dll_path.display()))?
            .with_name("flashpin-ocr")
            .build()
            .map_err(|e| format!("failed to initialize ONNX Runtime environment: {e}"))
    });
    res.as_ref().map_err(|msg| OcrError::Runtime(msg.clone()))
}

fn build_session(
    env: &Environment,
    model_path: &Path,
    intra_threads: usize,
    use_gpu: bool,
) -> Result<(Session, &'static str)> {
    if !model_path.is_file() {
        return Err(OcrError::NotConfigured(format!(
            "ONNX model not found at {}",
            model_path.display()
        )));
    }
    if use_gpu {
        let dml_res: ort::Result<Session> = (|| {
            let mut builder = Session::builder(env)?
                .with_optimization_level(GraphOptimizationLevel::Level3)?
                .with_memory_pattern(false)?
                .with_parallel_execution(false)?
                .with_inter_threads(1)?
                .with_intra_threads(intra_threads)?
                .with_execution_providers([ort::ep::DirectML::default().build()])?;
            builder.commit_from_file(model_path)
        })();
        if let Ok(sess) = dml_res {
            return Ok((sess, "DirectML"));
        }
    }
    let res: ort::Result<Session> = (|| {
        let mut builder = Session::builder(env)?
            .with_optimization_level(GraphOptimizationLevel::Level3)?
            .with_parallel_execution(false)?
            .with_inter_threads(1)?
            .with_intra_threads(intra_threads)?;
        builder.commit_from_file(model_path)
    })();
    let sess = res
        .map_err(|e| OcrError::Runtime(format!("failed to load {}: {e}", model_path.display())))?;
    Ok((sess, "CPU"))
}

fn load_charset(rec_session: &Session, dict_path: Option<&Path>) -> Result<Vec<String>> {
    let raw = if let Some(path) = dict_path {
        std::fs::read_to_string(path)?
    } else {
        let meta = rec_session
            .metadata()
            .map_err(|e| OcrError::Runtime(format!("failed to read rec metadata: {e}")))?;
        meta.custom("character").ok_or_else(|| {
            OcrError::NotConfigured(
                "rec model lacks embedded 'character' metadata and no dict_path was provided"
                    .into(),
            )
        })?
    };

    let mut lines: Vec<String> = raw
        .split('\n')
        .map(|s| s.strip_suffix('\r').unwrap_or(s).to_string())
        .collect();
    // Preserve valid whitespace token lines (" "), dropping only trailing newline artifact(s).
    while lines.last().is_some_and(String::is_empty) {
        lines.pop();
    }
    if lines.is_empty() {
        return Err(OcrError::NotConfigured(
            "OCR character dictionary is empty".into(),
        ));
    }
    Ok(lines)
}

fn clamp_crop_rect(rect: OcrRect, img_w: u32, img_h: u32) -> Option<Rect> {
    if img_w == 0 || img_h == 0 {
        return None;
    }
    let x0 = (rect.x.floor() as i32).clamp(0, img_w as i32 - 1);
    let y0 = (rect.y.floor() as i32).clamp(0, img_h as i32 - 1);
    let x1 = (rect.x + rect.width).ceil() as i32;
    let y1 = (rect.y + rect.height).ceil() as i32;
    let x1 = x1.clamp(x0 + 1, img_w as i32);
    let y1 = y1.clamp(y0 + 1, img_h as i32);
    Some(Rect::new(x0, y0, x1 - x0, y1 - y0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_models_dir_returns_none_when_empty() {
        let dir = std::env::temp_dir().join(format!("pixpin_empty_models_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        assert!(PaddleOnnxConfig::discover(Some(&dir)).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
