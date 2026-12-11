use std::collections::HashSet;
use std::ffi::c_void;
use std::mem::size_of;

use capture::CapturedImage;
use egui::{Color32, CornerRadius, FontId, Pos2, Rect as EguiRect};
use ocr::{OcrLine, OcrRect};
use windows::core::w;
use windows::Win32::Foundation::{COLORREF, RECT};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateFontW, CreateSolidBrush, DeleteDC, DeleteObject,
    DrawTextW, FillRect, SelectObject, SetBkMode, SetTextColor, ANTIALIASED_QUALITY, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, CLIP_DEFAULT_PRECIS, DEFAULT_CHARSET, DEFAULT_PITCH, DIB_RGB_COLORS,
    DT_CALCRECT, DT_EDITCONTROL, DT_LEFT, DT_NOPREFIX, DT_WORDBREAK, FF_SWISS, HBITMAP,
    OUT_DEFAULT_PRECIS, TRANSPARENT,
};

use crate::state::{TranslateStreamFn, TranslateTextFn};

pub const BLOCK_TRANSLATE_PREFIX: &str = "__FLASHPIN_BLOCKS_V1__\n";

/// Semantic text block (heading, paragraph, or bullet item) for clean in-place image translation.
#[derive(Debug, Clone, PartialEq)]
pub struct InlineTranslationBlock {
    pub rect: OcrRect,
    pub line_rects: Vec<OcrRect>,
    pub avg_line_height: f32,
    pub bg_rgb: [u8; 3],
    pub fg_rgb: [u8; 3],
    pub source_text: String,
    pub translated_text: String,
}

fn is_cjk_or_fullwidth(ch: char) -> bool {
    matches!(
        ch as u32,
        0x2E80..=0x2FFF
            | 0x3000..=0x303F
            | 0x3040..=0x30FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xF900..=0xFAFF
            | 0xFF00..=0xFFEF
    )
}

fn starts_new_bullet(text: &str) -> bool {
    let t = text.trim_start();
    if t.starts_with('•')
        || t.starts_with('·')
        || t.starts_with('▪')
        || t.starts_with("- ")
        || t.starts_with("* ")
    {
        return true;
    }
    let digits = t.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0 {
        let rest = &t[digits..];
        if rest.starts_with(". ") || rest.starts_with(") ") || rest.starts_with("、") {
            return true;
        }
    }
    false
}

fn union_ocr_rect(a: OcrRect, b: OcrRect) -> OcrRect {
    let x1 = a.x.min(b.x);
    let y1 = a.y.min(b.y);
    let x2 = (a.x + a.width).max(b.x + b.width);
    let y2 = (a.y + a.height).max(b.y + b.height);
    OcrRect {
        x: x1,
        y: y1,
        width: (x2 - x1).max(1.0),
        height: (y2 - y1).max(1.0),
    }
}

fn clamp_ocr_rect_to_image(r: OcrRect, img: &CapturedImage) -> OcrRect {
    let max_w = (img.width as f32).max(1.0);
    let max_h = (img.height as f32).max(1.0);
    let x1 = r.x.clamp(0.0, max_w - 1.0);
    let y1 = r.y.clamp(0.0, max_h - 1.0);
    let x2 = (r.x + r.width).clamp(x1 + 1.0, max_w);
    let y2 = (r.y + r.height).clamp(y1 + 1.0, max_h);
    OcrRect {
        x: x1,
        y: y1,
        width: x2 - x1,
        height: y2 - y1,
    }
}

fn join_block_text(existing: &mut String, next_txt: &str, same_row: bool) {
    let next_trimmed = next_txt.trim();
    if next_trimmed.is_empty() {
        return;
    }
    if existing.is_empty() {
        existing.push_str(next_trimmed);
        return;
    }
    if same_row {
        existing.push(' ');
        existing.push_str(next_trimmed);
        return;
    }
    let prev_last = existing.chars().last();
    let next_first = next_trimmed.chars().next();
    let cjk_boundary = matches!(
        (prev_last, next_first),
        (Some(p), Some(n)) if is_cjk_or_fullwidth(p) || is_cjk_or_fullwidth(n)
    );
    if !cjk_boundary {
        existing.push(' ');
    }
    existing.push_str(next_trimmed);
}

