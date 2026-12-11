use capture::Rect;

use crate::{OcrLine, OcrRect, OcrResult};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SensitiveKind {
    ApiKey,
    Phone,
    Email,
    IdCard,
    IpAddress,
    BankCard,
}

impl SensitiveKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::ApiKey => "密钥 / Token",
            Self::Phone => "手机号",
            Self::Email => "邮箱",
            Self::IdCard => "身份证号",
            Self::IpAddress => "IP 地址",
            Self::BankCard => "银行卡号",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SensitiveMatch {
    pub kind: SensitiveKind,
    pub matched_text: String,
    pub rect: Rect,
}

/// Scans recognized OCR lines for sensitive secrets/PII (API keys, phones, emails,
/// ID cards, IPv4 addresses, Luhn-valid bank cards, and form-label paired values)
/// and returns crop-local `Rect`s ready for redaction.
pub fn detect_sensitive_boxes(result: &OcrResult) -> Vec<SensitiveMatch> {
    let mut matches = Vec::new();
    for line in &result.lines {
        let mut line_hits = scan_line_text(&line.text);
        if line_hits.is_empty() {
            continue;
        }
        line_hits.sort_by_key(|(start, _, _)| *start);
        for (byte_start, byte_end, kind) in line_hits {
            if let Some(rect) = span_byte_range_to_rect(line, byte_start, byte_end) {
                matches.push(SensitiveMatch {
                    kind,
                    matched_text: line.text[byte_start..byte_end].to_string(),
                    rect,
                });
            }
        }
    }
    detect_label_paired_boxes(result, &mut matches);
    matches
}

