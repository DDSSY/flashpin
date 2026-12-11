use crate::model::OcrLine;

/// Checks if a character belongs to CJK ideographs, Kana, Hangul, or full-width CJK punctuation.
fn is_cjk_or_fullwidth(ch: char) -> bool {
    matches!(
        ch as u32,
        0x2E80..=0x2FFF   // CJK Radicals / Kangxi
            | 0x3000..=0x303F // CJK Symbols and Punctuation
            | 0x3040..=0x30FF // Hiragana / Katakana
            | 0x3400..=0x4DBF // CJK Unified Ideographs Extension A
            | 0x4E00..=0x9FFF // CJK Unified Ideographs
            | 0xF900..=0xFAFF // CJK Compatibility Ideographs
            | 0xFF00..=0xFFEF // Halfwidth and Fullwidth Forms
    )
}

/// Windows.Media.Ocr inserts spaces between every Chinese character word/token.
/// This removes spurious spaces between adjacent CJK/fullwidth characters while
/// preserving spaces between ASCII/Latin words, numbers, and mixed CJK-ASCII boundaries
/// when appropriate (Wait: keeps single space at mixed ASCII/CJK word gaps only if both sides are ASCII/Latin,
/// or collapses spaces directly touching CJK characters? Let's keep ASCII-ASCII spaces and strip spaces
/// adjacent to CJK characters when both sides are CJK, and optionally strip spaces between CJK and ASCII!).
///
/// Wait: In Chinese UI & docs, `"使用 Rust 开发"` vs `"使用Rust开发"`:
/// - Removing spaces ONLY when **both** neighbors are CJK/fullwidth keeps `"使用 Rust 开发"` clean!
/// - Let's verify: Windows OCR produces `"你 好 世界 ， 欢 迎 使 用 Rust 开 发 ！"`:
///   - Between `'你'` and `'好'`: both CJK -> remove space -> `"你好"`
///   - Between `'界'` and `'，'`: both CJK/fullwidth -> remove space -> `"世界，"`
///   - Between `'用'` and `'R'` (CJK and ASCII): preserve space -> `"使用 Rust 开发！"`
///   - Between `'H'` and `'W'` (`"Hello World"`): both ASCII -> preserve space!
pub fn clean_cjk_spacing(input: &str) -> String {
    let mut out_lines = Vec::new();
    for raw_line in input.lines() {
        let chars: Vec<char> = raw_line.trim().chars().collect();
        let mut buf = String::with_capacity(raw_line.len());
        let len = chars.len();
        let mut i = 0;
        while i < len {
            let ch = chars[i];
            if ch == ' ' {
                let prev = buf.chars().last();
                // Look ahead to next non-space char
                let mut j = i + 1;
                while j < len && chars[j] == ' ' {
                    j += 1;
                }
                let next = chars.get(j).copied();
                match (prev, next) {
                    (Some(p), Some(n)) if is_cjk_or_fullwidth(p) && is_cjk_or_fullwidth(n) => {
                        // Drop spurious spaces between CJK characters / fullwidth punctuation.
                        i = j;
                        continue;
                    }
                    _ => {
                        // Collapse multiple spaces into one.
                        if prev.is_some() && next.is_some() {
                            buf.push(' ');
                        }
                        i = j;
                        continue;
                    }
                }
            }
            buf.push(ch);
            i += 1;
        }
        if !buf.is_empty() {
            out_lines.push(buf);
        }
    }
    out_lines.join("\n")
}