/// Samples median RGB from a 2px halo around `rect` in a BGRA `CapturedImage` and chooses
/// a high-contrast foreground ink color.
pub fn sample_block_bg_and_fg(img: &CapturedImage, rect: OcrRect) -> ([u8; 3], [u8; 3]) {
    let w = img.width as i32;
    let h = img.height as i32;
    if w <= 0 || h <= 0 || img.bgra.len() < (w as usize) * (h as usize) * 4 {
        return ([255, 255, 255], [24, 24, 27]);
    }

    let x0 = rect.x.floor() as i32;
    let y0 = rect.y.floor() as i32;
    let x1 = (rect.x + rect.width).ceil() as i32;
    let y1 = (rect.y + rect.height).ceil() as i32;

    let rx0 = (x0 - 3).max(0);
    let ry0 = (y0 - 3).max(0);
    let rx1 = (x1 + 3).min(w - 1);
    let ry1 = (y1 + 3).min(h - 1);

    let step_x = ((rx1 - rx0) / 30).max(1);
    let step_y = ((ry1 - ry0) / 30).max(1);

    let mut rs = Vec::with_capacity(128);
    let mut gs = Vec::with_capacity(128);
    let mut bs = Vec::with_capacity(128);

    let push_px = |px: i32, py: i32, rs: &mut Vec<u8>, gs: &mut Vec<u8>, bs: &mut Vec<u8>| {
        if rs.len() >= 120 || px < 0 || py < 0 || px >= w || py >= h {
            return;
        }
        let off = ((py as usize) * (w as usize) + (px as usize)) * 4;
        bs.push(img.bgra[off]);
        gs.push(img.bgra[off + 1]);
        rs.push(img.bgra[off + 2]);
    };

    // Top & bottom 2px halo strips.
    let mut x = rx0;
    while x <= rx1 && rs.len() < 120 {
        for dy in [1, 2] {
            push_px(x, y0 - dy, &mut rs, &mut gs, &mut bs);
            push_px(x, y1 + dy, &mut rs, &mut gs, &mut bs);
        }
        x += step_x;
    }
    // Left & right 2px halo strips.
    let mut y = ry0;
    while y <= ry1 && rs.len() < 120 {
        for dx in [1, 2] {
            push_px(x0 - dx, y, &mut rs, &mut gs, &mut bs);
            push_px(x1 + dx, y, &mut rs, &mut gs, &mut bs);
        }
        y += step_y;
    }

    if rs.is_empty() {
        return ([255, 255, 255], [24, 24, 27]);
    }

    rs.sort_unstable();
    gs.sort_unstable();
    bs.sort_unstable();
    let mid = rs.len() / 2;
    let bg = [rs[mid], gs[mid], bs[mid]];
    let luma = 0.299 * (bg[0] as f32) + 0.587 * (bg[1] as f32) + 0.114 * (bg[2] as f32);
    let fg = if luma >= 145.0 {
        [24, 24, 27]
    } else {
        [244, 244, 246]
    };
    (bg, fg)
}

/// Groups wrapped OCR lines into coherent semantic blocks (headings, paragraphs, bullet items)
/// while keeping separate sections and columns independent.
pub fn group_ocr_lines_into_blocks(
    lines: &[OcrLine],
    img: &CapturedImage,
) -> Vec<InlineTranslationBlock> {
    let mut non_empty: Vec<&OcrLine> = lines
        .iter()
        .filter(|l| !l.text.trim().is_empty() && l.rect.width >= 2.0 && l.rect.height >= 2.0)
        .collect();
    if non_empty.is_empty() {
        return Vec::new();
    }

    non_empty.sort_by(|a, b| {
        a.rect
            .y
            .total_cmp(&b.rect.y)
            .then_with(|| a.rect.x.total_cmp(&b.rect.x))
    });

    let mut heights: Vec<f32> = non_empty.iter().map(|l| l.rect.height.max(6.0)).collect();
    heights.sort_by(f32::total_cmp);
    let median_h = heights[heights.len() / 2];

    struct Accumulator {
        rect: OcrRect,
        line_rects: Vec<OcrRect>,
        height_sum: f32,
        text: String,
        last_line_rect: OcrRect,
    }

    let first = non_empty[0];
    let mut groups: Vec<Accumulator> = vec![Accumulator {
        rect: first.rect,
        line_rects: vec![first.rect],
        height_sum: first.rect.height.max(6.0),
        text: first.text.trim().to_string(),
        last_line_rect: first.rect,
    }];

    for &next in &non_empty[1..] {
        let next_txt = next.text.trim();
        let next_h = next.rect.height.max(6.0);
        let cur = groups.last_mut().expect("at least one group");

        let prev_r = cur.last_line_rect;
        let prev_h = prev_r.height.max(6.0);
        let prev_bottom = prev_r.y + prev_h;
        let gap = next.rect.y - prev_bottom;

        let same_row_vert = gap < -(prev_h * 0.45);
        let horiz_gap = next.rect.x - (prev_r.x + prev_r.width);
        let same_row_merge =
            same_row_vert && horiz_gap >= -(median_h * 0.5) && horiz_gap < median_h * 2.0;

        let prev_right = cur.rect.x + cur.rect.width;
        let next_right = next.rect.x + next.rect.width;
        let horiz_overlap = prev_right > next.rect.x && next_right > cur.rect.x;
        let similar_height = (next_h - prev_h).abs() <= prev_h.max(next_h) * 0.35;
        let x_aligned = (next.rect.x - prev_r.x).abs() <= median_h * 2.4;

        let wrap_merge = !same_row_vert
            && gap <= prev_h.max(next_h) * 0.92
            && similar_height
            && !starts_new_bullet(next_txt)
            && horiz_overlap
            && x_aligned;

        if same_row_merge || wrap_merge {
            join_block_text(&mut cur.text, next_txt, same_row_merge);
            cur.rect = union_ocr_rect(cur.rect, next.rect);
            cur.line_rects.push(next.rect);
            cur.height_sum += next_h;
            cur.last_line_rect = next.rect;
        } else {
            groups.push(Accumulator {
                rect: next.rect,
                line_rects: vec![next.rect],
                height_sum: next_h,
                text: next_txt.to_string(),
                last_line_rect: next.rect,
            });
        }
    }

    groups
        .into_iter()
        .map(|g| {
            let rect = clamp_ocr_rect_to_image(g.rect, img);
            let count = (g.line_rects.len() as f32).max(1.0);
            let (bg_rgb, fg_rgb) = sample_block_bg_and_fg(img, rect);
            InlineTranslationBlock {
                rect,
                line_rects: g.line_rects,
                avg_line_height: g.height_sum / count,
                bg_rgb,
                fg_rgb,
                source_text: g.text,
                translated_text: String::new(),
            }
        })
        .collect()
}

