use eframe::egui;
use egui::{
    Align2, Color32, CornerRadius, FontFamily, FontId, Margin, Pos2, Response, RichText, Sense,
    Shadow, Stroke, StrokeKind, Vec2,
};
use windows::Win32::Foundation::{COLORREF, HWND};
use windows::Win32::Graphics::Dwm::{
    DwmExtendFrameIntoClientArea, DwmSetWindowAttribute, DWMNCRP_ENABLED, DWMWA_BORDER_COLOR,
    DWMWA_CAPTION_COLOR, DWMWA_CLOAK, DWMWA_NCRENDERING_POLICY, DWMWA_TRANSITIONS_FORCEDISABLED,
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DWMWCP_ROUNDSMALL,
};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{GetDpiForSystem, GetDpiForWindow};

// ── Windows 11 Fluent 2 Light Design Tokens (Single Source of Truth) ─────────────────────────────

const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color32 {
    let pr = ((r as u16 * a as u16 + 127) / 255) as u8;
    let pg = ((g as u16 * a as u16 + 127) / 255) as u8;
    let pb = ((b as u16 * a as u16 + 127) / 255) as u8;
    Color32::from_rgba_premultiplied(pr, pg, pb, a)
}

pub const BG_CANVAS: Color32 = Color32::from_rgb(243, 243, 243);
pub const SURFACE_CARD: Color32 = Color32::WHITE;
pub const SURFACE_SUBTLE: Color32 = Color32::from_rgb(249, 249, 251);
pub const SURFACE_CONTROL: Color32 = Color32::from_rgb(251, 251, 251);
pub const SURFACE_FLOAT: Color32 = rgba(255, 255, 255, 248);
pub const SURFACE_FLOAT_SUB: Color32 = rgba(250, 250, 252, 246);
pub const SURFACE_HOVER: Color32 = Color32::from_rgb(244, 245, 247);
pub const SURFACE_ACTIVE: Color32 = Color32::from_rgb(235, 237, 240);

pub const BORDER_SUBTLE: Color32 = rgba(0, 0, 0, 18);
pub const BORDER_STRONG: Color32 = rgba(0, 0, 0, 34);
pub const BORDER_FLOAT: Color32 = rgba(0, 0, 0, 26);
pub const DIVIDER: Color32 = rgba(0, 0, 0, 18);

pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(26, 26, 26);
pub const TEXT_SECONDARY: Color32 = Color32::from_rgb(92, 92, 92);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(115, 115, 115);

pub const ACCENT: Color32 = Color32::from_rgb(0, 103, 192);
pub const ACCENT_HOVER: Color32 = Color32::from_rgb(0, 90, 168);
pub const ACCENT_SOFT: Color32 = rgba(0, 103, 192, 22);
pub const ACCENT_RING: Color32 = rgba(0, 103, 192, 160);

pub const SUCCESS: Color32 = Color32::from_rgb(15, 123, 15);
pub const SUCCESS_HOVER: Color32 = Color32::from_rgb(12, 102, 12);
pub const SUCCESS_SOFT: Color32 = rgba(15, 123, 15, 20);

pub const DANGER: Color32 = Color32::from_rgb(196, 43, 28);
pub const DANGER_HOVER: Color32 = Color32::from_rgb(168, 34, 21);
pub const DANGER_SOFT: Color32 = rgba(196, 43, 28, 20);

pub const WARNING: Color32 = Color32::from_rgb(180, 95, 6);
pub const WARNING_SOFT: Color32 = rgba(180, 95, 6, 22);

/// High-contrast graphite pill background for tiny floating badges directly over arbitrary screen pixels.
pub const HUD_DARK_BG: Color32 = rgba(24, 24, 27, 226);
pub const HUD_DARK_BORDER: Color32 = rgba(255, 255, 255, 42);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonTone {
    Primary,
    Secondary,
    Success,
    Danger,
    Ghost,
}

pub fn float_shadow() -> Shadow {
    Shadow {
        offset: [0, 6],
        blur: 18,
        spread: 0,
        color: Color32::from_rgba_unmultiplied(0, 0, 0, 32),
    }
}

