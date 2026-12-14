use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

use anyhow::anyhow;
use eframe::egui;
use egui::{CornerRadius, Key, Margin, RichText, Sense, Stroke, StrokeKind, Vec2, ViewportCommand};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use serde::{Deserialize, Serialize};
use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL, HWND};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Ole::CF_UNICODETEXT;
use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_SHOW};

use crate::icons::{apply_polished_dark_theme, icon_glyph, paint_icon, IconKind};
use crate::overlay::install_cjk_fonts;
use crate::theme::{self, ButtonTone};

/// Editable settings model passed between `app` config persistence and the native Settings window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsDraft {
    pub snip_hotkey: String,
    pub ocr_hotkey: String,
    pub pin_clipboard_hotkey: String,
    pub toggle_pins_hotkey: String,
    pub record_hotkey: String,
    pub ocr_engine: String,
    pub save_dir: String,
    pub auto_start: bool,
    pub resident_ocr: bool,
    pub capture_cursor: bool,
    pub record_format: String,
    pub record_highlight_clicks: bool,
    pub translate_api_url: String,
    pub translate_api_key: String,
    pub translate_model: String,
    pub translate_target_lang: String,
    pub ocr_fast_mode: bool,
    pub ocr_use_gpu: bool,
    pub translate_fast_mode: bool,
    pub filename_template: String,
    pub play_capture_sound: bool,
    pub show_capture_toast: bool,
    pub record_system_audio: bool,
    pub record_microphone: bool,
    pub watermark_text: String,
    pub watermark_mode: String,
    pub watermark_opacity: u8,
    pub update_manifest_url: String,
    pub auto_check_update: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsInitialTab {
    #[default]
    Hotkeys,
    General,
    OcrTranslate,
    Recording,
    About,
}

#[derive(Debug, Clone)]
pub struct UpdateCheckInfo {
    pub has_update: bool,
    pub current_version: String,
    pub latest_version: String,
    pub pub_date: String,
    pub notes: String,
    pub payload_json: String,
}

pub type SaveSettingsFn = Arc<dyn Fn(&SettingsDraft) -> anyhow::Result<()> + Send + Sync>;
pub type PickFolderFn = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;
pub type TestTranslateFn = Arc<dyn Fn(&SettingsDraft) -> anyhow::Result<String> + Send + Sync>;
pub type CheckUpdateFn = Arc<dyn Fn(&str) -> anyhow::Result<UpdateCheckInfo> + Send + Sync>;
pub type ApplyUpdateFn = Arc<dyn Fn(&str) -> anyhow::Result<String> + Send + Sync>;

pub struct SettingsCallbacks {
    pub on_save: SaveSettingsFn,
    pub on_pick_folder: Option<PickFolderFn>,
    pub on_test_translate: Option<TestTranslateFn>,
    pub on_check_update: Option<CheckUpdateFn>,
    pub on_apply_update: Option<ApplyUpdateFn>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    Hotkeys,
    General,
    OcrTranslate,
    Recording,
    About,
}

impl From<SettingsInitialTab> for SettingsTab {
    fn from(tab: SettingsInitialTab) -> Self {
        match tab {
            SettingsInitialTab::Hotkeys => Self::Hotkeys,
            SettingsInitialTab::General => Self::General,
            SettingsInitialTab::OcrTranslate => Self::OcrTranslate,
            SettingsInitialTab::Recording => Self::Recording,
            SettingsInitialTab::About => Self::About,
        }
    }
}

struct SettingsApp {
    draft: SettingsDraft,
    on_save: SaveSettingsFn,
    on_pick_folder: Option<PickFolderFn>,
    on_test_translate: Option<TestTranslateFn>,
    on_check_update: Option<CheckUpdateFn>,
    on_apply_update: Option<ApplyUpdateFn>,
    hwnd: Option<HWND>,
    reveal_frames: u8,
    active_tab: SettingsTab,
    recording_slot: Option<usize>,
    show_api_key: bool,
    test_tr_running: bool,
    test_tr_rx: Option<mpsc::Receiver<std::result::Result<(String, u128), String>>>,
    test_tr_ok: Option<String>,
    test_tr_err: Option<String>,
    update_check_running: bool,
    update_check_rx: Option<mpsc::Receiver<std::result::Result<UpdateCheckInfo, String>>>,
    update_info: Option<UpdateCheckInfo>,
    update_apply_running: bool,
    update_apply_rx: Option<mpsc::Receiver<std::result::Result<String, String>>>,
    update_ok: Option<String>,
    update_err: Option<String>,
    update_close_deadline: Option<Instant>,
    brand_tex: Option<egui::TextureHandle>,
    status_ok: Option<String>,
    status_err: Option<String>,
}

/// Launches the native Preferences & Hotkeys window (`eframe`) and blocks until closed.
pub fn run_settings_window(
    initial: SettingsDraft,
    initial_tab: SettingsInitialTab,
    callbacks: SettingsCallbacks,
) -> anyhow::Result<()> {
    let viewport = egui::ViewportBuilder::default()
        .with_title("闪贴 (FlashPin) 偏好设置")
        .with_icon(crate::icons::app_icon_data())
        .with_visible(false)
        .with_inner_size([860.0, 680.0])
        .with_min_inner_size([760.0, 560.0])
        .with_resizable(true)
        .with_drag_and_drop(false);

    let native_options = eframe::NativeOptions {
        viewport,
        wgpu_options: crate::theme::low_memory_wgpu_options(),
        ..Default::default()
    };

    let mut holder = Some((initial, initial_tab, callbacks));
    eframe::run_native(
        "闪贴 (FlashPin) 偏好设置",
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
            let (draft, init_tab, cbs) = holder.take().expect("settings creator runs once");
            let rgba = crate::icons::render_app_icon_rgba(64);
            let color_img = egui::ColorImage::from_rgba_unmultiplied([64, 64], &rgba);
            let brand_tex = Some(cc.egui_ctx.load_texture(
                "flashpin_settings_brand",
                color_img,
                egui::TextureOptions::LINEAR,
            ));
            Ok(Box::new(SettingsApp {
                draft,
                on_save: cbs.on_save,
                on_pick_folder: cbs.on_pick_folder,
                on_test_translate: cbs.on_test_translate,
                on_check_update: cbs.on_check_update,
                on_apply_update: cbs.on_apply_update,
                hwnd,
                reveal_frames: 0,
                active_tab: init_tab.into(),
                recording_slot: None,
                show_api_key: false,
                test_tr_running: false,
                test_tr_rx: None,
                test_tr_ok: None,
                test_tr_err: None,
                update_check_running: false,
                update_check_rx: None,
                update_info: None,
                update_apply_running: false,
                update_apply_rx: None,
                update_ok: None,
                update_err: None,
                update_close_deadline: None,
                brand_tex,
                status_ok: None,
                status_err: None,
            }))
        }),
    )
    .map_err(|e| anyhow!("failed to run settings window: {e}"))
}

