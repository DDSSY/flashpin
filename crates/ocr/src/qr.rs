use capture::CapturedImage;

/// Detects and decodes all QR codes visible inside `image`.
pub fn detect_qr_codes(image: &CapturedImage) -> Vec<String> {
    if image.width < 16 || image.height < 16 {
        return Vec::new();
    }
    let w = image.width as usize;
    let h = image.height as usize;
    let bgra = &image.bgra;
    if bgra.len() < w * h * 4 {
        return Vec::new();
    }

    let mut prepared = rqrr::PreparedImage::prepare_from_greyscale(w, h, |x, y| {
        let idx = (y * w + x) * 4;
        let b = bgra[idx] as u32;
        let g = bgra[idx + 1] as u32;
        let r = bgra[idx + 2] as u32;
        ((r * 77 + g * 150 + b * 29) >> 8) as u8
    });

    let grids = prepared.detect_grids();
    let mut results = Vec::new();
    for grid in grids {
        if let Ok((_meta, content)) = grid.decode() {
            if !content.is_empty() && !results.contains(&content) {
                results.push(content);
            }
        }
    }
    results
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detect_qr_codes_handles_tiny_and_blank_images_safely() {
        let tiny = CapturedImage::new_filled(8, 8, [255, 255, 255, 255]).unwrap();
        assert!(detect_qr_codes(&tiny).is_empty());

        let blank = CapturedImage::new_filled(128, 128, [240, 240, 240, 255]).unwrap();
        assert!(detect_qr_codes(&blank).is_empty());
    }
}
