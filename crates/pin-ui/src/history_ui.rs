use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::anyhow;
use capture::CapturedImage;
use eframe::egui;
use egui::{
    Align, Align2, Color32, ColorImage, CornerRadius, FontId, Key, Margin, Pos2, Rect as EguiRect,
    RichText, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Vec2, ViewportCommand,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_SHOW};

use crate::icons::{
    action_pill_button, action_pill_button_toned, apply_polished_dark_theme,
    tool_icon_button_toned, IconButtonTone, IconKind,
};
use crate::overlay::install_cjk_fonts;
use crate::theme::{self, ButtonTone};

/// Serializable view of a saved screenshot/pin/scroll history item.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryEntryView {
    pub id: String,
    pub timestamp_label: String,
    pub kind: String,
    pub width: u32,
    pub height: u32,
    pub image_path: PathBuf,
    pub ocr_text: String,
}

pub type HistoryPathFn = Arc<dyn Fn(&Path) -> anyhow::Result<()> + Send + Sync>;
pub type HistoryPinFn = Arc<dyn Fn(&Path, &str) -> anyhow::Result<()> + Send + Sync>;
pub type HistoryTextFn = Arc<dyn Fn(&str) -> anyhow::Result<()> + Send + Sync>;
pub type HistoryOcrFn = Arc<dyn Fn(&Path) -> anyhow::Result<String> + Send + Sync>;
pub type HistoryDeleteFn = Arc<dyn Fn(&str) -> anyhow::Result<()> + Send + Sync>;
pub type HistoryClearFn = Arc<dyn Fn() -> anyhow::Result<()> + Send + Sync>;

pub struct HistoryCallbacks {
    pub on_copy_image: HistoryPathFn,
    pub on_pin_image: HistoryPinFn,
    pub on_copy_text: HistoryTextFn,
    pub on_ocr_image: HistoryOcrFn,
    pub on_open_file: HistoryPathFn,
    pub on_delete: HistoryDeleteFn,
    pub on_clear_all: HistoryClearFn,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HistoryFilter {
    All,
    Snip,
    Pin,
    Scroll,
}

struct HistoryApp {
    entries: Vec<HistoryEntryView>,
    callbacks: HistoryCallbacks,
    query: String,
    filter: HistoryFilter,
    selected_id: Option<String>,
    scroll_selected_into_view: bool,
    hwnd: Option<HWND>,
    reveal_frames: u8,
    thumbs: HashMap<String, Option<TextureHandle>>,
    previews: HashMap<String, Option<TextureHandle>>,
    status_msg: Option<(String, bool)>,
    confirm_clear: bool,
}

/// Launches the searchable Windows 11 Fluent 2 Master-Detail history window (`eframe`).
pub fn run_history_window(
    entries: Vec<HistoryEntryView>,
    callbacks: HistoryCallbacks,
) -> anyhow::Result<()> {
    let viewport = egui::ViewportBuilder::default()
        .with_title("闪贴 (FlashPin) 截图与 OCR 历史")
        .with_icon(crate::icons::app_icon_data())
        .with_visible(false)
        .with_inner_size([960.0, 640.0])
        .with_min_inner_size([780.0, 500.0])
        .with_drag_and_drop(false);

    let native_options = eframe::NativeOptions {
        viewport,
        wgpu_options: crate::theme::low_memory_wgpu_options(),
        ..Default::default()
    };

    let initial_selected = entries.first().map(|e| e.id.clone());
    let mut holder = Some((entries, callbacks, initial_selected));
    eframe::run_native(
        "闪贴 (FlashPin) 截图与 OCR 历史",
        native_options,
        Box::new(move |cc| {
            install_cjk_fonts(&cc.egui_ctx);
            apply_polished_dark_theme(&cc.egui_ctx);
            let hwnd = cc.window_handle().ok().and_then(|wh| match wh.as_raw() {
                RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut _)),
                _ => None,
            });
            if let Some(h) = hwnd {
                theme::apply_win11_light_chrome(h);
                theme::set_window_cloaked(h, true);
                unsafe {
                    let _ = ShowWindow(h, SW_SHOW);
                }
                cc.egui_ctx
                    .send_viewport_cmd(ViewportCommand::Visible(true));
            }
            let (entries, callbacks, selected_id) =
                holder.take().expect("history creator runs once");
            Ok(Box::new(HistoryApp {
                entries,
                callbacks,
                query: String::new(),
                filter: HistoryFilter::All,
                selected_id,
                scroll_selected_into_view: false,
                hwnd,
                reveal_frames: 0,
                thumbs: HashMap::new(),
                previews: HashMap::new(),
                status_msg: None,
                confirm_clear: false,
            }))
        }),
    )
    .map_err(|e| anyhow!("failed to run history window: {e}"))
}