/// Reconstructs logical paragraphs from bounding-boxed OCR lines, merging soft line wraps
/// while keeping explicit paragraph breaks and list-style breaks separate.
pub fn format_ocr_paragraphs(lines: &[OcrLine]) -> String {
    let mut non_empty: Vec<&OcrLine> = lines.iter().filter(|l| !l.text.trim().is_empty()).collect();
    if non_empty.is_empty() {
        return String::new();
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

    let mut out = String::new();
    out.push_str(non_empty[0].text.trim());

    for pair in non_empty.windows(2) {
        let prev = pair[0];
        let next = pair[1];
        let next_txt = next.text.trim();
        let prev_txt = prev.text.trim();

        let prev_bottom = prev.rect.y + prev.rect.height.max(6.0);
        let gap = next.rect.y - prev_bottom;
        let same_row = gap < -(prev.rect.height.max(6.0) * 0.45);
        let large_vertical_gap = gap > median_h * 0.75;
        let indent_shift = (next.rect.x - prev.rect.x) > median_h * 1.4;
        let looks_like_list = next_txt.starts_with("• ")
            || next_txt.starts_with("- ")
            || next_txt.starts_with("* ")
            || next_txt.chars().next().is_some_and(|c| c.is_ascii_digit())
                && next_txt.contains('.');

        if same_row {
            // Side-by-side column item on same baseline -> join with single space.
            out.push(' ');
            out.push_str(next_txt);
        } else if large_vertical_gap || indent_shift || looks_like_list {
            out.push_str("\n\n");
            out.push_str(next_txt);
        } else {
            // Soft line wrap inside same paragraph.
            let prev_last = prev_txt.chars().last();
            let next_first = next_txt.chars().next();
            let cjk_boundary = matches!(
                (prev_last, next_first),
                (Some(p), Some(n)) if is_cjk_or_fullwidth(p) || is_cjk_or_fullwidth(n)
            );
            if !cjk_boundary {
                out.push(' ');
            }
            out.push_str(next_txt);
        }
    }

    out
}

/// Clusters OCR lines into rows by vertical box overlap and emits tab-separated values (`\t`)
/// ready to paste directly into Excel or spreadsheets.
pub fn format_ocr_table_tsv(lines: &[OcrLine]) -> String {
    let mut non_empty: Vec<&OcrLine> = lines.iter().filter(|l| !l.text.trim().is_empty()).collect();
    if non_empty.is_empty() {
        return String::new();
    }

    non_empty.sort_by(|a, b| a.rect.y.total_cmp(&b.rect.y));

    struct Row<'a> {
        avg_y: f32,
        avg_h: f32,
        cells: Vec<&'a OcrLine>,
    }

    let mut rows: Vec<Row<'_>> = Vec::new();
    for line in non_empty {
        let lh = line.rect.height.max(4.0);
        let ly0 = line.rect.y;
        let ly1 = ly0 + lh;

        let mut matched_row: Option<usize> = None;
        for (idx, row) in rows.iter().enumerate() {
            let ry0 = row.avg_y;
            let ry1 = ry0 + row.avg_h;
            let overlap = (ly1.min(ry1) - ly0.max(ry0)).max(0.0);
            let min_h = lh.min(row.avg_h).max(1.0);
            if overlap / min_h >= 0.40 {
                matched_row = Some(idx);
                break;
            }
        }

        if let Some(idx) = matched_row {
            let row = &mut rows[idx];
            let n = row.cells.len() as f32;
            row.avg_y = (row.avg_y * n + ly0) / (n + 1.0);
            row.avg_h = (row.avg_h * n + lh) / (n + 1.0);
            row.cells.push(line);
        } else {
            rows.push(Row {
                avg_y: ly0,
                avg_h: lh,
                cells: vec![line],
            });
        }
    }

    rows.sort_by(|a, b| a.avg_y.total_cmp(&b.avg_y));
    rows.into_iter()
        .map(|mut row| {
            row.cells.sort_by(|a, b| a.rect.x.total_cmp(&b.rect.x));
            row.cells
                .into_iter()
                .map(|c| c.text.trim())
                .collect::<Vec<_>>()
                .join("\t")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::OcrRect;

    fn mk_line(text: &str, x: f32, y: f32, w: f32, h: f32) -> OcrLine {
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
    fn cleans_chinese_spaces_while_preserving_english_words() {
        let raw = "你 好 世界 ， 欢 迎 使 用 Rust 开 发 ！\nHello   World  123";
        let cleaned = clean_cjk_spacing(raw);
        assert_eq!(cleaned, "你好世界，欢迎使用 Rust 开发！\nHello World 123");
    }

    #[test]
    fn preserves_code_and_punctuation_spacing() {
        let raw = "fn main ( ) -> Result < ( ) >";
        assert_eq!(clean_cjk_spacing(raw), "fn main ( ) -> Result < ( ) >");
    }

    #[test]
    fn reconstructs_soft_wrapped_paragraphs_and_preserves_breaks() {
        let lines = vec![
            mk_line("这是第一段的第一行文字，", 20.0, 20.0, 300.0, 24.0),
            mk_line("紧接着自动换行到第二行。", 20.0, 50.0, 260.0, 24.0),
            mk_line("这是空开一段后的第二段。", 20.0, 110.0, 280.0, 24.0),
        ];
        let out = format_ocr_paragraphs(&lines);
        assert_eq!(
            out,
            "这是第一段的第一行文字，紧接着自动换行到第二行。\n\n这是空开一段后的第二段。"
        );
    }

    #[test]
    fn clusters_ocr_table_cells_into_tsv() {
        let lines = vec![
            mk_line("B", 200.0, 12.0, 40.0, 20.0),
            mk_line("A", 20.0, 10.0, 40.0, 20.0),
            mk_line("D", 200.0, 50.0, 40.0, 20.0),
            mk_line("C", 20.0, 48.0, 40.0, 20.0),
        ];
        assert_eq!(format_ocr_table_tsv(&lines), "A\tB\nC\tD");
    }
}