fn extract_json_string_array(raw: &str) -> Option<Vec<String>> {
    let trimmed = raw.trim();
    let unfenced = if let Some(inner) = trimmed.strip_prefix("```") {
        let body = inner
            .strip_prefix("json")
            .or_else(|| inner.strip_prefix("JSON"))
            .unwrap_or(inner);
        body.trim().strip_suffix("```").unwrap_or(body).trim()
    } else {
        trimmed
    };

    if let Ok(arr) = serde_json::from_str::<Vec<String>>(unfenced) {
        return Some(arr);
    }

    let start = unfenced.find('[')?;
    let end = unfenced.rfind(']')?;
    if end <= start {
        return None;
    }
    serde_json::from_str::<Vec<String>>(&unfenced[start..=end]).ok()
}

#[derive(Debug, Clone)]
pub enum InlineTranslateEvent {
    Patch {
        updates: Vec<(usize, String)>,
        done_blocks: usize,
        total_blocks: usize,
    },
    Finished(Vec<InlineTranslationBlock>),
    Error(String),
}

fn apply_final_reply_to_blocks(blocks: &mut [InlineTranslationBlock], raw_reply: &str) -> bool {
    if let Some(arr) = extract_json_string_array(raw_reply) {
        if arr.len() == blocks.len() {
            for (blk, tr) in blocks.iter_mut().zip(arr) {
                let t = tr.trim();
                if t.is_empty() || t.eq_ignore_ascii_case(blk.source_text.trim()) {
                    blk.translated_text.clear();
                } else {
                    blk.translated_text = t.to_string();
                }
            }
            return true;
        }
    }

    if let Ok(map) = serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(raw_reply) {
        let mut matched_any = false;
        for (k, v) in map {
            if let (Ok(idx), Some(s)) = (k.trim().parse::<usize>(), v.as_str()) {
                if let Some(blk) = blocks.get_mut(idx) {
                    let t = s.trim();
                    if !t.is_empty() && !t.eq_ignore_ascii_case(blk.source_text.trim()) {
                        blk.translated_text = t.to_string();
                    }
                    matched_any = true;
                }
            }
        }
        if matched_any {
            return true;
        }
    }
    false
}