impl SettingsApp {
    fn poll_hotkey_recording(&mut self, ctx: &egui::Context) {
        let Some(slot) = self.recording_slot else {
            return;
        };
        let captured = ctx.input(|i| {
            if i.key_pressed(Key::Escape) {
                return Some(None);
            }
            for ev in &i.events {
                if let egui::Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } = ev
                {
                    if let Some(key_name) = egui_key_to_token(*key) {
                        let mut parts = Vec::new();
                        if modifiers.ctrl {
                            parts.push("Ctrl");
                        }
                        if modifiers.alt {
                            parts.push("Alt");
                        }
                        if modifiers.shift {
                            parts.push("Shift");
                        }
                        parts.push(key_name);
                        return Some(Some(parts.join("+")));
                    }
                }
            }
            None
        });

        if let Some(maybe_spec) = captured {
            if let Some(spec) = maybe_spec {
                match slot {
                    0 => self.draft.snip_hotkey = spec,
                    1 => self.draft.ocr_hotkey = spec,
                    2 => self.draft.pin_clipboard_hotkey = spec,
                    3 => self.draft.toggle_pins_hotkey = spec,
                    4 => self.draft.record_hotkey = spec,
                    _ => {}
                }
            }
            self.recording_slot = None;
        }
    }

    fn draw_nav_item(&mut self, ui: &mut egui::Ui, tab: SettingsTab, icon: IconKind, label: &str) {
        let selected = self.active_tab == tab;
        let desired = Vec2::new(ui.available_width(), 36.0);
        let (rect, resp) = ui.allocate_exact_size(desired, Sense::click());

        if selected {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(8), theme::SURFACE_CARD);
            ui.painter().rect_stroke(
                rect,
                CornerRadius::same(8),
                Stroke::new(1.0, theme::BORDER_SUBTLE),
                StrokeKind::Inside,
            );
        } else if resp.hovered() {
            ui.painter()
                .rect_filled(rect, CornerRadius::same(8), theme::SURFACE_HOVER);
        }

        let icon_col = if selected {
            theme::ACCENT
        } else {
            theme::TEXT_SECONDARY
        };
        let text_col = if selected {
            theme::TEXT_PRIMARY
        } else {
            theme::TEXT_SECONDARY
        };

        let icon_rect = egui::Rect::from_min_size(
            egui::Pos2::new(rect.left() + 13.0, rect.center().y - 7.5),
            Vec2::splat(15.0),
        );
        paint_icon(ui.painter(), icon_rect, icon, icon_col);

        let galley = ui.painter().layout_no_wrap(
            label.to_string(),
            egui::FontId::new(
                13.5,
                if selected {
                    egui::FontFamily::Name("medium".into())
                } else {
                    egui::FontFamily::Proportional
                },
            ),
            text_col,
        );
        ui.painter().galley(
            egui::Pos2::new(rect.left() + 38.0, rect.center().y - galley.size().y * 0.5),
            galley,
            text_col,
        );

        if resp.clicked() {
            self.active_tab = tab;
        }
    }

    fn draw_hotkeys_tab(&mut self, ui: &mut egui::Ui) {
        page_header(
            ui,
            "全局快捷键",
            "点击「录制」后直接按下目标按键组合；保存后常驻托盘立即热重载。",
        );

        theme::section_kicker(ui, "常用操作快捷键");
        theme::card_frame().show(ui, |ui| {
            let mut rows = [
                (
                    0usize,
                    IconKind::Crop,
                    "区域截图",
                    "唤起全屏选区与智能窗口吸附",
                    &mut self.draft.snip_hotkey,
                    "Ctrl+Alt+S",
                ),
                (
                    1usize,
                    IconKind::Ocr,
                    "截图自动 OCR",
                    "框选后自动运行 PP-OCRv6 识别",
                    &mut self.draft.ocr_hotkey,
                    "Ctrl+Alt+O",
                ),
                (
                    2usize,
                    IconKind::Pin,
                    "贴剪贴板内容",
                    "将剪贴板图片或纯文本便签贴到桌面",
                    &mut self.draft.pin_clipboard_hotkey,
                    "F3",
                ),
                (
                    3usize,
                    IconKind::Collapse,
                    "显隐全部贴图",
                    "老板键：一键广播隐藏或恢复所有贴图",
                    &mut self.draft.toggle_pins_hotkey,
                    "Shift+F3",
                ),
                (
                    4usize,
                    IconKind::Video,
                    "区域 GIF / MP4 录屏",
                    "直接进入选区录屏控制面板",
                    &mut self.draft.record_hotkey,
                    "Ctrl+Alt+G",
                ),
            ];
            let total = rows.len();
            for (idx, (slot, icon, title, desc, field, preset)) in rows.iter_mut().enumerate() {
                ui.horizontal(|ui| {
                    theme::icon_badge(
                        ui,
                        icon_glyph(*icon),
                        theme::TEXT_SECONDARY,
                        theme::SURFACE_SUBTLE,
                    );
                    ui.add_space(6.0);
                    ui.vertical(|ui| {
                        ui.set_width(214.0);
                        ui.label(theme::medium(*title, 13.5, theme::TEXT_PRIMARY));
                        ui.label(RichText::new(*desc).size(11.5).color(theme::TEXT_MUTED));
                    });
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 6.0;
                        if theme::styled_button(ui, "默认", ButtonTone::Ghost, true).clicked() {
                            **field = (*preset).to_string();
                        }
                        let rec_active = self.recording_slot == Some(*slot);
                        let btn_lbl = if rec_active {
                            "请按键 (Esc)"
                        } else {
                            "录制"
                        };
                        let tone = if rec_active {
                            ButtonTone::Primary
                        } else {
                            ButtonTone::Secondary
                        };
                        if theme::styled_button(ui, btn_lbl, tone, true).clicked() {
                            self.recording_slot = if rec_active { None } else { Some(*slot) };
                        }
                        theme::keycap_row(ui, field);
                    });
                });
                if idx + 1 < total {
                    theme::hairline_divider_inset(ui, 38.0);
                }
            }
        });
    }

    fn draw_general_tab(&mut self, ui: &mut egui::Ui) {
        page_header(
            ui,
            "常规与保存",
            "配置开机自启、鼠标光标捕获、文件命名规范与截图默认保存路径。",
        );

        theme::section_kicker(ui, "启动与交互");
        theme::card_frame().show(ui, |ui| {
            setting_switch_row(
                ui,
                IconKind::Play,
                "开机自动启动 闪贴 (FlashPin)",
                "登录 Windows 后在系统托盘静默常驻，快捷键与截图宿主随时就绪",
                &mut self.draft.auto_start,
            );
            theme::hairline_divider_inset(ui, 38.0);
            setting_switch_row(
                ui,
                IconKind::Select,
                "截图与录屏默认包含鼠标光标",
                "捕获实时系统指针形状（含手型、工字光标等）",
                &mut self.draft.capture_cursor,
            );
            theme::hairline_divider_inset(ui, 38.0);
            setting_switch_row(
                ui,
                IconKind::Sparkles,
                "截图 / 贴图完成播放提示音",
                "在复制、保存或贴图完成时播放轻量系统反馈音",
                &mut self.draft.play_capture_sound,
            );
            theme::hairline_divider_inset(ui, 38.0);
            setting_switch_row(
                ui,
                IconKind::Info,
                "截图 / 保存 / 复制完成显示提示弹窗",
                "在屏幕右下角弹出操作完成状态与保存路径浮窗（关闭后静默完成）",
                &mut self.draft.show_capture_toast,
            );
        });

        ui.add_space(16.0);
        theme::section_kicker(ui, "存储与命名");
        theme::card_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                theme::icon_badge(
                    ui,
                    icon_glyph(IconKind::Folder),
                    theme::TEXT_SECONDARY,
                    theme::SURFACE_SUBTLE,
                );
                ui.add_space(6.0);
                ui.vertical(|ui| {
                    ui.label(theme::medium("默认保存目录", 13.5, theme::TEXT_PRIMARY));
                    ui.label(
                        RichText::new("Ctrl+S 另存为与录屏文件的默认初始路径")
                            .size(12.0)
                            .color(theme::TEXT_MUTED),
                    );
                });
            });
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let picker_w = if self.on_pick_folder.is_some() {
                    92.0
                } else {
                    0.0
                };
                let input_w = (ui.available_width() - picker_w - 24.0).max(160.0);
                fluent_text_input(
                    ui,
                    "settings_save_dir",
                    &mut self.draft.save_dir,
                    input_w,
                    "",
                    false,
                    true,
                );
                if let Some(picker) = &self.on_pick_folder {
                    if theme::styled_button_sized(
                        ui,
                        "浏览...",
                        ButtonTone::Secondary,
                        true,
                        Some(84.0),
                    )
                    .clicked()
                    {
                        if let Some(chosen) = picker(&self.draft.save_dir) {
                            self.draft.save_dir = chosen;
                        }
                    }
                }
            });

            theme::hairline_divider(ui);

            ui.label(theme::medium("文件命名模板", 13.5, theme::TEXT_PRIMARY));
            ui.add_space(2.0);
            ui.label(
                RichText::new(
                    "支持占位符：{yyyyMMdd} 日期 · {HHmmss} 时间 · {w} 宽 · {h} 高 · {kind} 类型",
                )
                .size(12.0)
                .color(theme::TEXT_MUTED),
            );
            ui.add_space(8.0);
            let tpl_w = (ui.available_width() - 24.0).max(160.0);
            fluent_text_input(
                ui,
                "settings_filename_tpl",
                &mut self.draft.filename_template,
                tpl_w,
                "FlashPin_{yyyyMMdd}_{HHmmss}_{w}x{h}",
                false,
                true,
            );
            ui.add_space(6.0);
            let preview_raw = if self.draft.filename_template.trim().is_empty() {
                "FlashPin_{yyyyMMdd}_{HHmmss}_{w}x{h}"
            } else {
                self.draft.filename_template.trim()
            };
            let preview = preview_raw
                .replace("{yyyyMMdd}", "20261211")
                .replace("{HHmmss}", "110530")
                .replace("{w}", "1920")
                .replace("{h}", "1080")
                .replace("{kind}", "snip");
            ui.horizontal(|ui| {
                ui.label(RichText::new("预览：").size(11.5).color(theme::TEXT_MUTED));
                ui.label(
                    RichText::new(format!("{preview}.png"))
                        .monospace()
                        .size(11.5)
                        .color(theme::TEXT_SECONDARY),
                );
            });
        });

        theme::section_kicker(ui, "默认自定义水印");
        theme::card_frame().show(ui, |ui| {
            ui.label(theme::medium("默认水印文案", 13.5, theme::TEXT_PRIMARY));
            ui.add_space(2.0);
            ui.label(
                RichText::new(
                    "截图或贴图开启水印时默认使用；支持 {date} 日期 · {time} 时间 · {datetime}",
                )
                .size(12.0)
                .color(theme::TEXT_MUTED),
            );
            ui.add_space(8.0);
            let wm_w = (ui.available_width() - 24.0).max(160.0);
            fluent_text_input(
                ui,
                "settings_wm_text",
                &mut self.draft.watermark_text,
                wm_w,
                "FlashPin · {date}",
                false,
                true,
            );
            theme::hairline_divider(ui);

            ui.horizontal(|ui| {
                theme::icon_badge(
                    ui,
                    icon_glyph(IconKind::Watermark),
                    theme::TEXT_SECONDARY,
                    theme::SURFACE_SUBTLE,
                );
                ui.add_space(6.0);
                ui.vertical(|ui| {
                    ui.label(theme::medium("水印排版位置", 13.5, theme::TEXT_PRIMARY));
                    ui.label(
                        RichText::new("支持全图斜向平铺防泄露或固定角标/居中展示")
                            .size(12.0)
                            .color(theme::TEXT_MUTED),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    for mode in annotator::WatermarkMode::ALL.into_iter().rev() {
                        let active =
                            annotator::WatermarkMode::from_str_lossy(&self.draft.watermark_mode)
                                == mode;
                        if theme::segmented_chip(ui, mode.label(), active, true).clicked() {
                            self.draft.watermark_mode = mode.as_str().to_string();
                        }
                    }
                });
            });
            theme::hairline_divider_inset(ui, 38.0);

            ui.horizontal(|ui| {
                theme::icon_badge(
                    ui,
                    icon_glyph(IconKind::Sliders),
                    theme::TEXT_SECONDARY,
                    theme::SURFACE_SUBTLE,
                );
                ui.add_space(6.0);
                ui.vertical(|ui| {
                    ui.label(theme::medium("默认水印透明度", 13.5, theme::TEXT_PRIMARY));
                    ui.label(
                        RichText::new("数值越低越柔和，不遮挡截图主体内容")
                            .size(12.0)
                            .color(theme::TEXT_MUTED),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    for (op, lbl) in [(55u8, "浓 55%"), (32u8, "中 32%"), (22u8, "淡 22%")] {
                        let active = self.draft.watermark_opacity.abs_diff(op) <= 4;
                        if theme::segmented_chip(ui, lbl, active, true).clicked() {
                            self.draft.watermark_opacity = op;
                        }
                    }
                });
            });
        });
    }

    fn draw_ocr_translate_tab(&mut self, ui: &mut egui::Ui) {
        page_header(
            ui,
            "OCR 与 AI 翻译",
            "内置 PP-OCRv6 离线高精度识别引擎，可按需接入 OpenAI 兼容文本翻译服务。",
        );

        theme::section_kicker(ui, "本地识别引擎");
        theme::card_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                theme::icon_badge(
                    ui,
                    icon_glyph(IconKind::Ocr),
                    theme::TEXT_SECONDARY,
                    theme::SURFACE_SUBTLE,
                );
                ui.add_space(6.0);
                let text_w = (ui.available_width() - 120.0).max(180.0);
                ui.vertical(|ui| {
                    ui.set_width(text_w);
                    ui.label(theme::medium(
                        "识别引擎：PP-OCRv6 离线高精度",
                        13.5,
                        theme::TEXT_PRIMARY,
                    ));
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "本地 ONNX 模型离线识别，无需联网且自动适配中英混排与表格",
                            )
                            .size(12.0)
                            .color(theme::TEXT_MUTED),
                        )
                        .wrap(),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    theme::status_pill(ui, "已启用", theme::SUCCESS, theme::SUCCESS_SOFT);
                });
            });
            theme::hairline_divider_inset(ui, 38.0);
            setting_switch_row(
                ui,
                IconKind::Sparkles,
                "托盘共享 OCR 推理池（空闲自动释放）",
                "首次 OCR 后缓存 PP-OCRv6 会话实现连续识别秒出字，空闲 3 分钟自动卸载回收内存",
                &mut self.draft.resident_ocr,
            );
            theme::hairline_divider_inset(ui, 38.0);
            setting_switch_row(
                ui,
                IconKind::Sliders,
                "极速 OCR 检测模式（推荐）",
                "使用 1280px 检测分辨率并启用批量识别；关闭则启用 1600px 超精细检测",
                &mut self.draft.ocr_fast_mode,
            );
            theme::hairline_divider_inset(ui, 38.0);
            setting_switch_row(
                ui,
                IconKind::Sparkles,
                "启用 DirectML GPU 加速 (PP-OCRv6)",
                "保持相同 PP-OCRv6 精度并优先调用显卡加速；驱动不支持时自动回退 CPU",
                &mut self.draft.ocr_use_gpu,
            );
        });

        ui.add_space(16.0);
        theme::section_kicker(ui, "AI 文本翻译");
        theme::card_frame().show(ui, |ui| {
            let tr_configured = !self.draft.translate_api_url.trim().is_empty()
                && !self.draft.translate_api_key.trim().is_empty();
            ui.horizontal(|ui| {
                theme::icon_badge(
                    ui,
                    icon_glyph(IconKind::Translate),
                    theme::TEXT_SECONDARY,
                    theme::SURFACE_SUBTLE,
                );
                ui.add_space(6.0);
                let text_w = (ui.available_width() - 120.0).max(180.0);
                ui.vertical(|ui| {
                    ui.set_width(text_w);
                    ui.label(theme::medium(
                        "OpenAI 兼容文本翻译接口",
                        13.5,
                        theme::TEXT_PRIMARY,
                    ));
                    ui.add(
                        egui::Label::new(
                            RichText::new(
                                "配置后可在截图工具栏「译」按钮 (Y)、OCR 浮条与贴图悬停条直接翻译",
                            )
                            .size(12.0)
                            .color(theme::TEXT_MUTED),
                        )
                        .wrap(),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if tr_configured {
                        theme::status_pill(ui, "已配置", theme::SUCCESS, theme::SUCCESS_SOFT);
                    } else {
                        theme::status_pill(ui, "待配置", theme::TEXT_MUTED, theme::SURFACE_SUBTLE);
                    }
                });
            });
            theme::hairline_divider(ui);

            top_field_label(ui, "接口 URL");
            let url_w = (ui.available_width() - 24.0).max(160.0);
            fluent_text_input(
                ui,
                "settings_tr_url",
                &mut self.draft.translate_api_url,
                url_w,
                "https://api.openai.com/v1/chat/completions",
                false,
                true,
            );
            ui.add_space(10.0);

            top_field_label(ui, "API Key");
            ui.horizontal(|ui| {
                let w = (ui.available_width() - 62.0 - 24.0).max(120.0);
                fluent_text_input(
                    ui,
                    "settings_tr_key",
                    &mut self.draft.translate_api_key,
                    w,
                    "sk-...",
                    !self.show_api_key,
                    self.show_api_key,
                );
                let vis_lbl = if self.show_api_key {
                    "隐藏"
                } else {
                    "显示"
                };
                if theme::segmented_chip(ui, vis_lbl, self.show_api_key, true)
                    .on_hover_text("切换明文/掩码显示 API Key")
                    .clicked()
                {
                    self.show_api_key = !self.show_api_key;
                }
            });
            ui.add_space(10.0);

            ui.horizontal(|ui| {
                let col_w = ((ui.available_width() - 12.0) * 0.5).max(120.0);
                let field_w = (col_w - 24.0).max(96.0);
                ui.vertical(|ui| {
                    ui.set_width(col_w);
                    top_field_label(ui, "模型名称");
                    fluent_text_input(
                        ui,
                        "settings_tr_model",
                        &mut self.draft.translate_model,
                        field_w,
                        "gpt-4o-mini",
                        false,
                        true,
                    );
                });
                ui.add_space(12.0);
                ui.vertical(|ui| {
                    ui.set_width(col_w);
                    top_field_label(ui, "目标语言");
                    fluent_text_input(
                        ui,
                        "settings_tr_lang",
                        &mut self.draft.translate_target_lang,
                        field_w,
                        "简体中文",
                        false,
                        true,
                    );
                });
            });
            theme::hairline_divider_inset(ui, 38.0);
            setting_switch_row(
                ui,
                IconKind::Sparkles,
                "极速翻译模式（尝试关闭思考链）",
                "对支持思考链的兼容模型尝试关闭深度思考以降低首字延迟（不支持时自动回退）",
                &mut self.draft.translate_fast_mode,
            );
            theme::hairline_divider(ui);
            ui.horizontal(|ui| {
                let can_test = !self.test_tr_running && self.on_test_translate.is_some();
                let test_lbl = if self.test_tr_running {
                    "测试中..."
                } else {
                    "测试连接"
                };
                if theme::styled_button(ui, test_lbl, ButtonTone::Secondary, can_test).clicked() {
                    if let Some(cb) = self.on_test_translate.clone() {
                        let draft = self.draft.clone();
                        let (tx, rx) = mpsc::channel();
                        let ctx_repaint = ui.ctx().clone();
                        self.test_tr_rx = Some(rx);
                        self.test_tr_running = true;
                        self.test_tr_ok = None;
                        self.test_tr_err = None;
                        std::thread::spawn(move || {
                            let t0 = Instant::now();
                            let res = cb(&draft)
                                .map(|reply| (reply, t0.elapsed().as_millis()))
                                .map_err(|e| e.to_string());
                            let _ = tx.send(res);
                            ctx_repaint.request_repaint();
                        });
                    }
                }
                if self.test_tr_running {
                    ui.add_space(6.0);
                    ui.spinner();
                    ui.label(
                        RichText::new("正在向接口发送测试请求...")
                            .size(12.0)
                            .color(theme::ACCENT),
                    );
                    ui.ctx().request_repaint_after(Duration::from_millis(50));
                } else if let Some(ok_msg) = &self.test_tr_ok {
                    ui.add_space(6.0);
                    ui.label(RichText::new(ok_msg).size(12.0).color(theme::SUCCESS));
                }
            });
            if let Some(err_msg) = &self.test_tr_err {
                ui.add_space(8.0);
                let err_w = (ui.available_width() - 24.0).max(180.0);
                egui::Frame::NONE
                    .fill(theme::DANGER_SOFT)
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(12, 8))
                    .show(ui, |ui| {
                        ui.set_max_width(err_w);
                        ui.colored_label(theme::DANGER, err_msg);
                    });
            }
        });
    }

    fn draw_recording_tab(&mut self, ui: &mut egui::Ui) {
        page_header(
            ui,
            "区域录屏偏好",
            "选择默认输出封装格式（GIF 动图或硬件加速 H.264 MP4）及鼠标点击效果。",
        );

        theme::section_kicker(ui, "输出封装与指针效果");
        theme::card_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                theme::icon_badge(
                    ui,
                    icon_glyph(IconKind::Video),
                    theme::TEXT_SECONDARY,
                    theme::SURFACE_SUBTLE,
                );
                ui.add_space(6.0);
                ui.vertical(|ui| {
                    ui.label(theme::medium("默认输出格式", 13.5, theme::TEXT_PRIMARY));
                    ui.label(
                        RichText::new("支持轻量化 GIF 动图与高压缩比 H.264 MP4 视频")
                            .size(12.0)
                            .color(theme::TEXT_MUTED),
                    );
                });
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    for (val, lbl) in [("mp4", "MP4 视频 (H.264)"), ("gif", "GIF 动图")] {
                        if theme::segmented_chip(ui, lbl, self.draft.record_format == val, true)
                            .clicked()
                        {
                            self.draft.record_format = val.to_string();
                        }
                    }
                });
            });
            theme::hairline_divider_inset(ui, 38.0);
            setting_switch_row(
                ui,
                IconKind::Sparkles,
                "录屏显示鼠标点击波纹",
                "左键/右键点击时叠加轻量化扩散波纹指示动画",
                &mut self.draft.record_highlight_clicks,
            );
        });

        theme::section_kicker(ui, "音频录制（MP4 专属）");
        theme::card_frame().show(ui, |ui| {
            setting_switch_row(
                ui,
                IconKind::Audio,
                "录制系统声音（WASAPI 内录）",
                "同步录下电脑扬声器或耳机播放的声音，自动以 AAC 封装到 MP4",
                &mut self.draft.record_system_audio,
            );
            theme::hairline_divider_inset(ui, 38.0);
            setting_switch_row(
                ui,
                IconKind::Mic,
                "录制麦克风声音",
                "同步录下默认麦克风输入并与系统声音实时混音",
                &mut self.draft.record_microphone,
            );
        });
    }

    fn draw_about_tab(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        page_header(
            ui,
            "关于与更新",
            "查看 闪贴 (FlashPin) 版本信息、配置更新源并执行轻量化在线热更新。",
        );

        theme::card_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                if let Some(tex) = &self.brand_tex {
                    ui.add(egui::Image::new((tex.id(), Vec2::splat(64.0))));
                    ui.add_space(14.0);
                }
                ui.vertical(|ui| {
                    ui.horizontal(|ui| {
                        ui.label(theme::semibold("闪贴 FlashPin", 20.0, theme::TEXT_PRIMARY));
                        theme::status_pill(
                            ui,
                            concat!("v", env!("CARGO_PKG_VERSION")),
                            theme::TEXT_SECONDARY,
                            theme::SURFACE_SUBTLE,
                        );
                    });
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "Rust 构建的高性能 Windows 原生截图、无闪贴图、离线识字与 AI 翻译工具",
                        )
                        .size(12.5)
                        .color(theme::TEXT_SECONDARY),
                    );
                    ui.add_space(8.0);
                    ui.horizontal_wrapped(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(6.0, 4.0);
                        for tag in [
                            "PP-OCRv6",
                            "DirectML GPU",
                            "AI 翻译",
                            "无闪贴图",
                            "自动打码",
                        ] {
                            theme::status_pill(
                                ui,
                                tag,
                                theme::TEXT_SECONDARY,
                                theme::SURFACE_SUBTLE,
                            );
                        }
                    });
                });
            });
        });

        ui.add_space(16.0);
        theme::section_kicker(ui, "在线增量热更新");
        theme::card_frame().show(ui, |ui| {
            ui.horizontal(|ui| {
                theme::icon_badge(
                    ui,
                    icon_glyph(IconKind::Info),
                    theme::TEXT_SECONDARY,
                    theme::SURFACE_SUBTLE,
                );
                ui.add_space(6.0);
                ui.vertical(|ui| {
                    ui.label(theme::medium(
                        "增量热更新（仅下载 ~4-5 MB 主程序）",
                        13.5,
                        theme::TEXT_PRIMARY,
                    ));
                    ui.label(
                        RichText::new(
                            "热更新会校验 SHA-256 签名并自动保留全部配置、历史与本地 OCR 模型",
                        )
                        .size(12.0)
                        .color(theme::TEXT_MUTED),
                    );
                });
            });
            theme::hairline_divider(ui);
            top_field_label(ui, "更新清单 URL (latest.json)");
            let url_w = (ui.available_width() - 24.0).max(160.0);
            fluent_text_input(
                ui,
                "settings_update_url",
                &mut self.draft.update_manifest_url,
                url_w,
                "https://github.com/DDSSY/flashpin/releases/latest/download/latest.json",
                false,
                true,
            );
            theme::hairline_divider_inset(ui, 38.0);
            setting_switch_row(
                ui,
                IconKind::Sparkles,
                "启动托盘时后台静默检查更新",
                "仅在填写更新清单地址后生效；发现新版本时仅提示桌面通知，不自动重启",
                &mut self.draft.auto_check_update,
            );
            theme::hairline_divider(ui);
            ui.horizontal(|ui| {
                let busy = self.update_check_running || self.update_apply_running;
                if let Some(checker) = &self.on_check_update {
                    let label = if self.update_check_running {
                        "正在检查..."
                    } else {
                        "检查更新"
                    };
                    if theme::styled_button_sized(
                        ui,
                        label,
                        ButtonTone::Primary,
                        !busy,
                        Some(112.0),
                    )
                    .clicked()
                    {
                        let url = self.draft.update_manifest_url.trim().to_string();
                        if url.is_empty() {
                            self.update_ok = None;
                            self.update_err =
                                Some("请先输入更新清单 URL (latest.json)".to_string());
                        } else {
                            let (tx, rx) = mpsc::channel();
                            let checker_fn = Arc::clone(checker);
                            let wake = ctx.clone();
                            self.update_check_running = true;
                            self.update_check_rx = Some(rx);
                            self.update_ok = None;
                            self.update_err = None;
                            std::thread::spawn(move || {
                                let res = checker_fn(&url).map_err(|e| e.to_string());
                                let _ = tx.send(res);
                                wake.request_repaint();
                            });
                        }
                    }
                }
                if self.update_check_running || self.update_apply_running {
                    ui.add_space(6.0);
                    ui.spinner();
                }
            });

            if let Some(info) = self.update_info.clone() {
                theme::hairline_divider(ui);
                if info.has_update {
                    ui.horizontal(|ui| {
                        ui.label(theme::semibold(
                            format!("发现新版本 v{}", info.latest_version),
                            14.0,
                            theme::ACCENT,
                        ));
                        if !info.pub_date.trim().is_empty() {
                            ui.label(
                                RichText::new(format!("· {}", info.pub_date.trim()))
                                    .size(12.0)
                                    .color(theme::TEXT_MUTED),
                            );
                        }
                    });
                    if !info.notes.trim().is_empty() {
                        ui.add_space(6.0);
                        egui::Frame::NONE
                            .fill(theme::SURFACE_SUBTLE)
                            .stroke(Stroke::new(1.0, theme::BORDER_SUBTLE))
                            .corner_radius(CornerRadius::same(7))
                            .inner_margin(Margin::same(12))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.label(
                                    RichText::new(info.notes.trim())
                                        .size(12.5)
                                        .color(theme::TEXT_PRIMARY),
                                );
                            });
                    }
                    ui.add_space(10.0);
                    if let Some(applier) = &self.on_apply_update {
                        let btn_text = if self.update_apply_running {
                            "正在下载校验并替换..."
                        } else {
                            "立即下载并热更新"
                        };
                        if theme::styled_button_sized(
                            ui,
                            btn_text,
                            ButtonTone::Primary,
                            !self.update_apply_running,
                            Some(164.0),
                        )
                        .clicked()
                        {
                            let _ = (self.on_save)(&self.draft);
                            let (tx, rx) = mpsc::channel();
                            let apply_fn = Arc::clone(applier);
                            let payload = info.payload_json.clone();
                            let wake = ctx.clone();
                            self.update_apply_running = true;
                            self.update_apply_rx = Some(rx);
                            self.update_ok = None;
                            self.update_err = None;
                            std::thread::spawn(move || {
                                let res = apply_fn(&payload).map_err(|e| e.to_string());
                                let _ = tx.send(res);
                                wake.request_repaint();
                            });
                        }
                    }
                } else {
                    ui.label(
                        RichText::new(format!(
                            "当前已是最新版本 v{}（远端 v{}）",
                            info.current_version, info.latest_version
                        ))
                        .size(12.5)
                        .color(theme::SUCCESS),
                    );
                }
            }

            if let Some(ok_msg) = &self.update_ok {
                ui.add_space(6.0);
                ui.label(RichText::new(ok_msg).size(12.5).color(theme::SUCCESS));
            }
            if let Some(err_msg) = &self.update_err {
                ui.add_space(6.0);
                ui.label(RichText::new(err_msg).size(12.5).color(theme::DANGER));
            }
        });
    }
}