impl HistoryApp {
    fn ensure_thumb(
        &mut self,
        ctx: &egui::Context,
        id: &str,
        path: &Path,
    ) -> Option<TextureHandle> {
        if let Some(existing) = self.thumbs.get(id) {
            return existing.clone();
        }
        let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
        let cached_thumb =
            (!stem.is_empty()).then(|| path.with_file_name(format!("{stem}_thumb.png")));
        let load_path = cached_thumb
            .as_deref()
            .filter(|p| p.is_file())
            .unwrap_or(path);
        let tex = load_scaled_texture(ctx, &format!("hist_thumb_{id}"), load_path, 176.0, 120.0);
        self.thumbs.insert(id.to_string(), tex.clone());
        tex
    }

    fn ensure_preview(
        &mut self,
        ctx: &egui::Context,
        id: &str,
        path: &Path,
    ) -> Option<TextureHandle> {
        if let Some(existing) = self.previews.get(id) {
            return existing.clone();
        }
        let tex = load_scaled_texture(ctx, &format!("hist_prev_{id}"), path, 1080.0, 720.0);
        self.previews.insert(id.to_string(), tex.clone());
        tex
    }
}

/// Loads an image file and downsamples it with an area-averaging box filter so thumbnails look sharp.
fn load_scaled_texture(
    ctx: &egui::Context,
    tex_name: &str,
    path: &Path,
    max_w: f32,
    max_h: f32,
) -> Option<TextureHandle> {
    let img = CapturedImage::from_file(path).ok()?;
    if img.width == 0 || img.height == 0 {
        return None;
    }
    let scale = (max_w / img.width as f32)
        .min(max_h / img.height as f32)
        .min(1.0);
    let tw = ((img.width as f32 * scale).round() as u32).max(1);
    let th = ((img.height as f32 * scale).round() as u32).max(1);
    let src_w = img.width as usize;
    let src_h = img.height as usize;

    let mut rgba = Vec::with_capacity((tw * th * 4) as usize);
    for py in 0..th {
        let y0 = ((py as f32 * src_h as f32) / th as f32).floor() as usize;
        let y1 = (((py + 1) as f32 * src_h as f32) / th as f32)
            .ceil()
            .min(src_h as f32) as usize;
        let y_end = y1.max(y0 + 1).min(src_h);
        for px in 0..tw {
            let x0 = ((px as f32 * src_w as f32) / tw as f32).floor() as usize;
            let x1 = (((px + 1) as f32 * src_w as f32) / tw as f32)
                .ceil()
                .min(src_w as f32) as usize;
            let x_end = x1.max(x0 + 1).min(src_w);

            let (mut r_sum, mut g_sum, mut b_sum, mut cnt) = (0u32, 0u32, 0u32, 0u32);
            // Step cleanly if source is very large while keeping high-frequency edges intact.
            let step_y = ((y_end - y0) / 4).max(1);
            let step_x = ((x_end - x0) / 4).max(1);
            let mut sy = y0;
            while sy < y_end {
                let row_off = sy * src_w;
                let mut sx = x0;
                while sx < x_end {
                    let idx = (row_off + sx) * 4;
                    b_sum += img.bgra[idx] as u32;
                    g_sum += img.bgra[idx + 1] as u32;
                    r_sum += img.bgra[idx + 2] as u32;
                    cnt += 1;
                    sx += step_x;
                }
                sy += step_y;
            }
            let cnt = cnt.max(1);
            rgba.push((r_sum / cnt) as u8);
            rgba.push((g_sum / cnt) as u8);
            rgba.push((b_sum / cnt) as u8);
            rgba.push(255);
        }
    }

    let color_img = ColorImage::from_rgba_unmultiplied([tw as usize, th as usize], &rgba);
    Some(ctx.load_texture(tex_name, color_img, TextureOptions::LINEAR))
}

