use std::sync::{Arc, OnceLock};

use eframe::egui;
use egui::{
    Align2, Color32, CornerRadius, FontFamily, FontId, Pos2, Rect, Sense, Stroke, StrokeKind, Vec2,
};

use crate::theme;

const APP_ICON_PNG: &[u8] = include_bytes!("../assets/app_icon_256.png");
static DECODED_APP_ICON: OnceLock<image::RgbaImage> = OnceLock::new();
static APP_ICON_CACHE: OnceLock<Arc<egui::IconData>> = OnceLock::new();

/// Renders the modernized FlashPin squircle brand icon at `size x size` RGBA8 pixels.
pub fn render_app_icon_rgba(size: u32) -> Vec<u8> {
    let size = size.max(1);
    let base = DECODED_APP_ICON.get_or_init(|| {
        image::load_from_memory_with_format(APP_ICON_PNG, image::ImageFormat::Png)
            .expect("embedded app_icon_256.png must decode")
            .into_rgba8()
    });
    if base.width() == size && base.height() == size {
        return base.as_raw().clone();
    }
    image::imageops::resize(base, size, size, image::imageops::FilterType::Lanczos3).into_raw()
}

/// Shared 64x64 viewport icon attached to all `eframe` windows.
pub fn app_icon_data() -> Arc<egui::IconData> {
    APP_ICON_CACHE
        .get_or_init(|| {
            Arc::new(egui::IconData {
                rgba: render_app_icon_rgba(64),
                width: 64,
                height: 64,
            })
        })
        .clone()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconKind {
    Select,
    Rect,
    Ellipse,
    Arrow,
    Brush,
    Highlighter,
    Mosaic,
    Blur,
    Text,
    StepNumber,
    Undo,
    Redo,
    Copy,
    Pin,
    Ocr,
    Save,
    Close,
    Drawer,
    Check,
    Scroll,
    Eraser,
    Record,
    Rotate,
    FlipH,
    FlipV,
    Annotate,
    Qr,
    Collapse,
    UndoStep,
    Crop,
    ColorPicker,
    Translate,
    Search,
    Folder,
    Trash,
    Pause,
    Play,
    Sliders,
    Keyboard,
    Video,
    Sparkles,
    Spotlight,
    RoundedCorner,
    Info,
    Shield,
    Beautify,
    Compare,
    DragOut,
    Loupe,
    Watermark,
    Audio,
    Mic,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum IconButtonTone {
    #[default]
    Default,
    Accent,
    Success,
    Danger,
}

/// Maps each `IconKind` to its verified official Windows 11 `Segoe Fluent Icons` glyph codepoint.
pub fn icon_glyph(icon: IconKind) -> char {
    match icon {
        IconKind::Select => '\u{E8B0}',
        IconKind::Rect => '\u{E739}',
        IconKind::Ellipse => '\u{EA3A}',
        IconKind::Arrow => '\u{E8AD}',
        IconKind::Brush => '\u{EE56}',
        IconKind::Highlighter => '\u{E7E6}',
        IconKind::Mosaic => '\u{F0E2}',
        IconKind::Blur => '\u{EB42}',
        IconKind::Text => '\u{E8D2}',
        IconKind::StepNumber => '\u{E8FD}',
        IconKind::Undo => '\u{E7A7}',
        IconKind::Redo => '\u{E7A6}',
        IconKind::Copy => '\u{E8C8}',
        IconKind::Pin => '\u{E718}',
        IconKind::Ocr => '\u{E8C1}',
        IconKind::Save => '\u{E74E}',
        IconKind::Close => '\u{E711}',
        IconKind::Drawer => '\u{E8A5}',
        IconKind::Check => '\u{E73E}',
        IconKind::Scroll => '\u{E8CB}',
        IconKind::Eraser => '\u{E75C}',
        IconKind::Record => '\u{E7C8}',
        IconKind::Rotate => '\u{E7AD}',
        IconKind::FlipH => '\u{E8AB}',
        IconKind::FlipV => '\u{E8CB}',
        IconKind::Annotate => '\u{E70F}',
        IconKind::Qr => '\u{ED14}',
        IconKind::Collapse => '\u{E921}',
        IconKind::UndoStep => '\u{E7A7}',
        IconKind::Crop => '\u{E7A8}',
        IconKind::ColorPicker => '\u{EF3C}',
        IconKind::Translate => '\u{F2B7}',
        IconKind::Search => '\u{E721}',
        IconKind::Folder => '\u{E8B7}',
        IconKind::Trash => '\u{E74D}',
        IconKind::Pause => '\u{E769}',
        IconKind::Play => '\u{E768}',
        IconKind::Sliders => '\u{E9E9}',
        IconKind::Keyboard => '\u{E765}',
        IconKind::Video => '\u{E714}',
        IconKind::Sparkles => '\u{E734}',
        IconKind::Spotlight => '\u{EA80}',
        IconKind::RoundedCorner => '\u{F403}',
        IconKind::Info => '\u{E946}',
        IconKind::Shield => '\u{EA18}',
        IconKind::Beautify => '\u{E790}',
        IconKind::Compare => '\u{E8B3}',
        IconKind::DragOut => '\u{E72D}',
        IconKind::Loupe => '\u{E71E}',
        IconKind::Watermark => '\u{E8F3}',
        IconKind::Audio => '\u{E767}',
        IconKind::Mic => '\u{E720}',
    }
}

/// Compatibility alias forwarding to the unified Windows 11 Fluent 2 Light theme.
pub fn apply_polished_dark_theme(ctx: &egui::Context) {
    theme::apply_light_fluent_theme(ctx);
}

/// Renders a 30x30 rounded Fluent 2 icon button with crisp Segoe Fluent Icons glyph.
pub fn tool_icon_button(
    ui: &mut egui::Ui,
    icon: IconKind,
    active: bool,
    enabled: bool,
    tooltip: &str,
) -> egui::Response {
    tool_icon_button_toned(
        ui,
        icon,
        active,
        enabled,
        IconButtonTone::Default,
        30.0,
        tooltip,
    )
}

/// Renders a toned rounded Fluent icon button at a caller-chosen square size.
pub fn tool_icon_button_toned(
    ui: &mut egui::Ui,
    icon: IconKind,
    active: bool,
    enabled: bool,
    tone: IconButtonTone,
    size_px: f32,
    tooltip: &str,
) -> egui::Response {
    let size = Vec2::splat(size_px);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(size, sense);

    let (bg, border, fg) = if !enabled {
        (
            Color32::TRANSPARENT,
            Color32::TRANSPARENT,
            theme::TEXT_MUTED.gamma_multiply(0.45),
        )
    } else {
        match tone {
            IconButtonTone::Success => {
                let fill = if resp.hovered() {
                    theme::SUCCESS_HOVER
                } else {
                    theme::SUCCESS
                };
                (fill, Color32::TRANSPARENT, Color32::WHITE)
            }
            IconButtonTone::Accent => {
                let fill = if resp.hovered() {
                    theme::ACCENT_HOVER
                } else {
                    theme::ACCENT
                };
                (fill, Color32::TRANSPARENT, Color32::WHITE)
            }
            IconButtonTone::Danger => {
                if active {
                    (theme::DANGER_SOFT, theme::DANGER, theme::DANGER)
                } else if resp.hovered() {
                    (theme::DANGER_SOFT, Color32::TRANSPARENT, theme::DANGER)
                } else {
                    (
                        Color32::TRANSPARENT,
                        Color32::TRANSPARENT,
                        theme::TEXT_SECONDARY,
                    )
                }
            }
            IconButtonTone::Default => {
                if active {
                    (theme::ACCENT_SOFT, theme::ACCENT_RING, theme::ACCENT)
                } else if resp.hovered() {
                    (
                        theme::SURFACE_HOVER,
                        theme::BORDER_SUBTLE,
                        theme::TEXT_PRIMARY,
                    )
                } else {
                    (
                        Color32::TRANSPARENT,
                        Color32::TRANSPARENT,
                        theme::TEXT_PRIMARY,
                    )
                }
            }
        }
    };

    ui.painter().rect_filled(rect, CornerRadius::same(7), bg);
    if border != Color32::TRANSPARENT {
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(7),
            Stroke::new(1.0, border),
            StrokeKind::Inside,
        );
    }

    let pad = (size_px * 0.22).max(5.0);
    paint_icon(ui.painter(), rect.shrink(pad), icon, fg);
    if tooltip.is_empty() {
        resp
    } else {
        resp.on_hover_text(tooltip)
    }
}

/// Renders a sleek Fluent action pill containing a Segoe Fluent glyph + crisp label.
pub fn action_pill_button(
    ui: &mut egui::Ui,
    icon: IconKind,
    label: &str,
    primary: bool,
    enabled: bool,
) -> egui::Response {
    let tone = if primary {
        IconButtonTone::Accent
    } else {
        IconButtonTone::Default
    };
    action_pill_button_toned(ui, icon, label, tone, enabled)
}

/// Renders a Fluent action pill with an explicit semantic color tone.
pub fn action_pill_button_toned(
    ui: &mut egui::Ui,
    icon: IconKind,
    label: &str,
    tone: IconButtonTone,
    enabled: bool,
) -> egui::Response {
    let label_font = match tone {
        IconButtonTone::Accent | IconButtonTone::Success | IconButtonTone::Danger => {
            FontId::new(12.5, FontFamily::Name("semibold".into()))
        }
        IconButtonTone::Default => FontId::proportional(12.5),
    };
    let measure =
        ui.painter()
            .layout_no_wrap(label.to_string(), label_font.clone(), theme::TEXT_PRIMARY);
    let desired = Vec2::new(measure.size().x + 34.0, 28.0);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(desired, sense);

    let (bg, border, fg) = if !enabled {
        (
            theme::SURFACE_SUBTLE,
            theme::BORDER_SUBTLE,
            theme::TEXT_MUTED,
        )
    } else {
        match tone {
            IconButtonTone::Accent => (
                if resp.hovered() {
                    theme::ACCENT_HOVER
                } else {
                    theme::ACCENT
                },
                Color32::TRANSPARENT,
                Color32::WHITE,
            ),
            IconButtonTone::Success => (
                if resp.hovered() {
                    theme::SUCCESS_HOVER
                } else {
                    theme::SUCCESS
                },
                Color32::TRANSPARENT,
                Color32::WHITE,
            ),
            IconButtonTone::Danger => (
                if resp.hovered() {
                    theme::DANGER_HOVER
                } else {
                    theme::DANGER
                },
                Color32::TRANSPARENT,
                Color32::WHITE,
            ),
            IconButtonTone::Default => (
                if resp.hovered() {
                    theme::SURFACE_HOVER
                } else {
                    theme::SURFACE_CONTROL
                },
                theme::BORDER_STRONG,
                theme::TEXT_PRIMARY,
            ),
        }
    };

    ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
    if border != Color32::TRANSPARENT {
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(6),
            Stroke::new(1.0, border),
            StrokeKind::Inside,
        );
    }

    let icon_rect = Rect::from_min_size(
        Pos2::new(rect.left() + 8.0, rect.center().y - 7.5),
        Vec2::splat(15.0),
    );
    paint_icon(ui.painter(), icon_rect, icon, fg);
    let galley = ui
        .painter()
        .layout_no_wrap(label.to_string(), label_font, fg);
    let text_pos = Pos2::new(rect.left() + 26.0, rect.center().y - galley.size().y * 0.5);
    ui.painter().galley(text_pos, galley, fg);
    resp
}

