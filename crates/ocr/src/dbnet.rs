use std::collections::VecDeque;

use capture::CapturedImage;
use image::{
    imageops::{self, FilterType},
    ImageBuffer, Rgba,
};
use serde::{Deserialize, Serialize};

use crate::model::OcrRect;

const IMAGENET_MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const IMAGENET_STD: [f32; 3] = [0.229, 0.224, 0.225];

/// Parameters controlling DBNet text detection preprocessing and postprocessing.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DbNetParams {
    pub limit_side_len: u32,
    pub thresh: f32,
    pub box_thresh: f32,
    pub unclip_ratio: f32,
    pub min_box_size: u32,
}

impl Default for DbNetParams {
    fn default() -> Self {
        Self {
            limit_side_len: 1280,
            thresh: 0.3,
            box_thresh: 0.5,
            unclip_ratio: 1.6,
            min_box_size: 3,
        }
    }
}

/// Computes `(det_w, det_h)` rounded to multiples of 32 while keeping aspect ratio.
pub fn compute_det_dimensions(orig_w: u32, orig_h: u32, limit_side_len: u32) -> (usize, usize) {
    let max_side = orig_w.max(orig_h).max(1) as f32;
    let ratio = if limit_side_len > 0 && max_side > limit_side_len as f32 {
        limit_side_len as f32 / max_side
    } else {
        1.0
    };

    let round32 = |val: f32| -> usize {
        let rounded = ((val / 32.0).round() as usize) * 32;
        rounded.max(32)
    };

    let det_w = round32(orig_w as f32 * ratio);
    let det_h = round32(orig_h as f32 * ratio);
    (det_w, det_h)
}

/// Resizes `image` to multiples of 32 and returns `(nchw_bgr, det_h, det_w, ratio_x, ratio_y)`.
pub fn preprocess_det(
    image: &CapturedImage,
    limit_side_len: u32,
) -> (Vec<f32>, usize, usize, f32, f32) {
    let (det_w, det_h) = compute_det_dimensions(image.width, image.height, limit_side_len);
    let src =
        ImageBuffer::<Rgba<u8>, _>::from_raw(image.width, image.height, image.bgra.as_slice())
            .expect("CapturedImage invariants guarantee buffer size matches width*height*4");
    let resized = imageops::resize(&src, det_w as u32, det_h as u32, FilterType::Triangle);
    let raw = resized.as_raw();

    let plane = det_h * det_w;
    let mut tensor = vec![0.0_f32; 3 * plane];
    let (ch0, rest) = tensor.split_at_mut(plane);
    let (ch1, ch2) = rest.split_at_mut(plane);

    for (idx, px) in raw.as_chunks::<4>().0.iter().enumerate() {
        // CapturedImage stores BGRA; channels 0, 1, 2 are B, G, R.
        ch0[idx] = (px[0] as f32 / 255.0 - IMAGENET_MEAN[0]) / IMAGENET_STD[0];
        ch1[idx] = (px[1] as f32 / 255.0 - IMAGENET_MEAN[1]) / IMAGENET_STD[1];
        ch2[idx] = (px[2] as f32 / 255.0 - IMAGENET_MEAN[2]) / IMAGENET_STD[2];
    }

    let ratio_x = image.width as f32 / det_w as f32;
    let ratio_y = image.height as f32 / det_h as f32;
    (tensor, det_h, det_w, ratio_x, ratio_y)
}