fn scan_line_text(text: &str) -> Vec<(usize, usize, SensitiveKind)> {
    let mut candidates: Vec<(usize, usize, SensitiveKind, u8)> = Vec::new();
    let bytes = text.as_bytes();
    let n = bytes.len();

    // 1. API keys / tokens
    let mut i = 0usize;
    while i < n {
        if is_token_char(bytes[i]) && (i == 0 || !is_token_char(bytes[i - 1])) {
            let mut end = i;
            while end < n && is_token_char(bytes[end]) {
                end += 1;
            }
            let tok = &text[i..end];
            if is_api_secret_token(tok) {
                candidates.push((i, end, SensitiveKind::ApiKey, 100));
            }
            i = end;
        } else {
            i += 1;
        }
    }

    // 2. Email addresses
    for (idx, _) in text.match_indices('@') {
        let mut s = idx;
        while s > 0 && is_email_local_char(bytes[s - 1]) {
            s -= 1;
        }
        let mut e = idx + 1;
        while e < n && is_email_domain_char(bytes[e]) {
            e += 1;
        }
        let local = &text[s..idx];
        let domain = &text[idx + 1..e];
        if !local.is_empty()
            && !local.starts_with('.')
            && !local.ends_with('.')
            && domain.contains('.')
            && !domain.starts_with('.')
            && !domain.ends_with('.')
            && domain.rsplit_once('.').is_some_and(|(_, tld)| {
                tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic())
            })
        {
            candidates.push((s, e, SensitiveKind::Email, 90));
        }
    }

    // 3. Numeric identifiers: ID Card (18), Bank Card (16..19 Luhn), Chinese Mobile Phone (11), IPv4
    i = 0;
    while i < n {
        if bytes[i].is_ascii_digit() && (i == 0 || !is_ident_boundary_blocking(bytes[i - 1])) {
            // Check grouped digits (for phone "138 0013 8000", "+86 157...", "0086...", or card "6222 0210 ...")
            if let Some((end, digits_only)) = read_grouped_digits(text, i) {
                let dlen = digits_only.len();
                let next_ok = end == n || !is_ident_boundary_blocking(bytes[end]);
                if next_ok {
                    if dlen == 18 && is_valid_cn_id(&digits_only) {
                        candidates.push((i, end, SensitiveKind::IdCard, 85));
                    } else if (16..=19).contains(&dlen) && luhn_valid(&digits_only) {
                        candidates.push((i, end, SensitiveKind::BankCard, 80));
                    } else if dlen == 13
                        && digits_only.starts_with("86")
                        && is_valid_cn_phone(&digits_only[2..])
                    {
                        let start = if i > 0 && bytes[i - 1] == b'+' {
                            i - 1
                        } else {
                            i
                        };
                        candidates.push((start, end, SensitiveKind::Phone, 78));
                    } else if dlen == 15
                        && digits_only.starts_with("0086")
                        && is_valid_cn_phone(&digits_only[4..])
                    {
                        candidates.push((i, end, SensitiveKind::Phone, 78));
                    } else if dlen == 11 && is_valid_cn_phone(&digits_only) {
                        candidates.push((i, end, SensitiveKind::Phone, 75));
                    }
                }
            }

            // Check hyphenated Chinese landline (e.g. 010-88887777 or 0755-86665555)
            if let Some(end) = try_parse_cn_landline_span(bytes, i) {
                candidates.push((i, end, SensitiveKind::Phone, 72));
            }

            // Check 18-char CN ID ending with X/x
            if i + 18 <= n {
                let slice = &bytes[i..i + 18];
                if slice[..17].iter().all(|b| b.is_ascii_digit())
                    && matches!(slice[17], b'X' | b'x' | b'0'..=b'9')
                    && (i + 18 == n || !bytes[i + 18].is_ascii_alphanumeric())
                {
                    let id_str = &text[i..i + 18];
                    if is_valid_cn_id(id_str) {
                        candidates.push((i, i + 18, SensitiveKind::IdCard, 85));
                    }
                }
            }

            // Check IPv4 a.b.c.d
            if let Some(end) = try_parse_ipv4_span(bytes, i) {
                let prev_dot =
                    i > 0 && (bytes[i - 1] == b'.' || bytes[i - 1].is_ascii_alphanumeric());
                let next_dot =
                    end < n && (bytes[end] == b'.' || bytes[end].is_ascii_alphanumeric());
                if !prev_dot && !next_dot {
                    candidates.push((i, end, SensitiveKind::IpAddress, 60));
                }
            }
        }
        i += 1;
    }

    // Deduplicate overlapping byte spans by highest priority, then earliest start.
    candidates.sort_by(|a, b| b.3.cmp(&a.3).then_with(|| a.0.cmp(&b.0)));
    let mut accepted: Vec<(usize, usize, SensitiveKind)> = Vec::new();
    for (s, e, kind, _) in candidates {
        if !accepted.iter().any(|&(as_, ae, _)| s < ae && e > as_) {
            accepted.push((s, e, kind));
        }
    }
    accepted
}

fn is_token_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.')
}

fn is_email_local_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'%' | b'+' | b'-')
}

fn is_email_domain_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-')
}