fn page_header(ui: &mut egui::Ui, title: &str, subtitle: &str) {
    ui.label(theme::semibold(title, 22.0, theme::TEXT_PRIMARY));
    ui.add_space(3.0);
    ui.label(RichText::new(subtitle).size(12.5).color(theme::TEXT_MUTED));
    ui.add_space(16.0);
}

fn setting_switch_row(
    ui: &mut egui::Ui,
    icon: IconKind,
    title: &str,
    desc: &str,
    value: &mut bool,
) {
    ui.horizontal(|ui| {
        theme::icon_badge(
            ui,
            icon_glyph(icon),
            theme::TEXT_SECONDARY,
            theme::SURFACE_SUBTLE,
        );
        ui.add_space(6.0);
        let text_w = (ui.available_width() - 52.0).max(160.0);
        ui.vertical(|ui| {
            ui.set_width(text_w);
            ui.add(egui::Label::new(theme::medium(title, 13.5, theme::TEXT_PRIMARY)).wrap());
            ui.add(
                egui::Label::new(RichText::new(desc).size(12.0).color(theme::TEXT_MUTED)).wrap(),
            );
        });
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            theme::toggle_switch(ui, value);
        });
    });
}

fn egui_key_to_token(k: Key) -> Option<&'static str> {
    match k {
        Key::A => Some("A"),
        Key::B => Some("B"),
        Key::C => Some("C"),
        Key::D => Some("D"),
        Key::E => Some("E"),
        Key::F => Some("F"),
        Key::G => Some("G"),
        Key::H => Some("H"),
        Key::I => Some("I"),
        Key::J => Some("J"),
        Key::K => Some("K"),
        Key::L => Some("L"),
        Key::M => Some("M"),
        Key::N => Some("N"),
        Key::O => Some("O"),
        Key::P => Some("P"),
        Key::Q => Some("Q"),
        Key::R => Some("R"),
        Key::S => Some("S"),
        Key::T => Some("T"),
        Key::U => Some("U"),
        Key::V => Some("V"),
        Key::W => Some("W"),
        Key::X => Some("X"),
        Key::Y => Some("Y"),
        Key::Z => Some("Z"),
        Key::Num0 => Some("0"),
        Key::Num1 => Some("1"),
        Key::Num2 => Some("2"),
        Key::Num3 => Some("3"),
        Key::Num4 => Some("4"),
        Key::Num5 => Some("5"),
        Key::Num6 => Some("6"),
        Key::Num7 => Some("7"),
        Key::Num8 => Some("8"),
        Key::Num9 => Some("9"),
        Key::F1 => Some("F1"),
        Key::F2 => Some("F2"),
        Key::F3 => Some("F3"),
        Key::F4 => Some("F4"),
        Key::F5 => Some("F5"),
        Key::F6 => Some("F6"),
        Key::F7 => Some("F7"),
        Key::F8 => Some("F8"),
        Key::F9 => Some("F9"),
        Key::F10 => Some("F10"),
        Key::F11 => Some("F11"),
        Key::F12 => Some("F12"),
        Key::Space => Some("Space"),
        _ => None,
    }
}