fn kind_badge_colors(kind: &str) -> (Color32, Color32) {
    if kind.contains("长图") || kind.contains("滚动") {
        (theme::SUCCESS, theme::SUCCESS_SOFT)
    } else if kind.contains("贴图") {
        (theme::WARNING, theme::WARNING_SOFT)
    } else {
        (theme::ACCENT, theme::ACCENT_SOFT)
    }
}

fn compact_timestamp(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((_, time_part)) = trimmed.split_once(' ') {
        time_part.to_string()
    } else {
        trimmed.to_string()
    }
}

fn single_line_ellipsis(text: &str, max_chars: usize) -> String {
    let flat: String = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .take(2)
        .collect::<Vec<_>>()
        .join(" ");
    if flat.chars().count() > max_chars {
        let cut: String = flat.chars().take(max_chars).collect();
        format!("{cut}…")
    } else {
        flat
    }
}

impl HistoryApp {
    fn render_list_row(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, idx: usize, row_w: f32) {
        let entry = self.entries[idx].clone();
        let selected = self.selected_id.as_deref() == Some(entry.id.as_str());
        let thumb = self.ensure_thumb(ctx, &entry.id, &entry.image_path);
        let (dot_col, _) = kind_badge_colors(&entry.kind);

        let (rect, resp) = ui.allocate_exact_size(Vec2::new(row_w, 68.0), Sense::click());

        if selected && self.scroll_selected_into_view {
            resp.scroll_to_me(Some(Align::Center));
            self.scroll_selected_into_view = false;
        }

        let bg = if selected {
            Color32::from_rgb(237, 245, 252)
        } else if resp.hovered() {
            theme::SURFACE_HOVER
        } else {
            Color32::TRANSPARENT
        };
        let border = if selected {
            theme::ACCENT_RING
        } else {
            Color32::TRANSPARENT
        };

        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::same(8), bg);
        if border != Color32::TRANSPARENT {
            painter.rect_stroke(
                rect,
                CornerRadius::same(8),
                Stroke::new(1.0, border),
                StrokeKind::Inside,
            );
        }

        // Authentic Win11 left accent indicator pill on the selected item.
        if selected {
            let pill = EguiRect::from_min_size(
                Pos2::new(rect.left() + 3.0, rect.center().y - 12.0),
                Vec2::new(3.0, 24.0),
            );
            painter.rect_filled(pill, CornerRadius::same(2), theme::ACCENT);
        }