/// Runs progressive chunked in-place translation when a streaming callback is available,
/// emitting `Patch` events as soon as each chunk finishes, and falling back cleanly to `TranslateTextFn`.
pub fn translate_blocks_streaming(
    stream_cb: Option<&TranslateStreamFn>,
    fallback_cb: Option<&TranslateTextFn>,
    mut blocks: Vec<InlineTranslationBlock>,
    mut on_event: impl FnMut(InlineTranslateEvent),
) {
    if blocks.is_empty() {
        on_event(InlineTranslateEvent::Finished(blocks));
        return;
    }

    if let Some(cb) = stream_cb {
        let sources: Vec<String> = blocks.iter().map(|b| b.source_text.clone()).collect();
        let payload_json = match serde_json::to_string(&sources) {
            Ok(j) => j,
            Err(e) => {
                on_event(InlineTranslateEvent::Error(format!(
                    "构造翻译请求失败: {e}"
                )));
                return;
            }
        };
        let request = format!("{BLOCK_TRANSLATE_PREFIX}{payload_json}");
        let total_blocks = blocks.len();
        let mut seen = HashSet::new();

        let res = cb(&request, &mut |patch_json| {
            let Ok(map) =
                serde_json::from_str::<serde_json::Map<String, serde_json::Value>>(patch_json)
            else {
                return;
            };
            let mut updates = Vec::new();
            for (k, v) in map {
                if let (Ok(idx), Some(s)) = (k.trim().parse::<usize>(), v.as_str()) {
                    if let Some(blk) = blocks.get_mut(idx) {
                        seen.insert(idx);
                        let t = s.trim();
                        if !t.is_empty() && !t.eq_ignore_ascii_case(blk.source_text.trim()) {
                            blk.translated_text = t.to_string();
                            updates.push((idx, t.to_string()));
                        }
                    }
                }
            }
            if !updates.is_empty() {
                on_event(InlineTranslateEvent::Patch {
                    updates,
                    done_blocks: seen.len(),
                    total_blocks,
                });
            }
        });

        match res {
            Ok(raw_reply) => {
                let applied = apply_final_reply_to_blocks(&mut blocks, &raw_reply);
                if applied || !seen.is_empty() {
                    on_event(InlineTranslateEvent::Finished(blocks));
                } else {
                    on_event(InlineTranslateEvent::Error(
                        "批量翻译返回结构与文本块数量不匹配".to_string(),
                    ));
                }
            }
            Err(e) => {
                if !seen.is_empty() {
                    on_event(InlineTranslateEvent::Finished(blocks));
                } else {
                    on_event(InlineTranslateEvent::Error(e.to_string()));
                }
            }
        }
        return;
    }

    if let Some(cb) = fallback_cb {
        match translate_blocks_via_cb(cb, blocks) {
            Ok(done) => on_event(InlineTranslateEvent::Finished(done)),
            Err(e) => on_event(InlineTranslateEvent::Error(e)),
        }
    } else {
        on_event(InlineTranslateEvent::Error(
            "未配置翻译接口，请在「设置 -> OCR 与翻译」中填写".to_string(),
        ));
    }
}

/// Translates `blocks` 1-to-1 using a structured JSON array prompt, falling back cleanly
/// to individual per-block translation if an LLM returns a mismatched array length.
pub fn translate_blocks_via_cb(
    cb: &TranslateTextFn,
    mut blocks: Vec<InlineTranslationBlock>,
) -> std::result::Result<Vec<InlineTranslationBlock>, String> {
    if blocks.is_empty() {
        return Ok(blocks);
    }

    let sources: Vec<String> = blocks.iter().map(|b| b.source_text.clone()).collect();
    let payload_json =
        serde_json::to_string(&sources).map_err(|e| format!("构造翻译请求失败: {e}"))?;
    let request = format!("{BLOCK_TRANSLATE_PREFIX}{payload_json}");

    let raw_reply = cb(&request).map_err(|e| e.to_string())?;
    if apply_final_reply_to_blocks(&mut blocks, &raw_reply) {
        return Ok(blocks);
    }

    // Only allow per-block sequential fallback on tiny snippets (<= 6 blocks) so large screenshots
    // never hang for tens of seconds firing dozens of sequential HTTP calls.
    if blocks.len() > 6 {
        return Err("批量翻译返回结构与文本块数量不匹配".to_string());
    }

    for blk in &mut blocks {
        let tr = cb(&blk.source_text).map_err(|e| e.to_string())?;
        let trimmed = tr.trim();
        if trimmed.is_empty() || trimmed.eq_ignore_ascii_case(blk.source_text.trim()) {
            blk.translated_text.clear();
        } else {
            blk.translated_text = trimmed.to_string();
        }
    }
    Ok(blocks)
}