impl SettingsApp {
    fn poll_test_translate(&mut self) {
        let Some(rx) = &self.test_tr_rx else {
            return;
        };
        if let Ok(res) = rx.try_recv() {
            self.test_tr_rx = None;
            self.test_tr_running = false;
            match res {
                Ok((reply, ms)) => {
                    let preview: String = reply.trim().chars().take(36).collect();
                    let suffix = if reply.trim().chars().count() > 36 {
                        "..."
                    } else {
                        ""
                    };
                    self.test_tr_ok = Some(format!("连接畅通 ({ms} ms) · 返回: {preview}{suffix}"));
                    self.test_tr_err = None;
                }
                Err(err) => {
                    self.test_tr_ok = None;
                    self.test_tr_err = Some(err);
                }
            }
        }
    }

    fn poll_update_tasks(&mut self, ctx: &egui::Context) {
        if let Some(rx) = &self.update_check_rx {
            if let Ok(res) = rx.try_recv() {
                self.update_check_rx = None;
                self.update_check_running = false;
                match res {
                    Ok(info) => {
                        self.update_info = Some(info);
                        self.update_err = None;
                    }
                    Err(err) => {
                        self.update_err = Some(err);
                    }
                }
            }
        }
        if let Some(rx) = &self.update_apply_rx {
            if let Ok(res) = rx.try_recv() {
                self.update_apply_rx = None;
                self.update_apply_running = false;
                match res {
                    Ok(ver) => {
                        self.update_err = None;
                        self.update_ok = Some(format!(
                            "已成功热更新至 v{ver} 并重载托盘！即将自动关闭设置窗口。"
                        ));
                        self.update_close_deadline =
                            Some(Instant::now() + Duration::from_millis(1200));
                    }
                    Err(err) => {
                        self.update_err = Some(err);
                    }
                }
            }
        }
        if let Some(deadline) = self.update_close_deadline {
            if Instant::now() >= deadline {
                self.update_close_deadline = None;
                ctx.send_viewport_cmd(ViewportCommand::Close);
            } else {
                ctx.request_repaint_after(Duration::from_millis(100));
            }
        }
    }
}