        // Clean 76x52 rounded thumbnail frame (zero overlay clutter).
        let thumb_rect = EguiRect::from_min_size(
            Pos2::new(rect.left() + 11.0, rect.center().y - 26.0),
            Vec2::new(76.0, 52.0),
        );
        painter.rect_filled(
            thumb_rect,
            CornerRadius::same(6),
            Color32::from_rgb(241, 243, 246),
        );
        painter.rect_stroke(
            thumb_rect,
            CornerRadius::same(6),
            Stroke::new(1.0, theme::BORDER_SUBTLE),
            StrokeKind::Inside,
        );
        if let Some(tex) = thumb {
            let tex_sz = tex.resolution_vec2();
            let inner = thumb_rect.shrink(3.0);
            let fit = (inner.width() / tex_sz.x.max(1.0)).min(inner.height() / tex_sz.y.max(1.0));
            let draw_sz = tex_sz * fit;
            let img_rect = EguiRect::from_center_size(thumb_rect.center(), draw_sz);
            painter.image(
                tex.id(),
                img_rect,
                EguiRect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        } else {
            painter.text(
                thumb_rect.center(),
                Align2::CENTER_CENTER,
                "无图",
                FontId::proportional(10.5),
                theme::TEXT_MUTED,
            );
        }

        // Right metadata lines (title + time on line 1, snippet or dims on line 2).
        let text_left = thumb_rect.right() + 10.0;
        let text_right = rect.right() - 10.0;
        let dot_pos = Pos2::new(text_left + 3.0, rect.top() + 21.0);
        painter.circle_filled(dot_pos, 3.0, dot_col);

        let kind_galley = painter.layout_no_wrap(
            entry.kind.clone(),
            FontId::new(12.5, egui::FontFamily::Name("semibold".into())),
            theme::TEXT_PRIMARY,
        );
        painter.galley(
            Pos2::new(text_left + 11.0, rect.top() + 13.0),
            kind_galley,
            theme::TEXT_PRIMARY,
        );

        let time_short = compact_timestamp(&entry.timestamp_label);
        let time_galley =
            painter.layout_no_wrap(time_short, FontId::proportional(11.0), theme::TEXT_MUTED);
        painter.galley(
            Pos2::new(text_right - time_galley.size().x, rect.top() + 14.0),
            time_galley,
            theme::TEXT_MUTED,
        );

        let sub_text = if entry.ocr_text.trim().is_empty() {
            format!("{} × {}", entry.width, entry.height)
        } else {
            single_line_ellipsis(&entry.ocr_text, 18)
        };
        let sub_font = if entry.ocr_text.trim().is_empty() {
            FontId::monospace(11.5)
        } else {
            FontId::proportional(11.5)
        };
        let sub_col = if entry.ocr_text.trim().is_empty() {
            theme::TEXT_MUTED
        } else {
            theme::TEXT_SECONDARY
        };
        let sub_galley = painter.layout(
            sub_text,
            sub_font,
            sub_col,
            (text_right - text_left).max(40.0),
        );
        painter.galley(Pos2::new(text_left, rect.top() + 36.0), sub_galley, sub_col);

        if resp.clicked() {
            self.selected_id = Some(entry.id.clone());
        }
        if resp.double_clicked() {
            let _ = (self.callbacks.on_pin_image)(&entry.image_path, &entry.ocr_text);
        }
    }