fn is_ident_boundary_blocking(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn is_api_secret_token(tok: &str) -> bool {
    if tok.len() >= 18
        && (tok.starts_with("sk-")
            || tok.starts_with("ghp_")
            || tok.starts_with("gho_")
            || tok.starts_with("ghu_")
            || tok.starts_with("github_pat_")
            || tok.starts_with("AIza")
            || tok.starts_with("xoxb-")
            || tok.starts_with("xoxp-")
            || tok.starts_with("xoxa-"))
    {
        return true;
    }
    if tok.len() == 20
        && tok.starts_with("AKIA")
        && tok[4..]
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
    {
        return true;
    }
    if tok.starts_with("eyJ") && tok.len() >= 24 && tok.split('.').count() == 3 {
        return true;
    }
    false
}

fn read_grouped_digits(text: &str, start: usize) -> Option<(usize, String)> {
    let bytes = text.as_bytes();
    let mut digits = String::new();
    let mut pos = start;
    let mut last_was_sep = false;
    while pos < bytes.len() {
        let b = bytes[pos];
        if b.is_ascii_digit() {
            digits.push(b as char);
            last_was_sep = false;
            pos += 1;
        } else if matches!(b, b' ' | b'-')
            && !last_was_sep
            && pos + 1 < bytes.len()
            && bytes[pos + 1].is_ascii_digit()
        {
            last_was_sep = true;
            pos += 1;
        } else {
            break;
        }
    }
    if digits.len() >= 11 {
        Some((pos, digits))
    } else {
        None
    }
}

fn is_valid_cn_phone(digits: &str) -> bool {
    let b = digits.as_bytes();
    b.len() == 11 && b[0] == b'1' && matches!(b[1], b'3'..=b'9')
}

fn is_valid_cn_id(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 18 || b[0] < b'1' || b[0] > b'9' {
        return false;
    }
    let year: u32 = s[6..10].parse().unwrap_or(0);
    let month: u32 = s[10..12].parse().unwrap_or(0);
    let day: u32 = s[12..14].parse().unwrap_or(0);
    (1900..=2099).contains(&year) && (1..=12).contains(&month) && (1..=31).contains(&day)
}

fn luhn_valid(digits: &str) -> bool {
    let mut sum = 0u32;
    let mut dbl = false;
    for b in digits.bytes().rev() {
        if !b.is_ascii_digit() {
            return false;
        }
        let mut d = (b - b'0') as u32;
        if dbl {
            d *= 2;
            if d > 9 {
                d -= 9;
            }
        }
        sum += d;
        dbl = !dbl;
    }
    sum > 0 && sum.is_multiple_of(10)
}

fn try_parse_ipv4_span(bytes: &[u8], start: usize) -> Option<usize> {
    let mut pos = start;
    for octet_idx in 0..4 {
        if octet_idx > 0 {
            if pos >= bytes.len() || bytes[pos] != b'.' {
                return None;
            }
            pos += 1;
        }
        let d_start = pos;
        let mut val: u16 = 0;
        let mut count = 0usize;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() && count < 3 {
            val = val * 10 + (bytes[pos] - b'0') as u16;
            pos += 1;
            count += 1;
        }
        if count == 0 || val > 255 || (pos < bytes.len() && bytes[pos].is_ascii_digit()) {
            return None;
        }
        if count > 1 && bytes[d_start] == b'0' {
            return None;
        }
    }
    Some(pos)
}

fn try_parse_cn_landline_span(bytes: &[u8], start: usize) -> Option<usize> {
    if start >= bytes.len() || bytes[start] != b'0' {
        return None;
    }
    let mut pos = start + 1;
    let mut area_digits = 1usize;
    while pos < bytes.len() && bytes[pos].is_ascii_digit() && area_digits < 4 {
        pos += 1;
        area_digits += 1;
    }
    if !(3..=4).contains(&area_digits) || pos >= bytes.len() || bytes[pos] != b'-' {
        return None;
    }
    pos += 1;
    let mut local_digits = 0usize;
    while pos < bytes.len() && bytes[pos].is_ascii_digit() && local_digits < 8 {
        pos += 1;
        local_digits += 1;
    }
    if !(7..=8).contains(&local_digits) {
        return None;
    }
    if pos < bytes.len() && (is_ident_boundary_blocking(bytes[pos]) || bytes[pos] == b'-') {
        return None;
    }
    Some(pos)
}

fn normalize_form_label(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '*' | '•' | '·' | ':' | '：' | '?' | '？' | 'ⓘ' | '\u{2460}'..='\u{2473}'
            )
    });
    trimmed.to_ascii_lowercase()
}