pub fn card_shadow() -> Shadow {
    Shadow {
        offset: [0, 1],
        blur: 4,
        spread: 0,
        color: Color32::from_rgba_unmultiplied(0, 0, 0, 10),
    }
}

pub fn floating_bar_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(SURFACE_FLOAT)
        .stroke(Stroke::new(1.0, BORDER_FLOAT))
        .corner_radius(CornerRadius::same(10))
        .shadow(float_shadow())
        .inner_margin(Margin::symmetric(8, 5))
}

pub fn floating_sub_bar_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(SURFACE_FLOAT_SUB)
        .stroke(Stroke::new(1.0, BORDER_FLOAT))
        .corner_radius(CornerRadius::same(9))
        .shadow(float_shadow())
        .inner_margin(Margin::symmetric(8, 4))
}

pub fn floating_card_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(SURFACE_CARD)
        .stroke(Stroke::new(1.0, BORDER_FLOAT))
        .corner_radius(CornerRadius::same(12))
        .shadow(float_shadow())
        .inner_margin(Margin::same(16))
}

pub fn card_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(SURFACE_CARD)
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(8))
        .shadow(card_shadow())
        .inner_margin(Margin::same(14))
}

pub fn compact_card_frame() -> egui::Frame {
    egui::Frame::NONE
        .fill(SURFACE_CARD)
        .stroke(Stroke::new(1.0, BORDER_SUBTLE))
        .corner_radius(CornerRadius::same(8))
        .shadow(card_shadow())
        .inner_margin(Margin::same(12))
}

pub fn fluent_input_frame(focused: bool) -> egui::Frame {
    egui::Frame::NONE
        .fill(SURFACE_CARD)
        .stroke(Stroke::new(
            if focused { 1.4 } else { 1.0 },
            if focused { ACCENT } else { BORDER_STRONG },
        ))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(10, 6))
}

pub fn semibold(text: impl Into<String>, size: f32, color: Color32) -> RichText {
    RichText::new(text)
        .font(FontId::new(size, FontFamily::Name("semibold".into())))
        .color(color)
}

pub fn fluent_glyph(ch: char, size: f32, color: Color32) -> RichText {
    RichText::new(ch.to_string())
        .font(FontId::new(size, FontFamily::Name("fluent_icons".into())))
        .color(color)
}

pub fn draw_seam_bottom(ui: &egui::Ui) {
    let r = ui.max_rect();
    ui.painter().line_segment(
        [
            Pos2::new(r.left(), r.bottom()),
            Pos2::new(r.right(), r.bottom()),
        ],
        Stroke::new(1.0, DIVIDER),
    );
}

pub fn draw_seam_top(ui: &egui::Ui) {
    let r = ui.max_rect();
    ui.painter().line_segment(
        [Pos2::new(r.left(), r.top()), Pos2::new(r.right(), r.top())],
        Stroke::new(1.0, DIVIDER),
    );
}

/// Paints a subtle 2x3 vector dot-grid drag grip so floating panels never rely on tofu glyphs.
pub fn draw_drag_grip(ui: &mut egui::Ui) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(10.0, 16.0), egui::Sense::hover());
    let color = if resp.hovered() {
        TEXT_SECONDARY
    } else {
        TEXT_MUTED
    };
    let center = rect.center();
    let painter = ui.painter();
    for &dx in &[-2.2_f32, 2.2_f32] {
        for &dy in &[-4.0_f32, 0.0_f32, 4.0_f32] {
            painter.circle_filled(Pos2::new(center.x + dx, center.y + dy), 1.15, color);
        }
    }
    resp.on_hover_text("按住面板空白或标题区域可拖动")
}

pub fn draw_seam_right(ui: &egui::Ui) {
    let r = ui.max_rect();
    ui.painter().line_segment(
        [
            Pos2::new(r.right(), r.top()),
            Pos2::new(r.right(), r.bottom()),
        ],
        Stroke::new(1.0, DIVIDER),
    );
}

