use ocr::{OcrLine, OcrRect};

/// View & interaction state for a borderless topmost Pin window.
#[derive(Debug, Clone)]
pub struct PinViewState {
    pub base_width: u32,
    pub base_height: u32,
    pub scale: f32,
    pub opacity: f32,
    pub always_on_top: bool,
    pub click_through: bool,
    pub show_ocr_boxes: bool,
    pub collapsed: bool,
}

impl PinViewState {
    pub fn new(base_width: u32, base_height: u32) -> Self {
        Self {
            base_width: base_width.max(1),
            base_height: base_height.max(1),
            scale: 1.0,
            opacity: 1.0,
            always_on_top: true,
            click_through: false,
            show_ocr_boxes: false,
            collapsed: false,
        }
    }

    pub fn adjust_scale(&mut self, scroll_steps: f32) -> f32 {
        self.scale = (self.scale * 1.1_f32.powf(scroll_steps)).clamp(0.2, 8.0);
        self.scale
    }

    pub fn adjust_opacity(&mut self, scroll_steps: f32) -> f32 {
        self.opacity = (self.opacity + scroll_steps * 0.05).clamp(0.15, 1.0);
        self.opacity
    }

    pub fn reset_view(&mut self) {
        self.scale = 1.0;
        self.opacity = 1.0;
    }

    pub fn window_size_px(&self) -> (u32, u32) {
        if self.collapsed {
            return (112, 112);
        }
        let w = (self.base_width as f32 * self.scale).round() as u32;
        let h = (self.base_height as f32 * self.scale).round() as u32;
        (w.max(48), h.max(48))
    }
}

/// Selected word boxes and concatenated text from an on-image OCR drag gesture.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SelectedOcrSpan {
    pub word_rects: Vec<OcrRect>,
    pub text: String,
}

/// Selects OCR words/lines intersecting the `(start_img, end_img)` drag rectangle
/// in original pinned-image pixel coordinates.
pub fn select_ocr_words_in_drag(
    lines: &[OcrLine],
    start_img: (f32, f32),
    end_img: (f32, f32),
) -> SelectedOcrSpan {
    let mut x0 = start_img.0.min(end_img.0);
    let mut y0 = start_img.1.min(end_img.1);
    let mut x1 = start_img.0.max(end_img.0);
    let mut y1 = start_img.1.max(end_img.1);

    if (x1 - x0) < 2.0 && (y1 - y0) < 2.0 {
        x0 -= 2.0;
        y0 -= 2.0;
        x1 += 2.0;
        y1 += 2.0;
    }

    let sel = OcrRect {
        x: x0,
        y: y0,
        width: (x1 - x0).max(1.0),
        height: (y1 - y0).max(1.0),
    };

    let mut word_rects = Vec::new();
    let mut out_lines = Vec::new();

    for line in lines {
        if line.words.is_empty() {
            if rects_intersect(line.rect, sel) && !line.text.trim().is_empty() {
                word_rects.push(line.rect);
                out_lines.push(line.text.clone());
            }
            continue;
        }

        let mut line_words: Vec<&str> = Vec::new();
        for word in &line.words {
            if rects_intersect(word.rect, sel) && !word.text.is_empty() {
                word_rects.push(word.rect);
                line_words.push(word.text.as_str());
            }
        }
        if !line_words.is_empty() {
            out_lines.push(join_ocr_words(&line_words));
        }
    }

    SelectedOcrSpan {
        word_rects,
        text: out_lines.join("\n"),
    }
}

/// Returns `true` if `img_pt` lies over any recognized OCR line rectangle (padded by 2 px).
pub fn point_hits_ocr_text(lines: &[OcrLine], img_pt: (f32, f32)) -> bool {
    let pad = 2.0_f32;
    lines.iter().any(|line| {
        img_pt.0 >= line.rect.x - pad
            && img_pt.0 <= line.rect.x + line.rect.width + pad
            && img_pt.1 >= line.rect.y - pad
            && img_pt.1 <= line.rect.y + line.rect.height + pad
    })
}

fn rects_intersect(a: OcrRect, b: OcrRect) -> bool {
    a.x < b.x + b.width && a.x + a.width > b.x && a.y < b.y + b.height && a.y + a.height > b.y
}