/// Extracts and reading-order-sorts text bounding boxes from a DBNet `[det_h * det_w]` probability map.
pub fn postprocess_det(
    prob_map: &[f32],
    det_w: usize,
    det_h: usize,
    orig_w: u32,
    orig_h: u32,
    params: &DbNetParams,
) -> Vec<OcrRect> {
    let expected = det_w.saturating_mul(det_h);
    if expected == 0 || prob_map.len() < expected || orig_w == 0 || orig_h == 0 {
        return Vec::new();
    }

    let mut visited = vec![false; expected];
    let mut queue = VecDeque::new();
    let mut boxes = Vec::new();

    let ratio_x = orig_w as f32 / det_w as f32;
    let ratio_y = orig_h as f32 / det_h as f32;

    for start_y in 0..det_h {
        for start_x in 0..det_w {
            let start_idx = start_y * det_w + start_x;
            if visited[start_idx] || prob_map[start_idx] <= params.thresh {
                continue;
            }

            visited[start_idx] = true;
            queue.push_back((start_x, start_y));

            let mut min_x = start_x;
            let mut max_x = start_x;
            let mut min_y = start_y;
            let mut max_y = start_y;

            while let Some((cx, cy)) = queue.pop_front() {
                min_x = min_x.min(cx);
                max_x = max_x.max(cx);
                min_y = min_y.min(cy);
                max_y = max_y.max(cy);

                let y_lo = cy.saturating_sub(1);
                let y_hi = (cy + 1).min(det_h - 1);
                let x_lo = cx.saturating_sub(1);
                let x_hi = (cx + 1).min(det_w - 1);

                for ny in y_lo..=y_hi {
                    for nx in x_lo..=x_hi {
                        let nidx = ny * det_w + nx;
                        if !visited[nidx] && prob_map[nidx] > params.thresh {
                            visited[nidx] = true;
                            queue.push_back((nx, ny));
                        }
                    }
                }
            }

            let box_w = (max_x - min_x + 1) as u32;
            let box_h = (max_y - min_y + 1) as u32;
            if box_w < params.min_box_size || box_h < params.min_box_size {
                continue;
            }

            let mean_score = box_score_fast(prob_map, det_w, min_x, min_y, max_x, max_y);
            if mean_score < params.box_thresh {
                continue;
            }

            // DBNet Vatti unclip offset approximation on axis-aligned bounding boxes.
            let w_f = box_w as f32;
            let h_f = box_h as f32;
            let perimeter = 2.0 * (w_f + h_f);
            let expand = if perimeter > 0.0 {
                (w_f * h_f * params.unclip_ratio) / perimeter
            } else {
                0.0
            };

            let ux0 = ((min_x as f32) - expand).max(0.0);
            let uy0 = ((min_y as f32) - expand).max(0.0);
            let ux1 = ((max_x as f32 + 1.0) + expand).min(det_w as f32);
            let uy1 = ((max_y as f32 + 1.0) + expand).min(det_h as f32);

            let sx0 = (ux0 * ratio_x).clamp(0.0, orig_w as f32);
            let sy0 = (uy0 * ratio_y).clamp(0.0, orig_h as f32);
            let sx1 = (ux1 * ratio_x).clamp(0.0, orig_w as f32);
            let sy1 = (uy1 * ratio_y).clamp(0.0, orig_h as f32);

            let sw = sx1 - sx0;
            let sh = sy1 - sy0;
            if sw >= 4.0 && sh >= 4.0 {
                boxes.push(OcrRect {
                    x: sx0,
                    y: sy0,
                    width: sw,
                    height: sh,
                });
            }
        }
    }

    sort_boxes_reading_order(&mut boxes);
    boxes
}

fn box_score_fast(
    prob_map: &[f32],
    det_w: usize,
    min_x: usize,
    min_y: usize,
    max_x: usize,
    max_y: usize,
) -> f32 {
    let mut sum = 0.0_f32;
    let mut count = 0_usize;
    for y in min_y..=max_y {
        let row = &prob_map[y * det_w + min_x..=y * det_w + max_x];
        for &v in row {
            sum += v;
        }
        count += row.len();
    }
    if count == 0 {
        0.0
    } else {
        sum / count as f32
    }
}

fn sort_boxes_reading_order(boxes: &mut [OcrRect]) {
    boxes.sort_by(|a, b| a.y.total_cmp(&b.y).then_with(|| a.x.total_cmp(&b.x)));

    for i in 1..boxes.len() {
        let mut j = i;
        while j > 0 {
            let line_tol = 10.0_f32.max(0.4 * boxes[j - 1].height.min(boxes[j].height));
            if (boxes[j].y - boxes[j - 1].y).abs() < line_tol && boxes[j].x < boxes[j - 1].x {
                boxes.swap(j, j - 1);
                j -= 1;
            } else {
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preprocess_dimensions_are_multiples_of_32() {
        let img = CapturedImage::new_filled(1920, 1080, [128, 64, 32, 255]).unwrap();
        let (tensor, det_h, det_w, ratio_x, ratio_y) = preprocess_det(&img, 1600);

        assert_eq!(det_w % 32, 0);
        assert_eq!(det_h % 32, 0);
        assert!(det_w <= 1600 && det_h <= 1600);
        assert_eq!(tensor.len(), 3 * det_h * det_w);
        assert!(ratio_x > 1.0 && ratio_y > 1.0);
    }

    #[test]
    fn postprocess_extracts_and_sorts_two_text_regions() {
        let det_w = 128;
        let det_h = 128;
        let mut prob = vec![0.0_f32; det_w * det_h];

        // Paint two same-row regions slightly offset in Y (right one has slightly lower Y)
        // plus a lower row region, to verify reading order + unclip expansion.
        let paint = |map: &mut [f32], x0: usize, y0: usize, x1: usize, y1: usize| {
            for y in y0..y1 {
                for x in x0..x1 {
                    map[y * det_w + x] = 0.92;
                }
            }
        };
        paint(&mut prob, 70, 18, 110, 30);
        paint(&mut prob, 12, 20, 52, 32);
        paint(&mut prob, 20, 80, 90, 96);

        let params = DbNetParams::default();
        let rects = postprocess_det(&prob, det_w, det_h, 256, 256, &params);
        assert_eq!(rects.len(), 3);
        // First two boxes are on the top row, ordered left-to-right despite slight Y difference.
        assert!(rects[0].x < rects[1].x);
        assert!(rects[0].y < rects[2].y);
        // Unclip expanded the 40x12 box in 128-space (>80x24 in 256-space).
        assert!(rects[0].width > 80.0);
        assert!(rects[0].height > 24.0);
    }
}
