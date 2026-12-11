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
/// ID cards, IPv4 addresses, Luhn-valid bank cards) and returns crop-local `Rect`s ready for redaction.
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
            // Check grouped digits (for phone "138 0013 8000" or card "6222 0210 ...")
            if let Some((end, digits_only)) = read_grouped_digits(text, i) {
                let dlen = digits_only.len();
                let next_ok = end == n || !is_ident_boundary_blocking(bytes[end]);
                if next_ok {
                    if dlen == 18 && is_valid_cn_id(&digits_only) {
                        candidates.push((i, end, SensitiveKind::IdCard, 85));
                    } else if (16..=19).contains(&dlen) && luhn_valid(&digits_only) {
                        candidates.push((i, end, SensitiveKind::BankCard, 80));
                    } else if dlen == 11 && is_valid_cn_phone(&digits_only) {
                        candidates.push((i, end, SensitiveKind::Phone, 75));
                    }
                }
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
}