fn join_ocr_words(words: &[&str]) -> String {
    let mut out = String::new();
    for &w in words {
        if let (Some(prev), Some(next)) = (out.chars().last(), w.chars().next()) {
            let both_ascii = prev.is_ascii_alphanumeric() && next.is_ascii_alphanumeric();
            let punct_ascii = prev.is_ascii_punctuation() && next.is_ascii_alphanumeric();
            if (both_ascii || punct_ascii) && !out.ends_with(' ') {
                out.push(' ');
            }
        }
        out.push_str(w);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocr::OcrWord;

    #[test]
    fn scale_and_opacity_clamp_within_bounds() {
        let mut st = PinViewState::new(400, 300);
        assert!(!st.show_ocr_boxes);
        assert_eq!(st.window_size_px(), (400, 300));

        st.adjust_scale(100.0);
        assert!((st.scale - 8.0).abs() < 1e-4);
        assert_eq!(st.window_size_px(), (3200, 2400));

        st.adjust_scale(-200.0);
        assert!((st.scale - 0.2).abs() < 1e-4);
        assert_eq!(st.window_size_px(), (80, 60));

        st.adjust_opacity(-100.0);
        assert!((st.opacity - 0.15).abs() < 1e-4);
        st.adjust_opacity(100.0);
        assert!((st.opacity - 1.0).abs() < 1e-4);

        st.reset_view();
        assert!((st.scale - 1.0).abs() < 1e-4);
        assert!((st.opacity - 1.0).abs() < 1e-4);
    }

    #[test]
    fn drag_select_ocr_words_extracts_exact_cjk_and_latin_substring() {
        let lines = vec![
            OcrLine {
                text: "Hello World 你好世界".into(),
                rect: OcrRect {
                    x: 10.0,
                    y: 10.0,
                    width: 240.0,
                    height: 24.0,
                },
                words: vec![
                    OcrWord {
                        text: "Hello".into(),
                        rect: OcrRect {
                            x: 10.0,
                            y: 10.0,
                            width: 50.0,
                            height: 24.0,
                        },
                    },
                    OcrWord {
                        text: "World".into(),
                        rect: OcrRect {
                            x: 70.0,
                            y: 10.0,
                            width: 55.0,
                            height: 24.0,
                        },
                    },
                    OcrWord {
                        text: "你".into(),
                        rect: OcrRect {
                            x: 135.0,
                            y: 10.0,
                            width: 24.0,
                            height: 24.0,
                        },
                    },
                    OcrWord {
                        text: "好".into(),
                        rect: OcrRect {
                            x: 160.0,
                            y: 10.0,
                            width: 24.0,
                            height: 24.0,
                        },
                    },
                    OcrWord {
                        text: "世".into(),
                        rect: OcrRect {
                            x: 185.0,
                            y: 10.0,
                            width: 24.0,
                            height: 24.0,
                        },
                    },
                ],
            },
            OcrLine {
                text: "第二行".into(),
                rect: OcrRect {
                    x: 10.0,
                    y: 44.0,
                    width: 80.0,
                    height: 24.0,
                },
                words: Vec::new(),
            },
        ];

        let span = select_ocr_words_in_drag(&lines, (75.0, 12.0), (180.0, 28.0));
        assert_eq!(span.text, "World你好");
        assert_eq!(span.word_rects.len(), 3);
    }

    #[test]
    fn drag_select_ocr_falls_back_to_line_rect_when_words_empty() {
        let lines = vec![OcrLine {
            text: "Fallback Line".into(),
            rect: OcrRect {
                x: 20.0,
                y: 30.0,
                width: 140.0,
                height: 22.0,
            },
            words: Vec::new(),
        }];

        assert!(point_hits_ocr_text(&lines, (50.0, 40.0)));
        assert!(!point_hits_ocr_text(&lines, (5.0, 5.0)));

        let span = select_ocr_words_in_drag(&lines, (30.0, 35.0), (80.0, 45.0));
        assert_eq!(span.text, "Fallback Line");
        assert_eq!(span.word_rects.len(), 1);
    }
}