fn top_field_label(ui: &mut egui::Ui, text: &str) {
    ui.label(theme::medium(text, 12.0, theme::TEXT_SECONDARY));
    ui.add_space(5.0);
}

fn fluent_text_input(
    ui: &mut egui::Ui,
    id_salt: &str,
    value: &mut String,
    width: f32,
    hint: &str,
    password: bool,
    allow_copy: bool,
) {
    let input_id = ui.make_persistent_id(id_salt);
    let focused = ui.memory(|m| m.has_focus(input_id));
    theme::fluent_input_frame(focused).show(ui, |ui| {
        ui.set_min_size(Vec2::new(width, 20.0));
        let mut edit = egui::TextEdit::singleline(value)
            .id(input_id)
            .frame(egui::Frame::NONE)
            .margin(Margin::ZERO)
            .align(egui::Align2::LEFT_CENTER)
            .password(password)
            .desired_width(width);
        if !hint.is_empty() {
            edit = edit.hint_text(hint);
        }
        let resp = ui.add(edit);
        attach_text_context_menu(&resp, value, allow_copy);
    });
}

impl eframe::App for SettingsApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.poll_test_translate();
        let ctx = ui.ctx().clone();
        self.poll_update_tasks(&ctx);
        if self.reveal_frames == 0 {
            self.reveal_frames = 1;
            ctx.request_repaint();
        } else if self.reveal_frames == 1 {
            self.reveal_frames = 2;
            if let Some(h) = self.hwnd {
                theme::set_window_cloaked(h, false);
            }
        }
        if self.recording_slot.is_some() {
            self.poll_hotkey_recording(&ctx);
        } else if ctx.input(|i| i.key_pressed(Key::Escape)) {
            ctx.send_viewport_cmd(ViewportCommand::Close);
            return;
        }

        egui::Panel::bottom("settings_footer")
            .resizable(false)
            .show_separator_line(false)
            .frame(
                egui::Frame::NONE
                    .fill(theme::BG_CANVAS)
                    .inner_margin(Margin::symmetric(28, 12)),
            )
            .show(ui, |ui| {
                theme::draw_seam_top(ui);
                ui.horizontal(|ui| {
                    if let Some(msg) = &self.status_ok {
                        theme::status_pill(ui, msg, theme::SUCCESS, theme::SUCCESS_SOFT);
                    } else if let Some(err) = &self.status_err {
                        theme::status_pill(ui, err, theme::DANGER, theme::DANGER_SOFT);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.spacing_mut().item_spacing.x = 8.0;
                        if theme::styled_button_sized(
                            ui,
                            "保存设置",
                            ButtonTone::Primary,
                            true,
                            Some(110.0),
                        )
                        .clicked()
                        {
                            match (self.on_save)(&self.draft) {
                                Ok(()) => {
                                    self.status_err = None;
                                    self.status_ok =
                                        Some("已保存配置！运行中的托盘已同步热重载。".to_string());
                                }
                                Err(e) => {
                                    self.status_ok = None;
                                    self.status_err = Some(format!("保存失败: {e}"));
                                }
                            }
                        }
                        if theme::styled_button_sized(
                            ui,
                            "关闭",
                            ButtonTone::Secondary,
                            true,
                            Some(76.0),
                        )
                        .clicked()
                        {
                            ctx.send_viewport_cmd(ViewportCommand::Close);
                        }
                    });
                });
            });

        egui::Panel::left("settings_nav")
            .resizable(false)
            .show_separator_line(false)
            .exact_size(220.0)
            .frame(
                egui::Frame::NONE
                    .fill(theme::BG_SIDEBAR)
                    .inner_margin(Margin::symmetric(14, 20)),
            )
            .show(ui, |ui| {
                theme::draw_seam_right(ui);
                ui.horizontal(|ui| {
                    if let Some(tex) = &self.brand_tex {
                        ui.add(egui::Image::new((tex.id(), Vec2::splat(34.0))));
                        ui.add_space(8.0);
                    }
                    ui.vertical(|ui| {
                        ui.label(theme::semibold("闪贴", 15.5, theme::TEXT_PRIMARY));
                        ui.label(
                            RichText::new(concat!("FlashPin v", env!("CARGO_PKG_VERSION")))
                                .size(11.5)
                                .color(theme::TEXT_MUTED),
                        );
                    });
                });
                ui.add_space(20.0);
                ui.spacing_mut().item_spacing.y = 4.0;
                self.draw_nav_item(ui, SettingsTab::Hotkeys, IconKind::Keyboard, "快捷键");
                self.draw_nav_item(ui, SettingsTab::General, IconKind::Sliders, "常规与保存");
                self.draw_nav_item(
                    ui,
                    SettingsTab::OcrTranslate,
                    IconKind::Sparkles,
                    "OCR 与翻译",
                );
                self.draw_nav_item(ui, SettingsTab::Recording, IconKind::Video, "区域录屏");
                self.draw_nav_item(ui, SettingsTab::About, IconKind::Info, "关于与更新");

                let bottom_pad = (ui.available_height() - 62.0).max(16.0);
                ui.add_space(bottom_pad);
                theme::hairline_divider(ui);
                if self.draft.ocr_use_gpu {
                    theme::status_dot_row(ui, "推理加速", "DirectML", theme::ACCENT);
                } else {
                    theme::status_dot_row(ui, "推理加速", "CPU", theme::TEXT_MUTED);
                }
                ui.add_space(4.0);
                let tr_ok = !self.draft.translate_api_url.trim().is_empty()
                    && !self.draft.translate_api_key.trim().is_empty();
                if tr_ok {
                    theme::status_dot_row(ui, "AI 翻译", "已就绪", theme::SUCCESS);
                } else {
                    theme::status_dot_row(ui, "AI 翻译", "未配置", theme::TEXT_MUTED);
                }
            });

        egui::CentralPanel::default()
            .frame(
                egui::Frame::NONE
                    .fill(theme::BG_CANVAS)
                    .inner_margin(Margin::symmetric(34, 22)),
            )
            .show(ui, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| match self.active_tab {
                    SettingsTab::Hotkeys => self.draw_hotkeys_tab(ui),
                    SettingsTab::General => self.draw_general_tab(ui),
                    SettingsTab::OcrTranslate => self.draw_ocr_translate_tab(ui),
                    SettingsTab::Recording => self.draw_recording_tab(ui),
                    SettingsTab::About => self.draw_about_tab(ui, &ctx),
                });
            });
    }
}

