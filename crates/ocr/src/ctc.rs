use capture::CapturedImage;
use image::{
    imageops::{self, FilterType},
    ImageBuffer, Rgba,
};

use crate::model::{OcrRect, OcrWord};

/// Fixed input height required by PP-OCRv4/v5 SVTR/CRNN text recognition models.
pub const REC_IMG_HEIGHT: u32 = 48;
const REC_MIN_WIDTH: u32 = 320;
const REC_MAX_WIDTH: u32 = 2048;

/// Computes the resized width (before padding to `REC_MIN_WIDTH`) for a cropped text line.
pub fn rec_resized_width(orig_w: u32, orig_h: u32) -> usize {
    let (w, h) = if (orig_h as f32) > (orig_w as f32) * 1.5 {
        (orig_h.max(1), orig_w.max(1))
    } else {
        (orig_w.max(1), orig_h.max(1))
    };
    ((REC_IMG_HEIGHT as f32 * w as f32 / h as f32).ceil() as u32).clamp(1, REC_MAX_WIDTH) as usize
}

/// Preprocesses a cropped text line into NCHW `[1, 3, 48, padded_w]` normalized BGR floats.
pub fn preprocess_rec_crop(crop: &CapturedImage) -> (Vec<f32>, usize, usize) {
    let src = ImageBuffer::<Rgba<u8>, _>::from_raw(crop.width, crop.height, crop.bgra.as_slice())
        .expect("CapturedImage invariants guarantee buffer size matches width*height*4");

    let vertical = (crop.height as f32) > (crop.width as f32) * 1.5;
    let (ow, oh) = if vertical {
        (crop.height.max(1), crop.width.max(1))
    } else {
        (crop.width.max(1), crop.height.max(1))
    };
    let resized_w =
        ((REC_IMG_HEIGHT as f32 * ow as f32 / oh as f32).ceil() as u32).clamp(1, REC_MAX_WIDTH);
    let padded_w = resized_w.max(REC_MIN_WIDTH) as usize;

    let resized = if vertical {
        let rotated = imageops::rotate270(&src);
        imageops::resize(&rotated, resized_w, REC_IMG_HEIGHT, FilterType::Triangle)
    } else {
        imageops::resize(&src, resized_w, REC_IMG_HEIGHT, FilterType::Triangle)
    };
    let raw = resized.as_raw();

    let h = REC_IMG_HEIGHT as usize;
    let plane = h * padded_w;
    let mut tensor = vec![0.0_f32; 3 * plane];
    let (ch0, rest) = tensor.split_at_mut(plane);
    let (ch1, ch2) = rest.split_at_mut(plane);

    let rw = resized_w as usize;
    for y in 0..h {
        let row_out = y * padded_w;
        let row_in = y * rw * 4;
        for x in 0..rw {
            let p = row_in + x * 4;
            let out_idx = row_out + x;
            // CapturedImage stores BGRA; channels 0, 1, 2 are B, G, R.
            ch0[out_idx] = (raw[p] as f32 / 255.0 - 0.5) / 0.5;
            ch1[out_idx] = (raw[p + 1] as f32 / 255.0 - 0.5) / 0.5;
            ch2[out_idx] = (raw[p + 2] as f32 / 255.0 - 0.5) / 0.5;
        }
    }

    (tensor, h, padded_w)
}

/// Preprocesses a batch of cropped text lines into contiguous NCHW `[B, 3, 48, padded_w]`
/// zero-padded normalized BGR floats plus each item's unpadded `resized_w`.
pub fn preprocess_rec_batch(crops: &[CapturedImage]) -> (Vec<f32>, usize, usize, Vec<usize>) {
    let h = REC_IMG_HEIGHT as usize;
    if crops.is_empty() {
        return (Vec::new(), h, REC_MIN_WIDTH as usize, Vec::new());
    }

    let mut resized_imgs = Vec::with_capacity(crops.len());
    let mut resized_ws = Vec::with_capacity(crops.len());
    let mut max_rw = REC_MIN_WIDTH as usize;

    for crop in crops {
        let src =
            ImageBuffer::<Rgba<u8>, _>::from_raw(crop.width, crop.height, crop.bgra.as_slice())
                .expect("CapturedImage invariants guarantee buffer size matches width*height*4");

        let vertical = (crop.height as f32) > (crop.width as f32) * 1.5;
        let (ow, oh) = if vertical {
            (crop.height.max(1), crop.width.max(1))
        } else {
            (crop.width.max(1), crop.height.max(1))
        };
        let resized_w =
            ((REC_IMG_HEIGHT as f32 * ow as f32 / oh as f32).ceil() as u32).clamp(1, REC_MAX_WIDTH);
        max_rw = max_rw.max(resized_w as usize);
        resized_ws.push(resized_w as usize);

        let resized = if vertical {
            let rotated = imageops::rotate270(&src);
            imageops::resize(&rotated, resized_w, REC_IMG_HEIGHT, FilterType::Triangle)
        } else {
            imageops::resize(&src, resized_w, REC_IMG_HEIGHT, FilterType::Triangle)
        };
        resized_imgs.push(resized);
    }

    let padded_w = max_rw;
    let plane = h * padded_w;
    let item_stride = 3 * plane;
    let mut tensor = vec![0.0_f32; crops.len() * item_stride];

    for (b, (resized, &rw)) in resized_imgs.iter().zip(resized_ws.iter()).enumerate() {
        let raw = resized.as_raw();
        let item_slice = &mut tensor[b * item_stride..(b + 1) * item_stride];
        let (ch0, rest) = item_slice.split_at_mut(plane);
        let (ch1, ch2) = rest.split_at_mut(plane);

        for y in 0..h {
            let row_out = y * padded_w;
            let row_in = y * rw * 4;
            for x in 0..rw {
                let p = row_in + x * 4;
                let out_idx = row_out + x;
                // CapturedImage stores BGRA; channels 0, 1, 2 are B, G, R.
                ch0[out_idx] = (raw[p] as f32 / 255.0 - 0.5) / 0.5;
                ch1[out_idx] = (raw[p + 1] as f32 / 255.0 - 0.5) / 0.5;
                ch2[out_idx] = (raw[p + 2] as f32 / 255.0 - 0.5) / 0.5;
            }
        }
    }

    (tensor, h, padded_w, resized_ws)
}