/// Renders seamless opaque background erasure and auto-fitted wrapped translations directly
/// onto the source image canvas.
pub fn paint_inline_translations(
    painter: &egui::Painter,
    origin: Pos2,
    sx: f32,
    sy: f32,
    clip_bounds: EguiRect,
    blocks: &[InlineTranslationBlock],
) {
    if blocks.is_empty() {
        return;
    }

    let to_egui = |r: OcrRect| -> EguiRect {
        EguiRect::from_min_size(
            Pos2::new(origin.x + r.x * sx, origin.y + r.y * sy),
            egui::vec2(r.width * sx, r.height * sy),
        )
    };

    // Pass 1: 100% opaque borderless background erasure only for blocks that actually have translations,
    // leaving skipped native-language labels and UI icons crisp and untouched.
    for blk in blocks {
        if blk.translated_text.trim().is_empty() {
            continue;
        }
        let bg = Color32::from_rgb(blk.bg_rgb[0], blk.bg_rgb[1], blk.bg_rgb[2]);
        for &lr in &blk.line_rects {
            let er = to_egui(lr)
                .expand2(egui::vec2(3.0, 2.0))
                .intersect(clip_bounds);
            if er.width() >= 2.0 && er.height() >= 2.0 {
                painter.rect_filled(er, CornerRadius::same(2), bg);
            }
        }
        let br = to_egui(blk.rect)
            .expand2(egui::vec2(2.0, 2.0))
            .intersect(clip_bounds);
        if br.width() >= 2.0 && br.height() >= 2.0 {
            painter.rect_filled(br, CornerRadius::same(2), bg);
        }
    }

    // Pass 2: Auto-fit wrapped translation typography matched cleanly into each block region.
    let clipped = painter.with_clip_rect(clip_bounds);
    for blk in blocks {
        if blk.translated_text.trim().is_empty() {
            continue;
        }
        let block_r = to_egui(blk.rect).intersect(clip_bounds);
        if block_r.width() < 8.0 || block_r.height() < 8.0 {
            continue;
        }

        let bg = Color32::from_rgb(blk.bg_rgb[0], blk.bg_rgb[1], blk.bg_rgb[2]);
        let fg = Color32::from_rgb(blk.fg_rgb[0], blk.fg_rgb[1], blk.fg_rgb[2]);
        let right_edge = (block_r.right() + 10.0).min(clip_bounds.right() - 4.0);
        let wrap_w = (right_edge - block_r.left()).max(24.0);

        let mut font_px = (blk.avg_line_height * sy * 0.78).clamp(11.0, 28.0);
        let mut chosen = None;
        for _ in 0..8 {
            let galley = clipped.layout(
                blk.translated_text.clone(),
                FontId::proportional(font_px),
                fg,
                wrap_w,
            );
            let fits = galley.size().y <= block_r.height() + 4.0;
            chosen = Some(galley);
            if fits || font_px <= 9.6 {
                break;
            }
            font_px = (font_px * 0.90).max(9.5);
        }

        let Some(galley) = chosen else {
            continue;
        };

        // If wrapped Chinese translation still slightly taller than original box, extend clean opaque fill downward.
        if galley.size().y > block_r.height() {
            let ext_bottom =
                (block_r.top() + galley.size().y + 3.0).min(clip_bounds.bottom() - 2.0);
            let ext_rect = EguiRect::from_min_max(
                Pos2::new(
                    (block_r.left() - 2.0).max(clip_bounds.left()),
                    block_r.top(),
                ),
                Pos2::new(
                    (block_r.left() + galley.size().x + 4.0)
                        .max(block_r.right())
                        .min(clip_bounds.right()),
                    ext_bottom,
                ),
            );
            if ext_rect.height() >= 4.0 {
                clipped.rect_filled(ext_rect, CornerRadius::same(2), bg);
            }
        }

        let pos_y = if galley.rows.len() <= 1 && galley.size().y < block_r.height() {
            block_r.center().y - galley.size().y * 0.5
        } else {
            block_r.top()
        };
        let pos = Pos2::new(
            block_r.left(),
            pos_y.clamp(clip_bounds.top(), clip_bounds.bottom() - 4.0),
        );
        clipped.galley(pos, galley, fg);
    }
}