struct ClipboardGuard;
impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

fn read_clipboard_text() -> Option<String> {
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_err() {
            return None;
        }
        OpenClipboard(None).ok()?;
        let _guard = ClipboardGuard;
        let h = GetClipboardData(CF_UNICODETEXT.0 as u32).ok()?;
        let hglobal = HGLOBAL(h.0);
        let ptr = GlobalLock(hglobal) as *const u16;
        if ptr.is_null() {
            return None;
        }
        let mut len = 0usize;
        while len < 65536 && *ptr.add(len) != 0 {
            len += 1;
        }
        let txt = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
        let _ = GlobalUnlock(hglobal);
        Some(txt)
    }
}

fn write_clipboard_text(text: &str) {
    let utf16: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes_len = utf16.len() * std::mem::size_of::<u16>();
    unsafe {
        if OpenClipboard(None).is_err() {
            return;
        }
        let _guard = ClipboardGuard;
        let _ = EmptyClipboard();
        let Ok(hmem) = GlobalAlloc(GMEM_MOVEABLE, bytes_len) else {
            return;
        };
        let ptr = GlobalLock(hmem) as *mut u16;
        if ptr.is_null() {
            let _ = GlobalFree(Some(hmem));
            return;
        }
        std::ptr::copy_nonoverlapping(utf16.as_ptr(), ptr, utf16.len());
        let _ = GlobalUnlock(hmem);
        if SetClipboardData(CF_UNICODETEXT.0 as u32, Some(HANDLE(hmem.0))).is_err() {
            let _ = GlobalFree(Some(hmem));
        }
    }
}

fn attach_text_context_menu(resp: &egui::Response, buf: &mut String, allow_copy: bool) {
    resp.context_menu(|ui| {
        let clip_text = read_clipboard_text().map(|s| s.replace(['\r', '\n'], ""));
        let can_paste = clip_text.as_ref().is_some_and(|s| !s.is_empty());
        if ui
            .add_enabled(can_paste, egui::Button::new("粘贴并替换 (Ctrl+V)"))
            .clicked()
        {
            if let Some(txt) = clip_text {
                *buf = txt.trim().to_string();
            }
            ui.close();
        }
        if ui
            .add_enabled(allow_copy && !buf.is_empty(), egui::Button::new("复制全部"))
            .clicked()
        {
            write_clipboard_text(buf);
            ui.close();
        }
        if ui
            .add_enabled(!buf.is_empty(), egui::Button::new("清空"))
            .clicked()
        {
            buf.clear();
            ui.close();
        }
    });
}