/// Applies the cohesive Windows 11 Fluent 2 Light theme to an `egui::Context`.
pub fn apply_light_fluent_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::light();
    visuals.window_fill = SURFACE_CARD;
    visuals.panel_fill = BG_CANVAS;
    visuals.faint_bg_color = SURFACE_SUBTLE;
    visuals.extreme_bg_color = Color32::WHITE;
    visuals.window_corner_radius = CornerRadius::same(10);
    visuals.window_stroke = Stroke::new(1.0, BORDER_FLOAT);
    visuals.window_shadow = float_shadow();
    visuals.popup_shadow = float_shadow();

    visuals.selection.bg_fill = ACCENT_SOFT;
    visuals.selection.stroke = Stroke::new(1.2, ACCENT);
    visuals.override_text_color = Some(TEXT_PRIMARY);

    visuals.widgets.noninteractive.bg_fill = SURFACE_CARD;
    visuals.widgets.noninteractive.weak_bg_fill = SURFACE_SUBTLE;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER_SUBTLE);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT_PRIMARY);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(6);

    visuals.widgets.inactive.bg_fill = SURFACE_CONTROL;
    visuals.widgets.inactive.weak_bg_fill = SURFACE_SUBTLE;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER_STRONG);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.2, TEXT_PRIMARY);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(6);

    visuals.widgets.hovered.bg_fill = SURFACE_HOVER;
    visuals.widgets.hovered.weak_bg_fill = SURFACE_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, ACCENT_RING);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.2, TEXT_PRIMARY);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(6);

    visuals.widgets.active.bg_fill = SURFACE_ACTIVE;
    visuals.widgets.active.weak_bg_fill = SURFACE_ACTIVE;
    visuals.widgets.active.bg_stroke = Stroke::new(1.2, ACCENT);
    visuals.widgets.active.fg_stroke = Stroke::new(1.4, TEXT_PRIMARY);
    visuals.widgets.active.corner_radius = CornerRadius::same(6);

    visuals.widgets.open.bg_fill = SURFACE_HOVER;
    visuals.widgets.open.weak_bg_fill = SURFACE_HOVER;
    visuals.widgets.open.bg_stroke = Stroke::new(1.0, ACCENT_RING);
    visuals.widgets.open.fg_stroke = Stroke::new(1.2, TEXT_PRIMARY);
    visuals.widgets.open.corner_radius = CornerRadius::same(6);

    let mut style = (*ctx.global_style()).clone();
    style.visuals = visuals.clone();
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(10.0, 5.0);
    style.spacing.interact_size.y = 28.0;
    style.text_styles.insert(
        egui::TextStyle::Heading,
        FontId::new(18.0, FontFamily::Name("semibold".into())),
    );
    style.text_styles.insert(
        egui::TextStyle::Body,
        FontId::new(13.0, FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Button,
        FontId::new(12.5, FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Small,
        FontId::new(11.5, FontFamily::Proportional),
    );
    style.text_styles.insert(
        egui::TextStyle::Monospace,
        FontId::new(12.5, FontFamily::Monospace),
    );
    ctx.set_theme(egui::Theme::Light);
    ctx.set_style_of(egui::Theme::Light, style);
    ctx.set_visuals(visuals);
}

/// Applies Windows 11 light titlebar, rounded corners, and `#F3F3F3` caption tint via DWM.
pub fn apply_win11_light_chrome(hwnd: HWND) {
    unsafe {
        let dark_mode: i32 = 0;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark_mode as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
        let corner_pref: u32 = DWMWCP_ROUND.0 as u32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner_pref as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
        let caption_color = COLORREF(0x00F3_F3F3);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CAPTION_COLOR,
            &caption_color as *const COLORREF as *const _,
            std::mem::size_of::<COLORREF>() as u32,
        );
        let border_color = COLORREF(0x00E5_E5E5);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &border_color as *const COLORREF as *const _,
            std::mem::size_of::<COLORREF>() as u32,
        );
    }
}