fn classify_sensitive_label(raw: &str) -> Option<SensitiveKind> {
    let norm = normalize_form_label(raw);
    match norm.as_str() {
        "证件号码" | "证件号" | "身份证号" | "身份证号码" | "身份证" | "护照号" | "港澳通行证"
        | "台胞证" | "id number" | "id no" | "ssn" => Some(SensitiveKind::IdCard),
        "手机" | "手机号" | "手机号码" | "联系电话" | "电话" | "电话号码" | "移动电话" | "座机"
        | "phone" | "mobile" | "tel" => Some(SensitiveKind::Phone),
        "银行卡" | "银行卡号" | "卡号" | "银行账号" | "收款账号" | "对公账号" | "card number"
        | "bank account" => Some(SensitiveKind::BankCard),
        "邮箱" | "电子邮箱" | "邮件" | "email" | "e-mail" => Some(SensitiveKind::Email),
        "密码" | "口令" | "密钥" | "私钥" | "accesskey" | "secret" | "secretkey" | "appsecret"
        | "api key" | "apikey" | "token" | "password" | "passwd" => Some(SensitiveKind::ApiKey),
        _ => None,
    }
}

fn is_plausible_sensitive_value(kind: SensitiveKind, raw_val: &str) -> bool {
    let trimmed = raw_val.trim();
    if trimmed.is_empty() || classify_sensitive_label(trimmed).is_some() {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "-" | "—" | "none" | "null" | "n/a" | "暂无" | "未设置"
    ) || lower.contains("请输入")
        || lower.contains("请填写")
        || lower.contains("yyyy")
        || lower.contains("mm-dd")
        || lower.contains("点击查看")
    {
        return false;
    }

    let digit_count = trimmed.bytes().filter(|b| b.is_ascii_digit()).count();
    let alnum_count = trimmed
        .bytes()
        .filter(|b| b.is_ascii_alphanumeric())
        .count();
    match kind {
        SensitiveKind::IdCard => digit_count >= 6 || (alnum_count >= 8 && digit_count >= 4),
        SensitiveKind::Phone => digit_count >= 7,
        SensitiveKind::BankCard => digit_count >= 10,
        SensitiveKind::Email => trimmed.contains('@') && trimmed.len() >= 5,
        SensitiveKind::ApiKey => {
            let ascii_non_ws = trimmed
                .bytes()
                .filter(|b| b.is_ascii() && !b.is_ascii_whitespace())
                .count();
            trimmed.chars().count() >= 4 && (ascii_non_ws >= 3 || trimmed.contains('*'))
        }
        SensitiveKind::IpAddress => digit_count >= 4 && trimmed.contains('.'),
    }
}

fn rect_area(r: Rect) -> i64 {
    r.width.max(0) as i64 * r.height.max(0) as i64
}

fn overlaps_existing_half(matches: &[SensitiveMatch], rect: Rect) -> bool {
    let r_area = rect_area(rect);
    matches.iter().any(|m| {
        let ix0 = m.rect.x.max(rect.x);
        let iy0 = m.rect.y.max(rect.y);
        let ix1 = (m.rect.x + m.rect.width).min(rect.x + rect.width);
        let iy1 = (m.rect.y + m.rect.height).min(rect.y + rect.height);
        if ix1 <= ix0 || iy1 <= iy0 {
            return false;
        }
        let inter = (ix1 - ix0) as i64 * (iy1 - iy0) as i64;
        let min_area = rect_area(m.rect).min(r_area).max(1);
        inter * 2 >= min_area
    })
}