/// Bakes in-place translated blocks directly into a copy of `img` (opaque background erasure +
/// antialiased GDI typography) so copied, saved, and pinned images include the overlay translation.
pub fn bake_inline_translations_into_image(
    img: &CapturedImage,
    blocks: &[InlineTranslationBlock],
) -> CapturedImage {
    let w = img.width as usize;
    let h = img.height as usize;
    let expected_len = w.saturating_mul(h).saturating_mul(4);
    if w == 0
        || h == 0
        || img.bgra.len() < expected_len
        || !blocks.iter().any(|b| !b.translated_text.trim().is_empty())
    {
        return img.clone();
    }

    let clamp_rect = |x0: f32, y0: f32, x1: f32, y1: f32| -> Option<RECT> {
        let l = (x0.floor() as i32).clamp(0, img.width as i32);
        let t = (y0.floor() as i32).clamp(0, img.height as i32);
        let r = (x1.ceil() as i32).clamp(0, img.width as i32);
        let b = (y1.ceil() as i32).clamp(0, img.height as i32);
        (r - l >= 2 && b - t >= 2).then_some(RECT {
            left: l,
            top: t,
            right: r,
            bottom: b,
        })
    };

    unsafe {
        let hdc = CreateCompatibleDC(None);
        if hdc.is_invalid() {
            return img.clone();
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: img.width as i32,
                biHeight: -(img.height as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let Ok(hbmp): windows::core::Result<HBITMAP> =
            CreateDIBSection(Some(hdc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
        else {
            let _ = DeleteDC(hdc);
            return img.clone();
        };
        if bits.is_null() {
            let _ = DeleteObject(hbmp.into());
            let _ = DeleteDC(hdc);
            return img.clone();
        }

        std::ptr::copy_nonoverlapping(img.bgra.as_ptr(), bits as *mut u8, expected_len);
        let old_bmp = SelectObject(hdc, hbmp.into());

        // Pass 1: opaque background erasure over every translated line/block rect.
        for blk in blocks {
            if blk.translated_text.trim().is_empty() {
                continue;
            }
            let bg_ref = COLORREF(
                (blk.bg_rgb[0] as u32)
                    | ((blk.bg_rgb[1] as u32) << 8)
                    | ((blk.bg_rgb[2] as u32) << 16),
            );
            let brush = CreateSolidBrush(bg_ref);
            for &lr in &blk.line_rects {
                if let Some(rc) = clamp_rect(
                    lr.x - 3.0,
                    lr.y - 2.0,
                    lr.x + lr.width + 3.0,
                    lr.y + lr.height + 2.0,
                ) {
                    let _ = FillRect(hdc, &rc, brush);
                }
            }
            if let Some(rc) = clamp_rect(
                blk.rect.x - 2.0,
                blk.rect.y - 2.0,
                blk.rect.x + blk.rect.width + 2.0,
                blk.rect.y + blk.rect.height + 2.0,
            ) {
                let _ = FillRect(hdc, &rc, brush);
            }
            let _ = DeleteObject(brush.into());
        }

        // Pass 2: auto-fit wrapped antialiased translation text.
        let _ = SetBkMode(hdc, TRANSPARENT);
        for blk in blocks {
            let tr = blk.translated_text.trim();
            if tr.is_empty() {
                continue;
            }
            let fg_ref = COLORREF(
                (blk.fg_rgb[0] as u32)
                    | ((blk.fg_rgb[1] as u32) << 8)
                    | ((blk.fg_rgb[2] as u32) << 16),
            );
            let _ = SetTextColor(hdc, fg_ref);

            let right_edge = (blk.rect.x + blk.rect.width + 10.0).min(img.width as f32 - 4.0);
            let wrap_w = (right_edge - blk.rect.x).max(24.0).round() as i32;
            let mut font_px = (blk.avg_line_height * 0.82).clamp(11.0, 32.0);
            let mut wide: Vec<u16> = tr.encode_utf16().collect();
            if wide.is_empty() {
                continue;
            }

            let mut chosen_font = None;
            let mut chosen_w = wrap_w;
            let mut chosen_h = blk.rect.height.round() as i32;
            let mut chosen_px = font_px;

            for _ in 0..8 {
                let f = CreateFontW(
                    -(font_px.round() as i32),
                    0,
                    0,
                    0,
                    400,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    ANTIALIASED_QUALITY,
                    DEFAULT_PITCH.0 as u32 | FF_SWISS.0 as u32,
                    w!("Microsoft YaHei UI"),
                );
                let old_f = SelectObject(hdc, f.into());
                let mut calc_rc = RECT {
                    left: 0,
                    top: 0,
                    right: wrap_w,
                    bottom: 0,
                };
                let _ = DrawTextW(
                    hdc,
                    &mut wide,
                    &mut calc_rc,
                    DT_CALCRECT | DT_LEFT | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX,
                );
                let _ = SelectObject(hdc, old_f);
                let ch = (calc_rc.bottom - calc_rc.top).max(1);
                let cw = (calc_rc.right - calc_rc.left).max(1);
                let fits = (ch as f32) <= blk.rect.height + 4.0;
                if let Some(prev_f) = chosen_font.replace(f) {
                    let _ = DeleteObject(prev_f.into());
                }
                chosen_w = cw.max(wrap_w);
                chosen_h = ch;
                chosen_px = font_px;
                if fits || font_px <= 10.1 {
                    break;
                }
                font_px = (font_px * 0.90).max(10.0);
            }

            if let Some(f) = chosen_font {
                if (chosen_h as f32) > blk.rect.height {
                    let bg_ref = COLORREF(
                        (blk.bg_rgb[0] as u32)
                            | ((blk.bg_rgb[1] as u32) << 8)
                            | ((blk.bg_rgb[2] as u32) << 16),
                    );
                    if let Some(ext_rc) = clamp_rect(
                        blk.rect.x - 2.0,
                        blk.rect.y,
                        (blk.rect.x + chosen_w as f32 + 4.0).max(blk.rect.x + blk.rect.width),
                        blk.rect.y + chosen_h as f32 + 3.0,
                    ) {
                        let brush = CreateSolidBrush(bg_ref);
                        let _ = FillRect(hdc, &ext_rc, brush);
                        let _ = DeleteObject(brush.into());
                    }
                }

                let left = (blk.rect.x.floor() as i32).clamp(0, (img.width as i32) - 4);
                let raw_top = if (chosen_h as f32) < blk.rect.height
                    && (chosen_h as f32) <= chosen_px * 1.55
                {
                    blk.rect.y + (blk.rect.height - chosen_h as f32) * 0.5
                } else {
                    blk.rect.y
                };
                let top = (raw_top.round() as i32).clamp(0, (img.height as i32) - 4);
                let mut draw_rc = RECT {
                    left,
                    top,
                    right: (left + wrap_w).min(img.width as i32),
                    bottom: (top + chosen_h + 4).min(img.height as i32),
                };

                let old_f = SelectObject(hdc, f.into());
                let _ = DrawTextW(
                    hdc,
                    &mut wide,
                    &mut draw_rc,
                    DT_LEFT | DT_WORDBREAK | DT_EDITCONTROL | DT_NOPREFIX,
                );
                let _ = SelectObject(hdc, old_f);
                let _ = DeleteObject(f.into());
            }
        }

        let mut bgra = std::slice::from_raw_parts(bits as *const u8, expected_len).to_vec();
        for (dst_px, src_px) in bgra
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(img.bgra.as_chunks::<4>().0.iter())
        {
            dst_px[3] = src_px[3];
        }

        let _ = SelectObject(hdc, old_bmp);
        let _ = DeleteObject(hbmp.into());
        let _ = DeleteDC(hdc);

        CapturedImage::new(img.width, img.height, bgra).unwrap_or_else(|_| img.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn make_line(x: f32, y: f32, w: f32, h: f32, text: &str) -> OcrLine {
        OcrLine {
            text: text.to_string(),
            rect: OcrRect {
                x,
                y,
                width: w,
                height: h,
            },
            words: Vec::new(),
        }
    }

    #[test]
    fn groups_heading_paragraph_and_bullets_into_separate_blocks() {
        let img = CapturedImage::new_filled(1000, 800, [255, 255, 255, 255]).unwrap();
        let lines = vec![
            make_line(80.0, 40.0, 420.0, 34.0, "Work to protect your information"),
            make_line(
                80.0,
                100.0,
                740.0,
                20.0,
                "We build security into our services to protect your info.",
            ),
            make_line(
                80.0,
                126.0,
                720.0,
                20.0,
                "Our systems continually verify protection against threats,",
            ),
            make_line(80.0, 152.0, 500.0, 20.0, "including:"),
            make_line(
                100.0,
                205.0,
                520.0,
                20.0,
                "• We use encryption to keep data private while in transit",
            ),
            make_line(
                100.0,
                245.0,
                680.0,
                20.0,
                "• We offer security features like Safe Browsing to help you",
            ),
            make_line(122.0, 271.0, 220.0, 20.0, "protect your account"),
            make_line(
                100.0,
                315.0,
                680.0,
                20.0,
                "• We restrict access to personal info to authorized staff",
            ),
            make_line(
                122.0,
                341.0,
                460.0,
                20.0,
                "under strict confidentiality rules.",
            ),
        ];

        let blocks = group_ocr_lines_into_blocks(&lines, &img);
        assert_eq!(blocks.len(), 5);
        assert_eq!(blocks[0].source_text, "Work to protect your information");
        assert_eq!(blocks[1].line_rects.len(), 3);
        assert!(blocks[1].source_text.contains("continually verify"));
        assert!(blocks[1].source_text.ends_with("including:"));
        assert_eq!(blocks[2].line_rects.len(), 1);
        assert_eq!(blocks[3].line_rects.len(), 2);
        assert!(blocks[3].source_text.ends_with("protect your account"));
        assert_eq!(blocks[4].line_rects.len(), 2);
        assert!(blocks[4]
            .source_text
            .ends_with("under strict confidentiality rules."));
    }

    #[test]
    fn samples_opaque_median_background_and_chooses_contrast_ink() {
        let mut light = CapturedImage::new_filled(120, 80, [252, 250, 248, 255]).unwrap();
        // Put dark text pixels inside the box to confirm halo median isn't polluted by glyph pixels.
        for py in 25..45 {
            for px in 25..95 {
                let off = (py * 120 + px) * 4;
                light.bgra[off] = 10;
                light.bgra[off + 1] = 10;
                light.bgra[off + 2] = 10;
            }
        }
        let (bg, fg) = sample_block_bg_and_fg(
            &light,
            OcrRect {
                x: 20.0,
                y: 20.0,
                width: 80.0,
                height: 30.0,
            },
        );
        assert_eq!(bg, [248, 250, 252]);
        assert_eq!(fg, [24, 24, 27]);

        let dark = CapturedImage::new_filled(120, 80, [32, 24, 20, 255]).unwrap();
        let (bg_d, fg_d) = sample_block_bg_and_fg(
            &dark,
            OcrRect {
                x: 20.0,
                y: 20.0,
                width: 80.0,
                height: 30.0,
            },
        );
        assert_eq!(bg_d, [20, 24, 32]);
        assert_eq!(fg_d, [244, 244, 246]);
    }

    #[test]
    fn translate_blocks_falls_back_per_block_on_count_mismatch() {
        let img = CapturedImage::new_filled(400, 300, [255, 255, 255, 255]).unwrap();
        let lines = vec![
            make_line(20.0, 20.0, 120.0, 20.0, "Hello"),
            make_line(20.0, 80.0, 120.0, 20.0, "World"),
        ];
        let blocks = group_ocr_lines_into_blocks(&lines, &img);
        assert_eq!(blocks.len(), 2);

        let calls = Arc::new(AtomicUsize::new(0));
        let calls_ref = Arc::clone(&calls);
        let cb: TranslateTextFn = Arc::new(move |input: &str| {
            calls_ref.fetch_add(1, Ordering::SeqCst);
            if input.starts_with(BLOCK_TRANSLATE_PREFIX) {
                // Intentionally return mismatched 1-element array on batch call.
                Ok(r#"["ONLY_ONE"]"#.to_string())
            } else {
                Ok(format!("ZH:{input}"))
            }
        });

        let out = translate_blocks_via_cb(&cb, blocks).unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(out[0].translated_text, "ZH:Hello");
        assert_eq!(out[1].translated_text, "ZH:World");
    }

    #[test]
    fn skipped_empty_translations_stay_empty_without_erasing() {
        let img = CapturedImage::new_filled(400, 300, [255, 255, 255, 255]).unwrap();
        let lines = vec![
            make_line(20.0, 20.0, 120.0, 20.0, "新建对话"),
            make_line(20.0, 80.0, 120.0, 20.0, "Overview"),
        ];
        let blocks = group_ocr_lines_into_blocks(&lines, &img);
        assert_eq!(blocks.len(), 2);

        let cb: TranslateTextFn = Arc::new(|_| Ok(r#"["", "概览"]"#.to_string()));
        let out = translate_blocks_via_cb(&cb, blocks).unwrap();
        assert!(out[0].translated_text.is_empty());
        assert_eq!(out[1].translated_text, "概览");
    }

    #[test]
    fn streaming_blocks_emits_progressive_patches_before_finish() {
        let img = CapturedImage::new_filled(400, 300, [255, 255, 255, 255]).unwrap();
        let lines = vec![
            make_line(20.0, 20.0, 120.0, 20.0, "Overview"),
            make_line(20.0, 80.0, 120.0, 20.0, "Save"),
        ];
        let blocks = group_ocr_lines_into_blocks(&lines, &img);
        assert_eq!(blocks.len(), 2);

        let stream_cb: TranslateStreamFn = Arc::new(|_, on_delta| {
            on_delta(r#"{"0":"概览"}"#);
            on_delta(r#"{"1":"保存"}"#);
            Ok(r#"["概览","保存"]"#.to_string())
        });

        let mut patch_count = 0usize;
        let mut finished = None;
        translate_blocks_streaming(Some(&stream_cb), None, blocks, |ev| match ev {
            InlineTranslateEvent::Patch {
                updates,
                done_blocks,
                total_blocks,
            } => {
                patch_count += updates.len();
                assert_eq!(total_blocks, 2);
                assert!(done_blocks >= 1);
            }
            InlineTranslateEvent::Finished(done) => finished = Some(done),
            InlineTranslateEvent::Error(e) => panic!("unexpected error: {e}"),
        });

        assert_eq!(patch_count, 2);
        let done = finished.expect("finished event");
        assert_eq!(done[0].translated_text, "概览");
        assert_eq!(done[1].translated_text, "保存");
    }

    #[test]
    fn bakes_inline_translations_into_image_pixels() {
        let mut img = CapturedImage::new_filled(260, 120, [255, 255, 255, 255]).unwrap();
        // Paint dark marker pixels inside the source text box and outside it.
        for py in 24..44 {
            for px in 24..140 {
                let off = (py * 260 + px) * 4;
                img.bgra[off] = 15;
                img.bgra[off + 1] = 15;
                img.bgra[off + 2] = 15;
            }
        }
        // Marker pixel outside block that must stay untouched.
        let untouched_off = (10 * 260 + 10) * 4;
        img.bgra[untouched_off] = 42;
        img.bgra[untouched_off + 1] = 99;
        img.bgra[untouched_off + 2] = 180;

        let blocks = vec![InlineTranslationBlock {
            rect: OcrRect {
                x: 20.0,
                y: 20.0,
                width: 140.0,
                height: 30.0,
            },
            line_rects: vec![OcrRect {
                x: 20.0,
                y: 20.0,
                width: 140.0,
                height: 30.0,
            }],
            avg_line_height: 22.0,
            bg_rgb: [255, 255, 255],
            fg_rgb: [20, 20, 20],
            source_text: "Hello World".to_string(),
            translated_text: "你好世界".to_string(),
        }];

        let baked = bake_inline_translations_into_image(&img, &blocks);
        assert_eq!(baked.width, img.width);
        assert_eq!(baked.height, img.height);
        // Untouched outside pixel preserved.
        assert_eq!(
            &baked.bgra[untouched_off..untouched_off + 4],
            &[42, 99, 180, 255]
        );
        // Inside region now contains bright background and rendered dark text with full alpha.
        let mut has_white = false;
        let mut has_ink = false;
        for py in 20..50 {
            for px in 20..160 {
                let off = (py * 260 + px) * 4;
                assert_eq!(baked.bgra[off + 3], 255);
                if baked.bgra[off] >= 245
                    && baked.bgra[off + 1] >= 245
                    && baked.bgra[off + 2] >= 245
                {
                    has_white = true;
                }
                if baked.bgra[off] < 180 {
                    has_ink = true;
                }
            }
        }
        assert!(has_white && has_ink);
    }
}