/// Cloaks or uncloaks a window via DWM so frame 0 renders offscreen before first reveal.
pub fn set_window_cloaked(hwnd: HWND, cloaked: bool) {
    let val: i32 = i32::from(cloaked);
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_CLOAK,
            &val as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
    }
}

/// Disables DWM open/close zoom transitions for crisp instant overlay and pin popups.
pub fn disable_window_transitions(hwnd: HWND) {
    let val: i32 = 1;
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_TRANSITIONS_FORCEDISABLED,
            &val as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
    }
}

/// Applies native Windows 11/10 DWM drop shadow and subtle rounded corners to borderless pin cards.
pub fn apply_pin_shadow(hwnd: HWND) {
    unsafe {
        let policy = DWMNCRP_ENABLED.0;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_NCRENDERING_POLICY,
            &policy as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
        let corner_pref: u32 = DWMWCP_ROUNDSMALL.0 as u32;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner_pref as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
        let margins = MARGINS {
            cxLeftWidth: 1,
            cxRightWidth: 1,
            cyTopHeight: 1,
            cyBottomHeight: 1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
    }
}

/// Returns the DPI scale factor for a specific `hwnd`, falling back to `system_dpi_scale()`.
pub fn window_dpi_scale(hwnd: HWND) -> f32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi >= 96 {
        (dpi as f32) / 96.0
    } else {
        system_dpi_scale()
    }
}

/// Returns the primary Windows system DPI scale factor (`>= 1.0`).
pub fn system_dpi_scale() -> f32 {
    let dpi = unsafe { GetDpiForSystem() };
    (dpi.max(96) as f32) / 96.0
}

/// Draws a crisp 1px vertical separator inside horizontal floating toolbars.
pub fn vertical_divider(ui: &mut egui::Ui, height: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(7.0, height), Sense::hover());
    let x = rect.center().x;
    ui.painter().line_segment(
        [
            Pos2::new(x, rect.top() + 2.0),
            Pos2::new(x, rect.bottom() - 2.0),
        ],
        Stroke::new(1.0, DIVIDER),
    );
}

/// Renders a Win11 Fluent search pill with embedded search glyph and quick-clear button.
pub fn search_input_pill(ui: &mut egui::Ui, query: &mut String, hint: &str, width: f32) {
    egui::Frame::NONE
        .fill(SURFACE_CARD)
        .stroke(Stroke::new(1.0, BORDER_STRONG))
        .corner_radius(CornerRadius::same(7))
        .inner_margin(Margin::symmetric(9, 4))
        .show(ui, |ui| {
            ui.set_width(width);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(fluent_glyph('\u{E721}', 13.5, TEXT_MUTED));
                let input_w = (width - if query.is_empty() { 26.0 } else { 46.0 }).max(80.0);
                ui.add(
                    egui::TextEdit::singleline(query)
                        .frame(egui::Frame::NONE)
                        .desired_width(input_w)
                        .hint_text(hint),
                );
                if !query.is_empty()
                    && ui
                        .add(
                            egui::Button::new(fluent_glyph('\u{E711}', 11.0, TEXT_MUTED))
                                .frame(false),
                        )
                        .clicked()
                {
                    query.clear();
                }
            });
        });
}