fn detect_label_paired_boxes(result: &OcrResult, matches: &mut Vec<SensitiveMatch>) {
    // 1. Inline "Label: Value" / "Label：Value" / "Label=Value" on a single line
    for line in &result.lines {
        let Some(sep_idx) = line.text.find([':', '：', '=']) else {
            continue;
        };
        let sep_len = line.text[sep_idx..]
            .chars()
            .next()
            .map(char::len_utf8)
            .unwrap_or(1);
        let Some(kind) = classify_sensitive_label(&line.text[..sep_idx]) else {
            continue;
        };
        let after = &line.text[sep_idx + sep_len..];
        let trimmed_start = after.len() - after.trim_start().len();
        let val_trimmed = after.trim();
        if !is_plausible_sensitive_value(kind, val_trimmed) {
            continue;
        }
        let val_start = sep_idx + sep_len + trimmed_start;
        let val_end = val_start + val_trimmed.len();
        if let Some(rect) = span_byte_range_to_rect(line, val_start, val_end) {
            if !overlaps_existing_half(matches, rect) {
                matches.push(SensitiveMatch {
                    kind,
                    matched_text: val_trimmed.to_string(),
                    rect,
                });
            }
        }
    }

    // 2. Stacked or adjacent form "Label" line paired with separate "Value" line
    for (i, l) in result.lines.iter().enumerate() {
        let Some(kind) = classify_sensitive_label(&l.text) else {
            continue;
        };
        let mut best: Option<(f32, usize)> = None;
        for (j, v) in result.lines.iter().enumerate() {
            if i == j || !is_plausible_sensitive_value(kind, &v.text) {
                continue;
            }
            let dy = v.rect.y - (l.rect.y + l.rect.height);
            let max_dy = (l.rect.height * 2.8).max(40.0);
            let horiz_overlap =
                (l.rect.x + l.rect.width).min(v.rect.x + v.rect.width) - l.rect.x.max(v.rect.x);
            let aligned_below = (v.rect.x - l.rect.x).abs() <= (l.rect.width * 1.2).max(48.0)
                || horiz_overlap > 0.0;

            let candidate_score = if (-4.0..=max_dy).contains(&dy) && aligned_below {
                Some(dy.max(0.0) + (v.rect.x - l.rect.x).abs() * 0.35)
            } else {
                let l_cy = l.rect.y + l.rect.height * 0.5;
                let v_cy = v.rect.y + v.rect.height * 0.5;
                let dx = v.rect.x - (l.rect.x + l.rect.width);
                let max_dx = (l.rect.height * 10.0).max(160.0);
                if (v_cy - l_cy).abs() <= l.rect.height.max(v.rect.height) * 0.75
                    && (-4.0..=max_dx).contains(&dx)
                {
                    Some(dx.max(0.0) + (v_cy - l_cy).abs() * 2.0)
                } else {
                    None
                }
            };

            if let Some(score) = candidate_score {
                if best.is_none_or(|(best_score, _)| score < best_score) {
                    best = Some((score, j));
                }
            }
        }

        if let Some((_, best_idx)) = best {
            let v = &result.lines[best_idx];
            let rect = padded_ocr_rect(v.rect);
            if !overlaps_existing_half(matches, rect) {
                matches.push(SensitiveMatch {
                    kind,
                    matched_text: v.text.trim().to_string(),
                    rect,
                });
            }
        }
    }
}

