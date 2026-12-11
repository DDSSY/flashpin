pub mod drag_drop;
pub mod history_ui;
pub mod icons;
pub mod inline_translate;
pub mod overlay;
pub mod pin_menu;
pub mod pin_state;
pub mod pin_window;
pub mod record_window;
pub mod scroll_window;
pub mod settings;
pub mod state;
pub mod theme;

use capture::Rect;
use ocr::OcrLine;

pub use annotator::{WatermarkMode, WatermarkOptions};
pub use eframe::egui::Context as EguiContext;
pub use history_ui::{run_history_window, HistoryCallbacks, HistoryEntryView};
pub use overlay::{
    run_prewarmed_snip_host, run_snip_overlay, HostSignal, PinHostCallbacks, SnipOverlayOptions,
    SnipTrigger,
};
pub use pin_state::{PinViewState, SelectedOcrSpan};
pub use pin_window::{run_pin_window, PinInstance, PinSaveAsFn, PinWindowOptions, RenderNoteFn};
pub use record_window::{
    run_record_window, PickSavePathFn, RecordFinishAction, RecordFormat, RecordWindowOptions,
};
pub use scroll_window::{run_scroll_capture_window, ScrollFinishAction, ScrollWindowOptions};
pub use settings::{
    run_settings_window, ApplyUpdateFn, CheckUpdateFn, PickFolderFn, SaveSettingsFn,
    SettingsCallbacks, SettingsDraft, SettingsInitialTab, TestTranslateFn, UpdateCheckInfo,
};
pub use state::{ColorFormat, SnipAction, TranslateStreamFn, TranslateTextFn};

/// Configuration snapshot for borderless topmost pin windows.
#[derive(Debug, Clone)]
pub struct PinWindowConfig {
    pub bounds: Rect,
    pub opacity: f32,
    pub click_through: bool,
    pub always_on_top: bool,
    pub ocr_lines: Vec<OcrLine>,
}

impl Default for PinWindowConfig {
    fn default() -> Self {
        Self {
            bounds: Rect::default(),
            opacity: 1.0,
            click_through: false,
            always_on_top: true,
            ocr_lines: Vec::new(),
        }
    }
}