/// Modern Fluent 2 pill toggle switch (38x20).
pub fn toggle_switch(ui: &mut egui::Ui, on: &mut bool) -> Response {
    let desired = Vec2::new(38.0, 20.0);
    let (rect, mut resp) = ui.allocate_exact_size(desired, Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let anim = ui.ctx().animate_bool(resp.id, *on);
    let track_bg = if *on {
        if resp.hovered() {
            ACCENT_HOVER
        } else {
            ACCENT
        }
    } else if resp.hovered() {
        Color32::from_rgb(234, 236, 239)
    } else {
        SURFACE_CONTROL
    };
    ui.painter()
        .rect_filled(rect, CornerRadius::same(10), track_bg);
    if !*on {
        ui.painter().rect_stroke(
            rect,
            CornerRadius::same(10),
            Stroke::new(1.2, Color32::from_rgb(138, 138, 138)),
            StrokeKind::Inside,
        );
    }
    let knob_r = if resp.hovered() { 6.6 } else { 6.0 };
    let x_off = rect.left() + 10.0 + anim * 18.0;
    let center = Pos2::new(x_off, rect.center().y);
    let knob_col = if *on { Color32::WHITE } else { TEXT_SECONDARY };
    ui.painter().circle_filled(center, knob_r, knob_col);
    resp
}

/// Compact pill selector chip for mode/option switching.
pub fn segmented_chip(ui: &mut egui::Ui, label: &str, selected: bool, enabled: bool) -> Response {
    let font = FontId::proportional(12.0);
    let measure = ui
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), TEXT_PRIMARY);
    let desired = Vec2::new((measure.size().x + 18.0).max(34.0), 26.0);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(desired, sense);

    let (bg, border, fg) = if !enabled {
        (SURFACE_SUBTLE, BORDER_SUBTLE, TEXT_MUTED)
    } else if selected {
        (ACCENT_SOFT, ACCENT_RING, ACCENT)
    } else if resp.hovered() {
        (SURFACE_HOVER, BORDER_STRONG, TEXT_PRIMARY)
    } else {
        (SURFACE_CONTROL, BORDER_SUBTLE, TEXT_SECONDARY)
    };

    ui.painter().rect_filled(rect, CornerRadius::same(6), bg);
    ui.painter().rect_stroke(
        rect,
        CornerRadius::same(6),
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );

    let galley = ui.painter().layout_no_wrap(label.to_string(), font, fg);
    let text_pos = Pos2::new(
        rect.center().x - galley.size().x * 0.5,
        rect.center().y - galley.size().y * 0.5,
    );
    ui.painter().galley(text_pos, galley, fg);
    resp
}

/// Consistent Fluent-styled action button supporting semantic tones.
pub fn styled_button(ui: &mut egui::Ui, label: &str, tone: ButtonTone, enabled: bool) -> Response {
    styled_button_sized(ui, label, tone, enabled, None)
}