    fn render_detail_stage(
        &mut self,
        ctx: &egui::Context,
        ui: &mut egui::Ui,
        idx: usize,
        delete_id: &mut Option<String>,
    ) {
        let entry = self.entries[idx].clone();
        let (badge_fg, badge_bg) = kind_badge_colors(&entry.kind);
        let preview = self.ensure_preview(ctx, &entry.id, &entry.image_path);
        let has_ocr = !entry.ocr_text.trim().is_empty();

        // Top detail header strip: kind badge + resolution + timestamp | folder & delete buttons
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            theme::status_pill(ui, &entry.kind, badge_fg, badge_bg);
            theme::status_pill(
                ui,
                &format!("{} × {}", entry.width, entry.height),
                theme::TEXT_SECONDARY,
                theme::SURFACE_CONTROL,
            );
            ui.label(
                RichText::new(&entry.timestamp_label)
                    .size(12.0)
                    .color(theme::TEXT_SECONDARY),
            );

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 4.0;
                if tool_icon_button_toned(
                    ui,
                    IconKind::Trash,
                    false,
                    true,
                    IconButtonTone::Danger,
                    28.0,
                    "删除该条历史记录",
                )
                .clicked()
                {
                    *delete_id = Some(entry.id.clone());
                }
                if tool_icon_button_toned(
                    ui,
                    IconKind::Folder,
                    false,
                    true,
                    IconButtonTone::Default,
                    28.0,
                    "在文件夹中定位文件",
                )
                .clicked()
                {
                    let _ = (self.callbacks.on_open_file)(&entry.image_path);
                }
            });
        });

        ui.add_space(10.0);

        // Hero high-resolution preview card
        let avail_h = ui.available_height();
        let stage_h = (avail_h * 0.56).clamp(210.0, 380.0);
        let stage_w = ui.available_width().max(260.0);
        let (stage_rect, stage_resp) =
            ui.allocate_exact_size(Vec2::new(stage_w, stage_h), Sense::click_and_drag());

        let painter = ui.painter();
        painter.rect_filled(stage_rect, CornerRadius::same(10), theme::SURFACE_CARD);
        painter.rect_stroke(
            stage_rect,
            CornerRadius::same(10),
            Stroke::new(
                1.0,
                if stage_resp.hovered() {
                    theme::ACCENT_RING
                } else {
                    theme::BORDER_SUBTLE
                },
            ),
            StrokeKind::Inside,
        );

        let matte = stage_rect.shrink(8.0);
        painter.rect_filled(
            matte,
            CornerRadius::same(7),
            Color32::from_rgb(248, 249, 251),
        );
        if let Some(tex) = preview {
            let tex_sz = tex.resolution_vec2();
            let inner = matte.shrink(8.0);
            let fit = (inner.width() / tex_sz.x.max(1.0)).min(inner.height() / tex_sz.y.max(1.0));
            let draw_sz = tex_sz * fit;
            let img_rect = EguiRect::from_center_size(matte.center(), draw_sz);
            painter.image(
                tex.id(),
                img_rect,
                EguiRect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        } else {
            painter.text(
                matte.center(),
                Align2::CENTER_CENTER,
                "图片文件不存在或无法加载",
                FontId::proportional(13.0),
                theme::TEXT_MUTED,
            );
        }
        if stage_resp.hovered() && entry.image_path.is_file() {
            let hint_galley = painter.layout_no_wrap(
                "按住拖出到微信 / 浏览器 · 点击贴图".to_string(),
                FontId::proportional(11.0),
                Color32::WHITE,
            );
            let pill_sz = hint_galley.size() + Vec2::new(14.0, 6.0);
            let pill_rect = EguiRect::from_min_size(
                Pos2::new(
                    stage_rect.right() - pill_sz.x - 10.0,
                    stage_rect.bottom() - pill_sz.y - 10.0,
                ),
                pill_sz,
            );
            painter.rect_filled(
                pill_rect,
                CornerRadius::same(6),
                Color32::from_rgba_unmultiplied(15, 23, 42, 185),
            );
            painter.galley(
                pill_rect.min + Vec2::new(7.0, 3.0),
                hint_galley,
                Color32::WHITE,
            );
        }
        if stage_resp.drag_started_by(egui::PointerButton::Primary) {
            match crate::drag_drop::start_file_drag(&entry.image_path) {
                Ok(true) => {
                    self.status_msg = Some(("已拖出图片到外部应用".into(), false));
                }
                Ok(false) => {}
                Err(e) => {
                    self.status_msg = Some((format!("拖出失败: {e}"), true));
                }
            }
        } else if stage_resp
            .on_hover_text("按住拖出到微信/钉钉/浏览器，或点击直接贴图")
            .clicked()
        {
            match (self.callbacks.on_pin_image)(&entry.image_path, &entry.ocr_text) {
                Ok(()) => self.status_msg = Some(("已弹出桌面贴图".into(), false)),
                Err(e) => self.status_msg = Some((format!("贴图失败: {e}"), true)),
            }
        }

        ui.add_space(10.0);

        // Single clean action toolbar row
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            if action_pill_button_toned(
                ui,
                IconKind::Copy,
                "复制图片",
                IconButtonTone::Accent,
                true,
            )
            .clicked()
            {
                match (self.callbacks.on_copy_image)(&entry.image_path) {
                    Ok(()) => self.status_msg = Some(("已复制图片到剪贴板".into(), false)),
                    Err(e) => self.status_msg = Some((format!("复制失败: {e}"), true)),
                }
            }
            let drag_pill = ui
                .add(
                    egui::Button::new(
                        RichText::new(format!(
                            "{}  拖出发送",
                            crate::icons::icon_glyph(IconKind::DragOut)
                        ))
                        .size(12.5)
                        .color(theme::TEXT_PRIMARY),
                    )
                    .fill(theme::SURFACE_CONTROL)
                    .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                    .corner_radius(CornerRadius::same(7))
                    .sense(Sense::drag()),
                )
                .on_hover_text("按住并拖向微信、钉钉、浏览器或桌面文件夹直接发送原图");
            if drag_pill.drag_started_by(egui::PointerButton::Primary) {
                match crate::drag_drop::start_file_drag(&entry.image_path) {
                    Ok(true) => {
                        self.status_msg = Some(("已拖出图片到外部应用".into(), false));
                    }
                    Ok(false) => {}
                    Err(e) => {
                        self.status_msg = Some((format!("拖出失败: {e}"), true));
                    }
                }
            }
            if action_pill_button(ui, IconKind::Pin, "贴图到桌面", false, true).clicked() {
                match (self.callbacks.on_pin_image)(&entry.image_path, &entry.ocr_text) {
                    Ok(()) => self.status_msg = Some(("已弹出桌面贴图".into(), false)),
                    Err(e) => self.status_msg = Some((format!("贴图失败: {e}"), true)),
                }
            }
            let ocr_lbl = if has_ocr { "重新 OCR" } else { "OCR 识别" };
            if action_pill_button(ui, IconKind::Ocr, ocr_lbl, false, true).clicked() {
                match (self.callbacks.on_ocr_image)(&entry.image_path) {
                    Ok(txt) => {
                        let count = txt.chars().count();
                        self.entries[idx].ocr_text = txt;
                        self.status_msg = Some((format!("OCR 识别完成 ({count} 字)"), false));
                    }
                    Err(e) => self.status_msg = Some((format!("OCR 失败: {e}"), true)),
                }
            }
            if has_ocr && action_pill_button(ui, IconKind::Copy, "复制文字", false, true).clicked()
            {
                match (self.callbacks.on_copy_text)(&entry.ocr_text) {
                    Ok(()) => self.status_msg = Some(("已复制识别文字".into(), false)),
                    Err(e) => self.status_msg = Some((format!("复制文字失败: {e}"), true)),
                }
            }
        });

        ui.add_space(10.0);

        // Full OCR text inspector card
        let rem_h = ui.available_height().max(96.0);
        egui::Frame::NONE
            .fill(theme::SURFACE_CARD)
            .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::same(12))
            .show(ui, |ui| {
                ui.set_min_height((rem_h - 24.0).max(72.0));
                ui.horizontal(|ui| {
                    ui.label(theme::semibold("OCR 识别内容", 12.5, theme::TEXT_PRIMARY));
                    if has_ocr {
                        let count = entry.ocr_text.chars().count();
                        theme::status_pill(
                            ui,
                            &format!("{count} 字"),
                            theme::TEXT_SECONDARY,
                            theme::SURFACE_SUBTLE,
                        );
                    }
                });
                ui.add_space(6.0);
                if has_ocr {
                    egui::ScrollArea::vertical()
                        .id_salt(("hist_ocr_scroll", &entry.id))
                        .auto_shrink([false, false])
                        .show(ui, |ui| {
                            let mut readonly = entry.ocr_text.as_str();
                            ui.add(
                                egui::TextEdit::multiline(&mut readonly)
                                    .frame(egui::Frame::NONE)
                                    .desired_width(f32::INFINITY)
                                    .font(FontId::proportional(13.0)),
                            );
                        });
                } else {
                    ui.centered_and_justified(|ui| {
                        ui.label(
                            RichText::new("尚未提取文字，可点击上方「OCR 识别」一键提取")
                                .size(12.5)
                                .color(theme::TEXT_MUTED),
                        );
                    });
                }
            });
    }
}