fn span_byte_range_to_rect(line: &OcrLine, byte_start: usize, byte_end: usize) -> Option<Rect> {
    if line.text.is_empty() || byte_start >= byte_end || byte_end > line.text.len() {
        return None;
    }
    // Check if word-level boxes map cleanly across this line.
    if !line.words.is_empty() {
        let joined_len: usize = line.words.iter().map(|w| w.text.chars().count()).sum();
        let line_non_ws: usize = line.text.chars().filter(|c| !c.is_whitespace()).count();
        if joined_len == line_non_ws && joined_len > 0 {
            let start_non_ws = line.text[..byte_start]
                .chars()
                .filter(|c| !c.is_whitespace())
                .count();
            let span_non_ws = line.text[byte_start..byte_end]
                .chars()
                .filter(|c| !c.is_whitespace())
                .count();
            let end_non_ws = start_non_ws + span_non_ws;
            let mut acc_chars = 0usize;
            let mut union_rect: Option<OcrRect> = None;
            for word in &line.words {
                let wc = word.text.chars().count();
                let w_start = acc_chars;
                let w_end = acc_chars + wc;
                acc_chars = w_end;
                if wc == 0 || w_end <= start_non_ws || w_start >= end_non_ws {
                    continue;
                }
                let clip_s = start_non_ws.saturating_sub(w_start) as f32 / wc as f32;
                let clip_e = (end_non_ws.min(w_end) - w_start) as f32 / wc as f32;
                let x0 = word.rect.x + word.rect.width * clip_s;
                let x1 = word.rect.x + word.rect.width * clip_e;
                let part = OcrRect {
                    x: x0,
                    y: word.rect.y,
                    width: (x1 - x0).max(4.0),
                    height: word.rect.height,
                };
                union_rect = Some(match union_rect {
                    None => part,
                    Some(prev) => {
                        let min_x = prev.x.min(part.x);
                        let min_y = prev.y.min(part.y);
                        let max_x = (prev.x + prev.width).max(part.x + part.width);
                        let max_y = (prev.y + prev.height).max(part.y + part.height);
                        OcrRect {
                            x: min_x,
                            y: min_y,
                            width: max_x - min_x,
                            height: max_y - min_y,
                        }
                    }
                });
            }
            if let Some(r) = union_rect {
                return Some(padded_ocr_rect(r));
            }
        }
    }

    // Fallback: proportional char offset across line bounding box.
    let total_units: f32 = line.text.chars().map(char_visual_units).sum();
    if total_units <= 0.0 || line.rect.width <= 0.0 || line.rect.height <= 0.0 {
        return None;
    }
    let before_units: f32 = line.text[..byte_start].chars().map(char_visual_units).sum();
    let span_units: f32 = line.text[byte_start..byte_end]
        .chars()
        .map(char_visual_units)
        .sum();
    let x0 = line.rect.x + line.rect.width * (before_units / total_units);
    let w = (line.rect.width * (span_units / total_units)).max(6.0);
    Some(padded_ocr_rect(OcrRect {
        x: x0,
        y: line.rect.y,
        width: w,
        height: line.rect.height,
    }))
}

fn char_visual_units(c: char) -> f32 {
    if c.is_ascii() {
        1.0
    } else {
        1.85
    }
}