/// Decoded single text line from CTC logits/probabilities.
#[derive(Debug, Clone, PartialEq)]
pub struct DecodedLine {
    pub text: String,
    pub score: f32,
    pub words: Vec<OcrWord>,
}

/// Performs greedy CTC decoding over `[time_steps, num_classes]` and projects word bounding boxes onto `line_rect`.
pub fn ctc_greedy_decode(
    logits: &[f32],
    time_steps: usize,
    num_classes: usize,
    charset: &[String],
    line_rect: OcrRect,
    padded_w: usize,
    resized_w: usize,
) -> DecodedLine {
    if time_steps == 0 || num_classes <= 1 || logits.len() < time_steps * num_classes {
        return DecodedLine {
            text: String::new(),
            score: 0.0,
            words: Vec::new(),
        };
    }

    let mut emitted: Vec<(&str, usize, f32)> = Vec::new();
    let mut prev_idx = 0_usize;

    for t in 0..time_steps {
        let row = &logits[t * num_classes..(t + 1) * num_classes];
        let (best_idx, best_val) = argmax_and_prob(row);
        if best_idx != 0 && best_idx != prev_idx {
            if let Some(ch) = lookup_token(best_idx, num_classes, charset) {
                emitted.push((ch, t, best_val));
            }
        }
        prev_idx = best_idx;
    }

    if emitted.is_empty() {
        return DecodedLine {
            text: String::new(),
            score: 0.0,
            words: Vec::new(),
        };
    }

    let mut text = String::new();
    let mut score_sum = 0.0_f32;
    for (ch, _, prob) in &emitted {
        text.push_str(ch);
        score_sum += *prob;
    }
    let score = score_sum / emitted.len() as f32;

    let words = build_word_boxes(&emitted, line_rect, time_steps, padded_w, resized_w);
    DecodedLine { text, score, words }
}

fn lookup_token(idx: usize, num_classes: usize, charset: &[String]) -> Option<&str> {
    if idx == 0 {
        return None;
    }
    let pos = idx - 1;
    if let Some(tok) = charset.get(pos) {
        return Some(tok.as_str());
    }
    if charset.len() + 2 == num_classes && idx == charset.len() + 1 {
        return Some(" ");
    }
    None
}

fn argmax_and_prob(row: &[f32]) -> (usize, f32) {
    let mut best_idx = 0_usize;
    let mut best_val = f32::NEG_INFINITY;
    let mut sum = 0.0_f32;
    let mut all_unit = true;

    for (i, &v) in row.iter().enumerate() {
        if v < -1e-4 || v > 1.0 + 1e-4 {
            all_unit = false;
        }
        sum += v;
        if v > best_val {
            best_val = v;
            best_idx = i;
        }
    }

    // RapidOCR / PaddleOCR ONNX rec models end with Softmax; handle raw logits if encountered.
    if all_unit && (sum - 1.0).abs() < 0.05 {
        (best_idx, best_val.clamp(0.0, 1.0))
    } else {
        let mut exp_sum = 0.0_f32;
        for &v in row {
            exp_sum += (v - best_val).exp();
        }
        let prob = if exp_sum > 0.0 { 1.0 / exp_sum } else { 0.0 };
        (best_idx, prob)
    }
}