impl eframe::App for HistoryApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        if self.reveal_frames == 0 {
            self.reveal_frames = 1;
            ctx.request_repaint();
        } else if self.reveal_frames == 1 {
            self.reveal_frames = 2;
            if let Some(h) = self.hwnd {
                theme::set_window_cloaked(h, false);
            }
        }
        if ctx.input(|i| i.key_pressed(Key::Escape)) {
            ctx.send_viewport_cmd(ViewportCommand::Close);
            return;
        }

        let q = self.query.trim().to_ascii_lowercase();
        let visible_indices: Vec<usize> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, e)| {
                let type_ok = match self.filter {
                    HistoryFilter::All => true,
                    HistoryFilter::Snip => e.kind.contains("截图") && !e.kind.contains("长图"),
                    HistoryFilter::Pin => e.kind.contains("贴图"),
                    HistoryFilter::Scroll => e.kind.contains("长图") || e.kind.contains("滚动"),
                };
                if !type_ok {
                    return false;
                }
                if q.is_empty() {
                    return true;
                }
                let dim = format!("{}x{}", e.width, e.height);
                e.ocr_text.to_ascii_lowercase().contains(&q)
                    || e.kind.to_ascii_lowercase().contains(&q)
                    || e.timestamp_label.to_ascii_lowercase().contains(&q)
                    || dim.contains(&q)
            })
            .map(|(i, _)| i)
            .collect();

        // Keep selection valid inside filtered list.
        let mut selected_pos = self.selected_id.as_deref().and_then(|sid| {
            visible_indices
                .iter()
                .position(|&idx| self.entries[idx].id == sid)
        });
        if selected_pos.is_none() && !visible_indices.is_empty() {
            selected_pos = Some(0);
            self.selected_id = Some(self.entries[visible_indices[0]].id.clone());
        } else if visible_indices.is_empty() {
            self.selected_id = None;
        }

        // Keyboard up/down/enter navigation when not typing in search or text box.
        if !ctx.egui_wants_keyboard_input() && !visible_indices.is_empty() {
            let (up, down, enter) = ctx.input(|i| {
                (
                    i.key_pressed(Key::ArrowUp),
                    i.key_pressed(Key::ArrowDown),
                    i.key_pressed(Key::Enter),
                )
            });
            if let Some(pos) = selected_pos {
                if up && pos > 0 {
                    let next_idx = visible_indices[pos - 1];
                    self.selected_id = Some(self.entries[next_idx].id.clone());
                    self.scroll_selected_into_view = true;
                } else if down && pos + 1 < visible_indices.len() {
                    let next_idx = visible_indices[pos + 1];
                    self.selected_id = Some(self.entries[next_idx].id.clone());
                    self.scroll_selected_into_view = true;
                } else if enter {
                    let e = &self.entries[visible_indices[pos]];
                    let _ = (self.callbacks.on_pin_image)(&e.image_path, &e.ocr_text);
                }
            }
        }

        let mut delete_id: Option<String> = None;

        // Compact single-row top command bar
        egui::Panel::top("history_topbar")
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::NONE
                    .fill(theme::SURFACE_CARD)
                    .inner_margin(Margin::symmetric(16, 10)),
            )
            .show(ui, |ui| {
                theme::draw_seam_bottom(ui);
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    theme::search_input_pill(
                        ui,
                        &mut self.query,
                        "搜索 OCR 文字、类型或尺寸...",
                        246.0,
                    );
                    theme::vertical_divider(ui, 20.0);
                    for (flt, lbl) in [
                        (HistoryFilter::All, "全部"),
                        (HistoryFilter::Snip, "截图"),
                        (HistoryFilter::Pin, "贴图"),
                        (HistoryFilter::Scroll, "长图"),
                    ] {
                        if theme::segmented_chip(ui, lbl, self.filter == flt, true).clicked() {
                            self.filter = flt;
                        }
                    }
                    theme::status_pill(
                        ui,
                        &format!("{} 条", visible_indices.len()),
                        theme::TEXT_SECONDARY,
                        theme::SURFACE_SUBTLE,
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if self.confirm_clear {
                            if theme::styled_button(ui, "确认清空", ButtonTone::Danger, true)
                                .clicked()
                            {
                                match (self.callbacks.on_clear_all)() {
                                    Ok(()) => {
                                        self.entries.clear();
                                        self.thumbs.clear();
                                        self.previews.clear();
                                        self.selected_id = None;
                                        self.confirm_clear = false;
                                        self.status_msg =
                                            Some(("已清空全部历史记录".to_string(), false));
                                    }
                                    Err(e) => {
                                        self.status_msg = Some((format!("清空失败: {e}"), true));
                                    }
                                }
                            }
                            if theme::styled_button(ui, "取消", ButtonTone::Secondary, true)
                                .clicked()
                            {
                                self.confirm_clear = false;
                            }
                        } else if theme::styled_button(
                            ui,
                            "清空全部",
                            ButtonTone::Secondary,
                            !self.entries.is_empty(),
                        )
                        .clicked()
                        {
                            self.confirm_clear = true;
                        }

                        if let Some((msg, is_err)) = &self.status_msg {
                            theme::status_pill(
                                ui,
                                msg,
                                if *is_err {
                                    theme::DANGER
                                } else {
                                    theme::ACCENT
                                },
                                if *is_err {
                                    theme::DANGER_SOFT
                                } else {
                                    theme::ACCENT_SOFT
                                },
                            );
                        }
                    });
                });
            });

        // Left Master list
        egui::Panel::left("history_sidebar")
            .resizable(false)
            .show_separator_line(false)
            .exact_size(304.0)
            .frame(
                egui::Frame::NONE
                    .fill(theme::SURFACE_SUBTLE)
                    .inner_margin(Margin::symmetric(10, 10)),
            )
            .show(ui, |ui| {
                theme::draw_seam_right(ui);
                if visible_indices.is_empty() {
                    ui.centered_and_justified(|ui| {
                        ui.label(
                            RichText::new("暂无匹配项")
                                .size(13.0)
                                .color(theme::TEXT_MUTED),
                        );
                    });
                    return;
                }
                let row_w = (ui.available_width() - 8.0).max(220.0);
                egui::ScrollArea::vertical()
                    .id_salt("history_list_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        for &idx in &visible_indices {
                            self.render_list_row(&ctx, ui, idx, row_w);
                        }
                    });
            });

        // Right Detail stage
        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(theme::BG_CANVAS)
                    .inner_margin(Margin::same(18)),
            )
            .show(ui, |ui| {
                let active_idx = self.selected_id.as_deref().and_then(|sid| {
                    visible_indices
                        .iter()
                        .copied()
                        .find(|&i| self.entries[i].id == sid)
                });
                if let Some(idx) = active_idx {
                    self.render_detail_stage(&ctx, ui, idx, &mut delete_id);
                } else {
                    ui.centered_and_justified(|ui| {
                        ui.vertical_centered(|ui| {
                            ui.add_space(120.0);
                            ui.label(theme::fluent_glyph('\u{E81C}', 34.0, theme::TEXT_MUTED));
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new("暂无匹配的历史记录")
                                    .size(14.5)
                                    .color(theme::TEXT_MUTED),
                            );
                        });
                    });
                }
            });

        if let Some(id) = delete_id {
            let deleted_pos = visible_indices
                .iter()
                .position(|&i| self.entries[i].id == id);
            match (self.callbacks.on_delete)(&id) {
                Ok(()) => {
                    self.entries.retain(|e| e.id != id);
                    self.thumbs.remove(&id);
                    self.previews.remove(&id);
                    if self.selected_id.as_deref() == Some(id.as_str()) {
                        let next = deleted_pos.and_then(|p| {
                            self.entries
                                .get(p)
                                .or_else(|| p.checked_sub(1).and_then(|q| self.entries.get(q)))
                        });
                        self.selected_id = next.map(|e| e.id.clone());
                    }
                    self.status_msg = Some(("已删除该条记录".into(), false));
                }
                Err(e) => {
                    self.status_msg = Some((format!("删除失败: {e}"), true));
                }
            }
        }
    }
}