fn padded_ocr_rect(r: OcrRect) -> Rect {
    let x = (r.x - 3.0).floor().max(0.0) as i32;
    let y = (r.y - 2.0).floor().max(0.0) as i32;
    let right = (r.x + r.width + 3.0).ceil() as i32;
    let bottom = (r.y + r.height + 2.0).ceil() as i32;
    Rect::new(x, y, (right - x).max(6), (bottom - y).max(6))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_result(lines: &[&str]) -> OcrResult {
        OcrResult {
            engine: "paddle-onnx-ocr".into(),
            language: "multilingual-ppocrv6".into(),
            angle_deg: None,
            text: lines.join("\n"),
            lines: lines
                .iter()
                .enumerate()
                .map(|(i, t)| OcrLine {
                    text: (*t).to_string(),
                    rect: OcrRect {
                        x: 20.0,
                        y: (i as f32) * 32.0 + 10.0,
                        width: (t.len() as f32) * 10.0,
                        height: 22.0,
                    },
                    words: Vec::new(),
                })
                .collect(),
        }
    }

    #[test]
    fn detects_api_keys_email_phone_id_ip_and_ignores_benign_versions() {
        let res = mk_result(&[
            "API_KEY = sk-proj-abc123def456ghi789",
            "联系邮箱: alice.dev@example.com 电话: 138-0013-8000",
            "身份证: 11010519900307123X 服务器: 192.168.10.24",
            "版本号 v1.0.0.25 不应误报为 IP",
        ]);
        let hits = detect_sensitive_boxes(&res);
        assert!(hits
            .iter()
            .any(|h| h.kind == SensitiveKind::ApiKey && h.matched_text.starts_with("sk-proj-")));
        assert!(hits
            .iter()
            .any(|h| h.kind == SensitiveKind::Email && h.matched_text == "alice.dev@example.com"));
        assert!(hits
            .iter()
            .any(|h| h.kind == SensitiveKind::Phone && h.matched_text == "138-0013-8000"));
        assert!(hits
            .iter()
            .any(|h| h.kind == SensitiveKind::IdCard && h.matched_text == "11010519900307123X"));
        assert!(hits
            .iter()
            .any(|h| h.kind == SensitiveKind::IpAddress && h.matched_text == "192.168.10.24"));
        assert!(!hits.iter().any(|h| h.matched_text == "1.0.0.25"));
    }

    #[test]
    fn detects_cn_intl_phone_and_form_label_paired_id_without_false_positives() {
        let mk_line = |text: &str, x: f32, y: f32, width: f32, height: f32| OcrLine {
            text: text.to_string(),
            rect: OcrRect {
                x,
                y,
                width,
                height,
            },
            words: Vec::new(),
        };

        let res = OcrResult {
            engine: "paddle-onnx-ocr".into(),
            language: "multilingual-ppocrv6".into(),
            angle_deg: None,
            text: String::new(),
            lines: vec![
                // Form layout matching real enterprise HR profile screen
                mk_line("姓名格式", 519.3, 147.7, 44.3, 15.9),
                mk_line("姓名合并格式", 519.0, 163.0, 67.0, 16.6),
                mk_line("证件类型", 754.4, 282.5, 41.2, 15.8),
                mk_line("Q", 754.4, 297.0, 12.0, 15.0),
                mk_line("证件号码", 284.8, 329.8, 50.4, 14.1),
                mk_line("34062164564645646", 284.5, 345.1, 99.0, 14.6),
                mk_line("生日", 519.0, 330.0, 28.0, 15.0),
                mk_line("yyyy-MM-dd", 519.0, 345.0, 72.0, 15.0),
                mk_line("手机", 519.6, 463.3, 34.8, 15.4),
                mk_line("+8615762805711", 519.5, 478.8, 96.0, 14.6),
                mk_line("邮箱", 753.6, 463.3, 35.9, 15.5),
                // Additional phone variants & inline label: value
                mk_line("备用电话: +86 138-0013-8000", 20.0, 520.0, 220.0, 16.0),
                mk_line("国际区号 008613900139000", 20.0, 550.0, 220.0, 16.0),
                mk_line("证件号码：110105199003071234", 20.0, 580.0, 220.0, 16.0),
                mk_line("座机 0755-86665555", 20.0, 610.0, 160.0, 16.0),
            ],
        };

        let hits = detect_sensitive_boxes(&res);

        // +8615762805711 must be detected once (not duplicated by both regex & 手机 label)
        let intl_phone_hits: Vec<_> = hits
            .iter()
            .filter(|h| h.matched_text == "+8615762805711")
            .collect();
        assert_eq!(intl_phone_hits.len(), 1);
        assert_eq!(intl_phone_hits[0].kind, SensitiveKind::Phone);

        assert!(hits
            .iter()
            .any(|h| h.kind == SensitiveKind::Phone && h.matched_text == "+86 138-0013-8000"));
        assert!(hits
            .iter()
            .any(|h| h.kind == SensitiveKind::Phone && h.matched_text == "008613900139000"));
        assert!(hits
            .iter()
            .any(|h| h.kind == SensitiveKind::Phone && h.matched_text == "0755-86665555"));

        // 17-digit test ID under 证件号码 must be paired via form label
        assert!(hits
            .iter()
            .any(|h| h.kind == SensitiveKind::IdCard && h.matched_text == "34062164564645646"));

        // Inline label: value must redact the value only
        let inline_id = hits
            .iter()
            .find(|h| h.matched_text == "110105199003071234")
            .expect("inline ID match");
        assert!(inline_id.rect.x > 60);

        // Negative controls must NOT trigger false positives
        assert!(!hits.iter().any(|h| h.matched_text == "姓名合并格式"));
        assert!(!hits.iter().any(|h| h.matched_text == "yyyy-MM-dd"));
        assert!(!hits.iter().any(|h| h.matched_text == "Q"));
        assert!(!hits.iter().any(|h| h.matched_text == "邮箱"));
    }
}