pub fn styled_button_sized(
    ui: &mut egui::Ui,
    label: &str,
    tone: ButtonTone,
    enabled: bool,
    min_width: Option<f32>,
) -> Response {
    let font = match tone {
        ButtonTone::Primary | ButtonTone::Success | ButtonTone::Danger => {
            FontId::new(12.5, FontFamily::Name("semibold".into()))
        }
        ButtonTone::Secondary | ButtonTone::Ghost => FontId::proportional(12.5),
    };
    let measure = ui
        .painter()
        .layout_no_wrap(label.to_string(), font.clone(), TEXT_PRIMARY);
    let w = (measure.size().x + 22.0).max(min_width.unwrap_or(0.0));
    let desired = Vec2::new(w, 28.0);
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(desired, sense);

    let (bg, border, fg) = if !enabled {
        (SURFACE_SUBTLE, BORDER_SUBTLE, TEXT_MUTED)
    } else {
        match tone {
            ButtonTone::Primary => (
                if resp.hovered() { ACCENT_HOVER } else { ACCENT },
                Color32::TRANSPARENT,
                Color32::WHITE,
            ),
            ButtonTone::Success => (
                if resp.hovered() {
                    SUCCESS_HOVER
                } else {
                    SUCCESS
                },
                Color32::TRANSPARENT,
                Color32::WHITE,
            ),
            ButtonTone::Danger => (
                if resp.hovered() { DANGER_HOVER } else { DANGER },
                Color32::TRANSPARENT,
                Color32::WHITE,
            ),
            ButtonTone::Secondary => (
                if resp.hovered() {
                    SURFACE_HOVER
                } else {
                    SURFACE_CONTROL
                },
                BORDER_STRONG,
                TEXT_PRIMARY,
            ),
            ButtonTone::Ghost => (
                if resp.hovered() {
                    SURFACE_HOVER
                } else {
                    Color32::TRANSPARENT
                },
                Color32::TRANSPARENT,
                if resp.hovered() {
                    TEXT_PRIMARY
                } else {
                    TEXT_SECONDARY
                },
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

    let galley = ui.painter().layout_no_wrap(label.to_string(), font, fg);
    let text_pos = Pos2::new(
        rect.center().x - galley.size().x * 0.5,
        rect.center().y - galley.size().y * 0.5,
    );
    ui.painter().galley(text_pos, galley, fg);
    resp
}

/// Renders a hotkey string such as `"Ctrl+Alt+S"` as crisp individual keycap chips.
pub fn keycap_row(ui: &mut egui::Ui, combo: &str) {
    let tokens: Vec<&str> = combo
        .split('+')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 3.0;
        if tokens.is_empty() {
            ui.label(RichText::new("未设置").size(12.0).color(TEXT_MUTED));
            return;
        }
        for (idx, tok) in tokens.iter().enumerate() {
            if idx > 0 {
                ui.label(RichText::new("+").size(11.0).color(TEXT_MUTED));
            }
            let galley = ui.painter().layout_no_wrap(
                (*tok).to_string(),
                FontId::monospace(11.0),
                TEXT_PRIMARY,
            );
            let sz = Vec2::new((galley.size().x + 12.0).max(24.0), 22.0);
            let (rect, _) = ui.allocate_exact_size(sz, Sense::hover());
            ui.painter()
                .rect_filled(rect, CornerRadius::same(5), SURFACE_SUBTLE);
            ui.painter().rect_stroke(
                rect,
                CornerRadius::same(5),
                Stroke::new(1.0, BORDER_STRONG),
                StrokeKind::Inside,
            );
            ui.painter().line_segment(
                [
                    Pos2::new(rect.left() + 3.0, rect.bottom() - 1.5),
                    Pos2::new(rect.right() - 3.0, rect.bottom() - 1.5),
                ],
                Stroke::new(1.5, rgba(0, 0, 0, 22)),
            );
            ui.painter().galley(
                Pos2::new(
                    rect.center().x - galley.size().x * 0.5,
                    rect.center().y - galley.size().y * 0.5 - 0.5,
                ),
                galley,
                TEXT_PRIMARY,
            );
        }
    });
}

/// Compact semantic badge pill for tags like `"截图"`, `"OCR"`, `"MP4"`.
pub fn status_pill(ui: &mut egui::Ui, text: &str, fg: Color32, bg: Color32) {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), FontId::proportional(11.0), fg);
    let sz = Vec2::new(galley.size().x + 14.0, 20.0);
    let (rect, _) = ui.allocate_exact_size(sz, Sense::hover());
    ui.painter().rect_filled(rect, CornerRadius::same(10), bg);
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        FontId::proportional(11.0),
        fg,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn relative_luminance(c: Color32) -> f32 {
        let to_lin = |v: u8| {
            let s = v as f32 / 255.0;
            if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        };
        0.2126 * to_lin(c.r()) + 0.7152 * to_lin(c.g()) + 0.0722 * to_lin(c.b())
    }

    fn contrast_ratio(a: Color32, b: Color32) -> f32 {
        let la = relative_luminance(a);
        let lb = relative_luminance(b);
        let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
        (hi + 0.05) / (lo + 0.05)
    }

    #[test]
    fn wcag_aa_contrast_passes_for_core_tokens() {
        assert!(contrast_ratio(TEXT_PRIMARY, SURFACE_CARD) >= 4.5);
        assert!(contrast_ratio(TEXT_SECONDARY, SURFACE_CARD) >= 4.5);
        assert!(contrast_ratio(TEXT_PRIMARY, BG_CANVAS) >= 4.5);
        assert!(contrast_ratio(TEXT_SECONDARY, BG_CANVAS) >= 4.5);
        assert!(contrast_ratio(Color32::WHITE, ACCENT) >= 4.5);
        assert!(contrast_ratio(Color32::WHITE, SUCCESS) >= 4.5);
        assert!(contrast_ratio(Color32::WHITE, DANGER) >= 4.5);
        assert!(contrast_ratio(ACCENT, SURFACE_CARD) >= 4.5);
    }
}