pub fn paint_icon(painter: &egui::Painter, r: Rect, icon: IconKind, color: Color32) {
    let tint = if icon == IconKind::Record && color != Color32::WHITE {
        theme::DANGER
    } else {
        color
    };

    match icon {
        IconKind::StepNumber => {
            let radius = (r.height() * 0.42).clamp(5.5, 9.5);
            painter.circle_stroke(r.center(), radius, Stroke::new(1.35, tint));
            let text_px = (radius * 1.35).clamp(8.5, 13.0);
            painter.text(
                r.center() + Vec2::new(0.0, 0.3),
                Align2::CENTER_CENTER,
                "1",
                FontId::new(text_px, FontFamily::Name("semibold".into())),
                tint,
            );
            return;
        }
        IconKind::Blur => {
            let c = r.center();
            let s = r.height() * 0.24;
            painter.circle_stroke(
                c + Vec2::new(-s * 0.72, -s * 0.55),
                (s * 0.92).max(2.6),
                Stroke::new(1.3, tint),
            );
            painter.circle_filled(
                c + Vec2::new(s * 0.95, -s * 0.15),
                (s * 0.68).max(2.0),
                tint.gamma_multiply(0.55),
            );
            painter.circle_filled(
                c + Vec2::new(-s * 0.15, s * 0.95),
                (s * 0.62).max(1.8),
                tint.gamma_multiply(0.32),
            );
            return;
        }
        IconKind::Eraser => {
            let c = r.center();
            let s = (r.height() * 0.38).clamp(4.5, 8.5);
            let p_top_l = c + Vec2::new(-s * 0.12, -s * 1.02);
            let p_top_r = c + Vec2::new(s * 0.96, -s * 0.10);
            let p_bot_l = c + Vec2::new(-s * 1.02, -s * 0.02);
            let p_bot_r = p_bot_l + (p_top_r - p_top_l);
            let edge_down = p_bot_l - p_top_l;
            let p_mid_l = p_top_l + edge_down * 0.56;
            let p_mid_r = p_top_r + edge_down * 0.56;
            painter.add(egui::Shape::convex_polygon(
                vec![p_top_l, p_top_r, p_mid_r, p_mid_l],
                tint.gamma_multiply(0.28),
                Stroke::NONE,
            ));
            painter.add(egui::Shape::closed_line(
                vec![p_top_l, p_top_r, p_bot_r, p_bot_l],
                Stroke::new(1.35, tint),
            ));
            painter.line_segment([p_mid_l, p_mid_r], Stroke::new(1.15, tint));
            painter.line_segment(
                [
                    c + Vec2::new(-s * 0.02, s * 0.94),
                    c + Vec2::new(s * 0.98, s * 0.94),
                ],
                Stroke::new(1.35, tint),
            );
            return;
        }
        IconKind::Spotlight => {
            let inner = r.shrink(2.0);
            painter.rect_filled(inner, CornerRadius::same(3), tint.gamma_multiply(0.18));
            painter.rect_stroke(
                inner,
                CornerRadius::same(3),
                Stroke::new(1.15, tint.gamma_multiply(0.55)),
                StrokeKind::Inside,
            );
            painter.circle_filled(r.center(), (r.height() * 0.25).max(3.2), tint);
            return;
        }
        IconKind::RoundedCorner => {
            let inner = r.shrink(2.0);
            painter.rect_stroke(
                inner,
                CornerRadius::same(5),
                Stroke::new(1.4, tint),
                StrokeKind::Inside,
            );
            return;
        }
        _ => {}
    }

    let glyph = icon_glyph(icon);
    let font_px = (r.height() * 0.96).clamp(12.0, 22.0);
    painter.text(
        r.center(),
        Align2::CENTER_CENTER,
        glyph.to_string(),
        FontId::new(font_px, FontFamily::Name("fluent_icons".into())),
        tint,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_icons_map_to_pua_fluent_codepoints() {
        let all = [
            IconKind::Select,
            IconKind::Rect,
            IconKind::Ellipse,
            IconKind::Arrow,
            IconKind::Brush,
            IconKind::Highlighter,
            IconKind::Mosaic,
            IconKind::Blur,
            IconKind::Text,
            IconKind::StepNumber,
            IconKind::Undo,
            IconKind::Redo,
            IconKind::Copy,
            IconKind::Pin,
            IconKind::Ocr,
            IconKind::Save,
            IconKind::Close,
            IconKind::Drawer,
            IconKind::Check,
            IconKind::Scroll,
            IconKind::Eraser,
            IconKind::Record,
            IconKind::Rotate,
            IconKind::FlipH,
            IconKind::FlipV,
            IconKind::Annotate,
            IconKind::Qr,
            IconKind::Collapse,
            IconKind::UndoStep,
            IconKind::Crop,
            IconKind::ColorPicker,
            IconKind::Translate,
            IconKind::Search,
            IconKind::Folder,
            IconKind::Trash,
            IconKind::Pause,
            IconKind::Play,
            IconKind::Sliders,
            IconKind::Keyboard,
            IconKind::Video,
            IconKind::Sparkles,
            IconKind::Spotlight,
            IconKind::RoundedCorner,
            IconKind::Info,
            IconKind::Shield,
            IconKind::Beautify,
            IconKind::Compare,
            IconKind::DragOut,
            IconKind::Loupe,
            IconKind::Watermark,
            IconKind::Audio,
            IconKind::Mic,
        ];
        for k in all {
            assert!((icon_glyph(k) as u32) >= 0xE700);
        }
    }

    #[test]
    fn app_icon_rgba_has_valid_dimensions_and_alpha_gradient() {
        let size = 64u32;
        let rgba = render_app_icon_rgba(size);
        assert_eq!(rgba.len(), (size * size * 4) as usize);
        // Outside the squircle corner at (0, 0) must be fully transparent.
        assert_eq!(rgba[3], 0);
        // Center pixel inside squircle must be opaque.
        let center_idx = (((size / 2) * size + (size / 2)) * 4) as usize;
        assert_eq!(rgba[center_idx + 3], 255);
    }
}