fn build_word_boxes(
    emitted: &[(&str, usize, f32)],
    line_rect: OcrRect,
    time_steps: usize,
    padded_w: usize,
    resized_w: usize,
) -> Vec<OcrWord> {
    let valid_frac = (resized_w.max(1) as f32 / padded_w.max(1) as f32).clamp(0.01, 1.0);
    let effective_steps = (time_steps as f32 * valid_frac).max(1.0);
    let step_px = line_rect.width / effective_steps;

    let step_to_x = |step: usize| -> f32 {
        let rel = (step as f32) / effective_steps;
        line_rect.x + line_rect.width * rel.clamp(0.0, 1.0)
    };

    let mut words = Vec::new();
    let mut current_text = String::new();
    let mut start_step = 0_usize;
    let mut end_step = 0_usize;

    for &(tok, step, _) in emitted {
        let is_space = tok.trim().is_empty();
        let is_ascii_word_char = tok.len() == 1 && !is_space && tok.is_ascii();

        if is_space {
            if !current_text.is_empty() {
                push_word(
                    &mut words,
                    std::mem::take(&mut current_text),
                    start_step,
                    end_step,
                    step_px,
                    &step_to_x,
                    line_rect,
                );
            }
            continue;
        }

        if is_ascii_word_char {
            if current_text.is_empty() {
                start_step = step;
            }
            end_step = step;
            current_text.push_str(tok);
        } else {
            if !current_text.is_empty() {
                push_word(
                    &mut words,
                    std::mem::take(&mut current_text),
                    start_step,
                    end_step,
                    step_px,
                    &step_to_x,
                    line_rect,
                );
            }
            push_word(
                &mut words,
                tok.to_string(),
                step,
                step,
                step_px,
                &step_to_x,
                line_rect,
            );
        }
    }

    if !current_text.is_empty() {
        push_word(
            &mut words,
            current_text,
            start_step,
            end_step,
            step_px,
            &step_to_x,
            line_rect,
        );
    }

    words
}

fn push_word(
    words: &mut Vec<OcrWord>,
    text: String,
    start_step: usize,
    end_step: usize,
    step_px: f32,
    step_to_x: &impl Fn(usize) -> f32,
    line_rect: OcrRect,
) {
    let x0 = step_to_x(start_step);
    let x1 = (step_to_x(end_step + 1) + step_px * 0.2).min(line_rect.x + line_rect.width);
    words.push(OcrWord {
        text,
        rect: OcrRect {
            x: x0,
            y: line_rect.y,
            width: (x1 - x0).max(step_px.max(1.0)),
            height: line_rect.height,
        },
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctc_decode_collapses_blanks_and_duplicates() {
        // Charset: 1="中", 2="文", 3="a", 4="b", blank=0
        let charset = vec!["中".into(), "文".into(), "a".into(), "b".into()];
        let num_classes = 5;
        // Steps: [1, 1, 0, 2, 0, 3, 3, 4] -> "中文ab"
        let seq = [1, 1, 0, 2, 0, 3, 3, 4];
        let mut probs = vec![0.0_f32; seq.len() * num_classes];
        for (t, &idx) in seq.iter().enumerate() {
            probs[t * num_classes + idx] = 0.96;
            probs[t * num_classes + ((idx + 1) % num_classes)] = 0.04;
        }

        let rect = OcrRect {
            x: 10.0,
            y: 20.0,
            width: 160.0,
            height: 24.0,
        };
        let decoded = ctc_greedy_decode(&probs, seq.len(), num_classes, &charset, rect, 320, 160);
        assert_eq!(decoded.text, "中文ab");
        assert!((decoded.score - 0.96).abs() < 1e-4);
        assert_eq!(decoded.words.len(), 3); // "中", "文", "ab"
        assert_eq!(decoded.words[2].text, "ab");
    }

    #[test]
    fn ctc_decode_handles_space_char_and_word_boxes() {
        // Charset has 2 tokens ("h", "i"), num_classes = 4 => idx 3 is trailing space.
        let charset = vec!["h".into(), "i".into()];
        let num_classes = 4;
        let seq = [1, 2, 3, 2, 1]; // "hi ih"
        let mut probs = vec![0.0_f32; seq.len() * num_classes];
        for (t, &idx) in seq.iter().enumerate() {
            probs[t * num_classes + idx] = 1.0;
        }

        let rect = OcrRect {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 20.0,
        };
        let decoded = ctc_greedy_decode(&probs, seq.len(), num_classes, &charset, rect, 320, 320);
        assert_eq!(decoded.text, "hi ih");
        assert_eq!(decoded.words.len(), 2);
        assert_eq!(decoded.words[0].text, "hi");
        assert_eq!(decoded.words[1].text, "ih");
        assert!(decoded.words[0].rect.x < decoded.words[1].rect.x);
    }

    #[test]
    fn preprocess_rec_batch_packs_variable_widths_cleanly() {
        let c1 = CapturedImage::new_filled(120, 24, [255, 255, 255, 255]).unwrap();
        let c2 = CapturedImage::new_filled(300, 24, [0, 128, 255, 255]).unwrap();
        let (tensor, h, padded_w, rws) = preprocess_rec_batch(&[c1, c2]);
        assert_eq!(h, 48);
        assert_eq!(rws, vec![240, 600]);
        assert_eq!(padded_w, 600);
        assert_eq!(tensor.len(), 2 * 3 * 48 * 600);
        // Right-padding region for narrower item 0 stays 0.0.
        assert_eq!(tensor[599], 0.0);
    }
}
