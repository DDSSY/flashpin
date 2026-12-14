#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod clipboard;
mod config;
mod dialogs;
mod history;
mod notify;
mod ocr_server;
mod snip_host;
mod translate;
mod tray;
mod updater;

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use capture::{
    capture_rect, capture_virtual_desktop, capture_virtual_desktop_fast, enumerate_monitors,
    CaptureBackend, CapturedImage, Rect, ScrollDirection, VirtualDesktop,
};
use clipboard::ClipboardContent;
use config::AppConfig;
use history::HistoryStore;
use ocr::{
    available_languages, default_models_dir, OcrEngine, OcrError, OcrResult, PaddleOnnxConfig,
    PaddleOnnxOcrEngine, WindowsOcrEngine,
};
use pin_ui::{
    run_history_window, run_pin_window, run_record_window, run_scroll_capture_window,
    run_settings_window, run_snip_overlay, HistoryCallbacks, PickSavePathFn, PinHostCallbacks,
    PinSaveAsFn, PinWindowOptions, RecordFinishAction, RecordFormat, RecordWindowOptions,
    RenderNoteFn, ScrollFinishAction, ScrollWindowOptions, SettingsCallbacks, SettingsInitialTab,
    SnipAction, SnipOverlayOptions, TranslateStreamFn, TranslateTextFn, UpdateCheckInfo,
};
use region_detect::{RegionDetector, Win32RegionDetector};
use windows::core::PCWSTR;
use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Console::{AttachConsole, ATTACH_PARENT_PROCESS};
use windows::Win32::System::Diagnostics::Debug::MessageBeep;
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::MB_OK;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OcrEngineKind {
    Auto,
    Paddle,
    Windows,
}

enum Command {
    Help,
    Version,
    Monitors,
    Detect {
        point: Option<(i32, i32)>,
    },
    Capture {
        output: Option<PathBuf>,
        rect: Option<Rect>,
        backend: CaptureBackend,
        no_clipboard: bool,
    },
    Ocr {
        input: Option<PathBuf>,
        rect: Option<Rect>,
        engine: OcrEngineKind,
        models_dir: Option<PathBuf>,
        lang: Option<String>,
        json: bool,
        no_clipboard: bool,
    },
    Snip {
        output: Option<PathBuf>,
        engine: OcrEngineKind,
        models_dir: Option<PathBuf>,
        lang: Option<String>,
        auto_ocr: bool,
        no_clipboard: bool,
    },
    Pin {
        input: PathBuf,
        pos: Option<(i32, i32)>,
        ocr_json: Option<PathBuf>,
        delete_temp: bool,
        engine: OcrEngineKind,
        models_dir: Option<PathBuf>,
        lang: Option<String>,
        no_auto_ocr: bool,
        no_clipboard: bool,
        ready_event: Option<String>,
    },
    Tray {
        engine: Option<OcrEngineKind>,
        models_dir: Option<PathBuf>,
        lang: Option<String>,
        no_single_instance: bool,
    },
    Settings {
        tab: SettingsInitialTab,
    },
    Scroll {
        rect: Rect,
        auto_scroll: bool,
        direction: ScrollDirection,
        no_clipboard: bool,
    },
    Record {
        rect: Rect,
        fps: u16,
        format: Option<RecordFormat>,
        no_clipboard: bool,
    },
    PinClipboard {
        no_clipboard: bool,
    },
    History {
        engine: Option<OcrEngineKind>,
        no_clipboard: bool,
    },
    SnipHost {
        models_dir: Option<PathBuf>,
        lang: Option<String>,
        initial_snip: bool,
        auto_ocr: bool,
        engine: OcrEngineKind,
    },
}

fn main() -> Result<()> {
    updater::cleanup_old_binary_on_boot();

    std::panic::set_hook(Box::new(|info| {
        let msg = format!("flashpin panic: {info}\n");
        eprintln!("{msg}");
        let log_path = std::env::temp_dir().join("flashpin-crash.log");
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .and_then(|mut f| std::io::Write::write_all(&mut f, msg.as_bytes()));
    }));

    // Ensure physical pixel coordinates match across mixed-DPI monitors.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.is_empty() {
        unsafe {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }

    let app_cfg = AppConfig::load();
    match parse_args(&args)? {
        Command::Help => print_help(),
        Command::Version => println!("闪贴 (FlashPin) v{}", env!("CARGO_PKG_VERSION")),
        Command::Monitors => run_monitors()?,
        Command::Detect { point } => run_detect(point)?,
        Command::Settings { tab } => run_settings(app_cfg, tab)?,
        Command::Scroll {
            rect,
            auto_scroll,
            direction,
            no_clipboard,
        } => run_scroll_capture(rect, auto_scroll, direction, no_clipboard)?,
        Command::Record {
            rect,
            fps,
            format,
            no_clipboard,
        } => run_record_command(rect, fps, format, no_clipboard)?,
        Command::PinClipboard { no_clipboard } => run_pin_clipboard(no_clipboard)?,
        Command::History {
            engine,
            no_clipboard,
        } => run_history_gallery(
            engine.unwrap_or_else(|| app_cfg.ocr_engine_kind()),
            no_clipboard,
        )?,
        Command::SnipHost {
            models_dir,
            lang,
            initial_snip,
            auto_ocr,
            engine,
        } => snip_host::run_snip_host_process(
            models_dir,
            lang,
            initial_snip.then_some((auto_ocr, engine)),
        )?,
        Command::Capture {
            output,
            rect,
            backend,
            no_clipboard,
        } => run_capture(output, rect, backend, no_clipboard)?,
        Command::Ocr {
            input,
            rect,
            engine,
            models_dir,
            lang,
            json,
            no_clipboard,
        } => run_ocr(
            input,
            rect,
            engine,
            models_dir.as_deref(),
            lang.as_deref(),
            json,
            no_clipboard,
        )?,
        Command::Snip {
            output,
            engine,
            models_dir,
            lang,
            auto_ocr,
            no_clipboard,
        } => run_snip(output, engine, models_dir, lang, auto_ocr, no_clipboard)?,
        Command::Pin {
            input,
            pos,
            ocr_json,
            delete_temp,
            engine,
            models_dir,
            lang,
            no_auto_ocr,
            no_clipboard,
            ready_event,
        } => run_pin(
            input,
            pos,
            ocr_json,
            delete_temp,
            engine,
            models_dir,
            lang,
            !no_auto_ocr,
            no_clipboard,
            ready_event,
        )?,
        Command::Tray {
            engine,
            models_dir,
            lang,
            no_single_instance,
        } => tray::run_tray(tray::TrayConfig {
            engine: engine.unwrap_or_else(|| app_cfg.ocr_engine_kind()),
            models_dir,
            lang,
            snip_hotkey: app_cfg.snip_hotkey,
            ocr_hotkey: app_cfg.ocr_hotkey,
            pin_clipboard_hotkey: app_cfg.pin_clipboard_hotkey,
            toggle_pins_hotkey: app_cfg.toggle_pins_hotkey,
            record_hotkey: app_cfg.record_hotkey,
            save_dir: app_cfg.save_dir,
            resident_ocr: app_cfg.resident_ocr,
            no_single_instance,
        })?,
    }
    Ok(())
}

fn parse_rect(s: &str) -> Result<Rect> {
    let parts: Vec<&str> = s.split(',').collect();
    if parts.len() != 4 {
        bail!("--rect expects x,y,w,h (got '{s}')");
    }
    let x: i32 = parts[0].trim().parse().context("invalid rect x")?;
    let y: i32 = parts[1].trim().parse().context("invalid rect y")?;
    let w: i32 = parts[2].trim().parse().context("invalid rect width")?;
    let h: i32 = parts[3].trim().parse().context("invalid rect height")?;
    let rect = Rect::new(x, y, w, h);
    if !rect.is_valid() {
        bail!("--rect width and height must be positive (got {w}x{h})");
    }
    Ok(rect)
}

fn parse_backend(s: &str) -> Result<CaptureBackend> {
    match s.to_ascii_lowercase().as_str() {
        "auto" => Ok(CaptureBackend::Auto),
        "gdi" => Ok(CaptureBackend::Gdi),
        "wgc" => Ok(CaptureBackend::Wgc),
        other => bail!("unknown backend '{other}', expected auto|gdi|wgc"),
    }
}

fn parse_ocr_engine(s: &str) -> Result<OcrEngineKind> {
    match s.to_ascii_lowercase().as_str() {
        "auto" => Ok(OcrEngineKind::Auto),
        "paddle" => Ok(OcrEngineKind::Paddle),
        "windows" => Ok(OcrEngineKind::Windows),
        other => bail!("unknown OCR engine '{other}', expected auto|paddle|windows"),
    }
}

fn parse_pos(s: &str) -> Result<(i32, i32)> {
    let parts: Vec<&str> = s.split(',').collect();
    if parts.len() != 2 {
        bail!("--pos expects x,y (got '{s}')");
    }
    let x: i32 = parts[0].trim().parse().context("invalid pos x")?;
    let y: i32 = parts[1].trim().parse().context("invalid pos y")?;
    Ok((x, y))
}

fn parse_args(args: &[String]) -> Result<Command> {
    if args.is_empty() {
        return Ok(Command::Tray {
            engine: None,
            models_dir: None,
            lang: None,
            no_single_instance: false,
        });
    }
    if args.iter().any(|a| a == "--help" || a == "-h") {
        return Ok(Command::Help);
    }
    if args.iter().any(|a| a == "--version" || a == "-V") {
        return Ok(Command::Version);
    }

    match args[0].as_str() {
        "--monitors" => Ok(Command::Monitors),
        "--detect" => {
            let point = match args.get(1) {
                Some(val) => Some(parse_pos(val)?),
                None => None,
            };
            Ok(Command::Detect { point })
        }
        "--settings" => {
            let mut tab = SettingsInitialTab::Hotkeys;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--tab" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --tab"))?;
                        tab = match val.to_ascii_lowercase().as_str() {
                            "hotkeys" => SettingsInitialTab::Hotkeys,
                            "general" => SettingsInitialTab::General,
                            "ocr" | "translate" => SettingsInitialTab::OcrTranslate,
                            "record" | "recording" => SettingsInitialTab::Recording,
                            "about" | "update" => SettingsInitialTab::About,
                            other => bail!(
                                "unknown settings tab '{other}', expected hotkeys|general|ocr|record|about"
                            ),
                        };
                    }
                    other => bail!("unknown option '{other}'"),
                }
                i += 1;
            }
            Ok(Command::Settings { tab })
        }
        "--scroll" => {
            let mut rect = None;
            let mut auto_scroll = false;
            let mut direction = ScrollDirection::Vertical;
            let mut no_clipboard = false;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--rect" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --rect"))?;
                        rect = Some(parse_rect(val)?);
                    }
                    "--direction" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --direction"))?;
                        direction = match val.to_ascii_lowercase().as_str() {
                            "vertical" | "v" => ScrollDirection::Vertical,
                            "horizontal" | "h" => ScrollDirection::Horizontal,
                            other => bail!(
                                "unknown scroll direction '{other}', expected vertical|horizontal"
                            ),
                        };
                    }
                    "--auto-scroll" => auto_scroll = true,
                    "--no-auto-scroll" => auto_scroll = false,
                    "--no-clipboard" => no_clipboard = true,
                    other => bail!("unknown option '{other}'"),
                }
                i += 1;
            }
            let rect = rect.ok_or_else(|| anyhow!("--scroll requires --rect x,y,w,h"))?;
            Ok(Command::Scroll {
                rect,
                auto_scroll,
                direction,
                no_clipboard,
            })
        }
        "--record" => {
            let mut rect = None;
            let mut fps = 10_u16;
            let mut format = None;
            let mut no_clipboard = false;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--rect" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --rect"))?;
                        rect = Some(parse_rect(val)?);
                    }
                    "--fps" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --fps"))?;
                        let parsed: u16 = val.parse().context("invalid --fps value")?;
                        fps = parsed.clamp(5, 30);
                    }
                    "--format" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --format"))?;
                        format = Some(match val.to_ascii_lowercase().as_str() {
                            "gif" => RecordFormat::Gif,
                            "mp4" => RecordFormat::Mp4,
                            other => bail!("unknown record format '{other}', expected gif|mp4"),
                        });
                    }
                    "--no-clipboard" => no_clipboard = true,
                    other => bail!("unknown option '{other}'"),
                }
                i += 1;
            }
            let rect = rect.ok_or_else(|| anyhow!("--record requires --rect x,y,w,h"))?;
            Ok(Command::Record {
                rect,
                fps,
                format,
                no_clipboard,
            })
        }
        "--pin-clipboard" => {
            let mut no_clipboard = false;
            for arg in &args[1..] {
                match arg.as_str() {
                    "--no-clipboard" => no_clipboard = true,
                    other => bail!("unknown option '{other}'"),
                }
            }
            Ok(Command::PinClipboard { no_clipboard })
        }
        "--history" => {
            let mut engine = None;
            let mut no_clipboard = false;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--engine" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --engine"))?;
                        engine = Some(parse_ocr_engine(val)?);
                    }
                    "--no-clipboard" => no_clipboard = true,
                    other => bail!("unknown option '{other}'"),
                }
                i += 1;
            }
            Ok(Command::History {
                engine,
                no_clipboard,
            })
        }
        "--snip-host" => {
            let mut models_dir = None;
            let mut lang = None;
            let mut initial_snip = false;
            let mut auto_ocr = false;
            let mut engine = OcrEngineKind::Auto;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--models-dir" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --models-dir"))?;
                        models_dir = Some(PathBuf::from(val));
                    }
                    "--lang" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --lang"))?;
                        lang = Some(val.clone());
                    }
                    "--initial-snip" => initial_snip = true,
                    "--auto-ocr" => auto_ocr = true,
                    "--engine" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --engine"))?;
                        engine = parse_ocr_engine(val)?;
                    }
                    other => bail!("unknown option '{other}'"),
                }
                i += 1;
            }
            Ok(Command::SnipHost {
                models_dir,
                lang,
                initial_snip,
                auto_ocr,
                engine,
            })
        }
        "--snip" => {
            let mut output = None;
            let mut engine = OcrEngineKind::Auto;
            let mut models_dir = None;
            let mut lang = None;
            let mut auto_ocr = false;
            let mut no_clipboard = false;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--engine" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --engine"))?;
                        engine = parse_ocr_engine(val)?;
                    }
                    "--models-dir" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --models-dir"))?;
                        models_dir = Some(PathBuf::from(val));
                    }
                    "--lang" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --lang"))?;
                        lang = Some(val.clone());
                    }
                    "--auto-ocr" => auto_ocr = true,
                    "--no-clipboard" => no_clipboard = true,
                    flag if flag.starts_with('-') => bail!("unknown flag '{flag}'"),
                    path => {
                        if output.is_some() {
                            bail!("unexpected positional argument '{path}'");
                        }
                        output = Some(PathBuf::from(path));
                    }
                }
                i += 1;
            }
            Ok(Command::Snip {
                output,
                engine,
                models_dir,
                lang,
                auto_ocr,
                no_clipboard,
            })
        }
        "--capture" => {
            let mut output = None;
            let mut rect = None;
            let mut backend = CaptureBackend::Auto;
            let mut no_clipboard = false;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--rect" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --rect"))?;
                        rect = Some(parse_rect(val)?);
                    }
                    "--backend" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --backend"))?;
                        backend = parse_backend(val)?;
                    }
                    "--no-clipboard" => no_clipboard = true,
                    flag if flag.starts_with('-') => bail!("unknown flag '{flag}'"),
                    path => {
                        if output.is_some() {
                            bail!("unexpected positional argument '{path}'");
                        }
                        output = Some(PathBuf::from(path));
                    }
                }
                i += 1;
            }
            Ok(Command::Capture {
                output,
                rect,
                backend,
                no_clipboard,
            })
        }
        "--ocr" => {
            let mut input = None;
            let mut rect = None;
            let mut engine = OcrEngineKind::Auto;
            let mut models_dir = None;
            let mut lang = None;
            let mut json = false;
            let mut no_clipboard = false;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--rect" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --rect"))?;
                        rect = Some(parse_rect(val)?);
                    }
                    "--engine" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --engine"))?;
                        engine = parse_ocr_engine(val)?;
                    }
                    "--models-dir" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --models-dir"))?;
                        models_dir = Some(PathBuf::from(val));
                    }
                    "--lang" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --lang"))?;
                        lang = Some(val.clone());
                    }
                    "--json" => json = true,
                    "--no-clipboard" => no_clipboard = true,
                    flag if flag.starts_with('-') => bail!("unknown flag '{flag}'"),
                    path => {
                        if input.is_some() {
                            bail!("unexpected positional argument '{path}'");
                        }
                        input = Some(PathBuf::from(path));
                    }
                }
                i += 1;
            }
            Ok(Command::Ocr {
                input,
                rect,
                engine,
                models_dir,
                lang,
                json,
                no_clipboard,
            })
        }
        "--pin" => {
            let mut input = None;
            let mut pos = None;
            let mut ocr_json = None;
            let mut delete_temp = false;
            let mut engine = OcrEngineKind::Auto;
            let mut models_dir = None;
            let mut lang = None;
            let mut no_auto_ocr = false;
            let mut no_clipboard = false;
            let mut ready_event = None;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--pos" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --pos"))?;
                        pos = Some(parse_pos(val)?);
                    }
                    "--ocr-json" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --ocr-json"))?;
                        ocr_json = Some(PathBuf::from(val));
                    }
                    "--ready-event" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --ready-event"))?;
                        ready_event = Some(val.clone());
                    }
                    "--delete-temp" => delete_temp = true,
                    "--no-auto-ocr" => no_auto_ocr = true,
                    "--no-clipboard" => no_clipboard = true,
                    "--engine" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --engine"))?;
                        engine = parse_ocr_engine(val)?;
                    }
                    "--models-dir" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --models-dir"))?;
                        models_dir = Some(PathBuf::from(val));
                    }
                    "--lang" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --lang"))?;
                        lang = Some(val.clone());
                    }
                    flag if flag.starts_with('-') => bail!("unknown flag '{flag}'"),
                    path => {
                        if input.is_some() {
                            bail!("unexpected positional argument '{path}'");
                        }
                        input = Some(PathBuf::from(path));
                    }
                }
                i += 1;
            }
            let input = input.ok_or_else(|| anyhow!("--pin requires an input image path"))?;
            Ok(Command::Pin {
                input,
                pos,
                ocr_json,
                delete_temp,
                engine,
                models_dir,
                lang,
                no_auto_ocr,
                no_clipboard,
                ready_event,
            })
        }
        "--tray" | "--daemon" => {
            let mut engine = None;
            let mut models_dir = None;
            let mut lang = None;
            let mut no_single_instance = false;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--engine" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --engine"))?;
                        engine = Some(parse_ocr_engine(val)?);
                    }
                    "--models-dir" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --models-dir"))?;
                        models_dir = Some(PathBuf::from(val));
                    }
                    "--lang" => {
                        i += 1;
                        let val = args
                            .get(i)
                            .ok_or_else(|| anyhow!("missing value for --lang"))?;
                        lang = Some(val.clone());
                    }
                    "--no-single-instance" => no_single_instance = true,
                    other => bail!("unknown option '{other}'"),
                }
                i += 1;
            }
            Ok(Command::Tray {
                engine,
                models_dir,
                lang,
                no_single_instance,
            })
        }
        other => bail!("unknown command '{other}' (try --help)"),
    }
}

fn print_help() {
    println!(
        concat!(
            "闪贴 (FlashPin) v",
            env!("CARGO_PKG_VERSION"),
            ": Instant Snip + WGC HDR/Stream + Annotations + Scroll + GIF/MP4 Record + Pin + AI Translate + PP-OCRv6

USAGE:
  flashpin                     Start in system tray mode (with prewarmed instant snip & warm OCR)
  flashpin --version           Print version information
  flashpin --settings [--tab hotkeys|general|ocr|record|about]
  flashpin --history           Open Capture & OCR History gallery
  flashpin --pin-clipboard [--no-clipboard]
  flashpin --scroll --rect x,y,w,h [--auto-scroll] [--direction vertical|horizontal] [--no-clipboard]
  flashpin --record --rect x,y,w,h [--fps 10|15|24|30] [--format gif|mp4] [--no-clipboard]
  flashpin --tray [--engine auto|paddle|windows] [--models-dir <dir>] [--lang <tag>] [--no-single-instance]
  flashpin --monitors
  flashpin --detect [x,y]
  flashpin --snip [output.png] [--auto-ocr] [--engine auto|paddle|windows] [--models-dir <dir>] [--lang <tag>] [--no-clipboard]
  flashpin --snip-host [--models-dir <dir>] [--lang <tag>]
  flashpin --pin <input.png> [--pos x,y] [--ocr-json <file>] [--no-auto-ocr] [--engine auto|paddle|windows] [--models-dir <dir>] [--lang <tag>] [--no-clipboard]
  flashpin --capture [output.png] [--rect x,y,w,h] [--backend auto|gdi|wgc] [--no-clipboard]
  flashpin --ocr [input.png] [--rect x,y,w,h] [--engine auto|paddle|windows] [--models-dir <dir>] [--lang <tag>] [--json] [--no-clipboard]

HOTKEYS (configurable via --settings, default):
  Ctrl+Alt+S   Launch interactive fullscreen snip overlay
  Ctrl+Alt+O   Launch interactive fullscreen snip overlay with auto OCR
  F3           Pin clipboard image or text note to desktop
  Shift+F3     Toggle visibility of all floating pin windows
  Ctrl+Alt+G   Select region to record animated GIF / MP4"
        )
    );
}

fn run_monitors() -> Result<()> {
    let monitors = enumerate_monitors()?;
    let desktop = VirtualDesktop::from_monitors(monitors.clone());
    println!(
        "Virtual desktop: {:?} | Monitors: {}",
        desktop.whole_rect(),
        monitors.len()
    );
    for (idx, m) in monitors.iter().enumerate() {
        println!(
            "  [{idx}] {} ({}) rect=({}, {}, {}x{}) primary={} hdr={} white_nits={} rot={}deg",
            m.device_name,
            m.friendly_name,
            m.rect.x,
            m.rect.y,
            m.rect.width,
            m.rect.height,
            m.is_primary,
            m.hdr_enabled,
            m.sdr_white_nits,
            m.rotation_deg
        );
    }
    let langs = available_languages().unwrap_or_default();
    println!("Installed Windows OCR languages: {:?}", langs);

    let default_dir = default_models_dir();
    match PaddleOnnxConfig::discover(None) {
        Some(cfg) => println!(
            "PaddleOCR ONNX: READY (dll={}, det={}, rec={})",
            cfg.onnxruntime_dll.display(),
            cfg.det_model.display(),
            cfg.rec_model.display()
        ),
        None => println!(
            "PaddleOCR ONNX: NOT INSTALLED (default dir: {}; run scripts/setup-paddle-ocr.ps1)",
            default_dir
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "<unavailable>".into())
        ),
    }
    Ok(())
}

fn run_capture(
    output: Option<PathBuf>,
    rect: Option<Rect>,
    backend: CaptureBackend,
    no_clipboard: bool,
) -> Result<()> {
    let t0 = Instant::now();
    let img = match rect {
        Some(r) => capture_rect(r, backend)?,
        None => capture_virtual_desktop(backend)?,
    };
    let elapsed_ms = t0.elapsed().as_millis();

    if let Some(path) = &output {
        img.save_png(path)?;
        println!(
            "Captured {}x{} in {} ms -> saved to {}",
            img.width,
            img.height,
            elapsed_ms,
            path.display()
        );
    } else {
        println!("Captured {}x{} in {} ms", img.width, img.height, elapsed_ms);
    }

    if !no_clipboard {
        clipboard::copy_image_to_clipboard(&img)?;
        println!("Copied image to Windows clipboard.");
    }
    Ok(())
}

fn build_ocr_engine(
    kind: OcrEngineKind,
    lang: Option<&str>,
    models_dir: Option<&Path>,
) -> Result<Box<dyn OcrEngine>> {
    let app_cfg = AppConfig::load();
    let det_limit = if app_cfg.ocr_fast_mode { 1280 } else { 1600 };
    match kind {
        OcrEngineKind::Paddle => {
            let mut cfg = PaddleOnnxConfig::discover(models_dir).ok_or_else(|| {
                let checked = models_dir
                    .map(PathBuf::from)
                    .or_else(default_models_dir)
                    .map(|p| p.display().to_string())
                    .unwrap_or_else(|| "<unknown>".into());
                anyhow!(
                    "PaddleOCR ONNX models or onnxruntime.dll not found in {checked}. Run scripts/setup-paddle-ocr.ps1 first."
                )
            })?;
            cfg.det_params.limit_side_len = det_limit;
            cfg.use_gpu = app_cfg.ocr_use_gpu;
            Ok(Box::new(PaddleOnnxOcrEngine::new(cfg)?))
        }
        OcrEngineKind::Auto => {
            if let Some(mut cfg) = PaddleOnnxConfig::discover(models_dir) {
                cfg.det_params.limit_side_len = det_limit;
                cfg.use_gpu = app_cfg.ocr_use_gpu;
                Ok(Box::new(PaddleOnnxOcrEngine::new(cfg)?))
            } else {
                Ok(Box::new(WindowsOcrEngine::new(lang)?))
            }
        }
        OcrEngineKind::Windows => Ok(Box::new(WindowsOcrEngine::new(lang)?)),
    }
}

fn run_ocr(
    input: Option<PathBuf>,
    rect: Option<Rect>,
    engine_kind: OcrEngineKind,
    models_dir: Option<&Path>,
    lang: Option<&str>,
    json: bool,
    no_clipboard: bool,
) -> Result<()> {
    let t0 = Instant::now();
    let img = match (input, rect) {
        (Some(path), Some(r)) => CapturedImage::from_file(&path)?.crop(r)?,
        (Some(path), None) => CapturedImage::from_file(&path)?,
        (None, Some(r)) => capture_rect(r, CaptureBackend::Auto)?,
        (None, None) => capture_virtual_desktop(CaptureBackend::Auto)?,
    };

    let res = if models_dir.is_none() && lang.is_none() {
        if let Some(remote_res) = ocr_server::try_remote_ocr(&img, engine_kind) {
            remote_res?
        } else {
            let engine = build_ocr_engine(engine_kind, lang, models_dir)?;
            engine.recognize(&img)?
        }
    } else {
        let engine = build_ocr_engine(engine_kind, lang, models_dir)?;
        engine.recognize(&img)?
    };
    let elapsed_ms = t0.elapsed().as_millis();

    if json {
        println!("{}", serde_json::to_string_pretty(&res)?);
    } else {
        println!(
            "[OCR {} | {} | {} lines | {} ms]\n{}",
            res.engine,
            res.language,
            res.lines.len(),
            elapsed_ms,
            res.text
        );
    }

    if !no_clipboard && !res.text.is_empty() {
        clipboard::copy_text_to_clipboard(&res.text)?;
    }
    Ok(())
}

fn run_detect(point: Option<(i32, i32)>) -> Result<()> {
    let mut detector = Win32RegionDetector::new();
    let t0 = Instant::now();
    detector.snapshot_desktop();
    let elapsed_ms = t0.elapsed().as_millis();
    let entries = detector.window_entries();

    println!(
        "Detected {} visible Z-order window(s) in {} ms:",
        entries.len(),
        elapsed_ms
    );
    for (idx, entry) in entries.iter().enumerate() {
        let r = entry.region.rect;
        println!(
            "  [{idx:02}] rect=({}, {}, {}x{}) children={} class={:?} ex=0x{:08x} proc={} title={:?}",
            r.x,
            r.y,
            r.width,
            r.height,
            entry.children.len(),
            entry.class_name,
            entry.ex_style,
            entry.region.process_name,
            entry.region.title
        );
    }

    if let Some((px, py)) = point {
        let pt = capture::Point::new(px, py);
        let initial = detector.detect_at(pt);
        println!("Point ({px}, {py}) initial hit: {:?}", initial);

        let wait_start = Instant::now();
        let mut refined = None;
        while detector.has_pending_refinement() && wait_start.elapsed().as_millis() < 200 {
            if let Some(hit) = detector.poll_refinement(pt) {
                refined = Some(hit);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        if refined.is_none() {
            refined = detector.poll_refinement(pt);
        }
        if let Some(ref hit) = refined {
            println!(
                "Point ({px}, {py}) refined UIA hit ({} ms): {:?}",
                wait_start.elapsed().as_millis(),
                hit
            );
        }

        println!("Parent hierarchy from ({px}, {py}):");
        let mut level = 0usize;
        if let Some(first) = refined.or(initial) {
            let r = first.rect;
            println!(
                "  level {level}: ({}, {}, {}x{})",
                r.x, r.y, r.width, r.height
            );
            let mut prev = r;
            while let Some(parent) = detector.step_parent() {
                if parent == prev {
                    break;
                }
                level += 1;
                println!(
                    "  level {level}: ({}, {}, {}x{})",
                    parent.x, parent.y, parent.width, parent.height
                );
                prev = parent;
            }
        }
    }
    Ok(())
}

pub(crate) struct LazyOcrEngine {
    kind: OcrEngineKind,
    models_dir: Option<PathBuf>,
    lang: Option<String>,
    inner: OnceLock<std::result::Result<Box<dyn OcrEngine>, String>>,
}

impl LazyOcrEngine {
    pub(crate) fn new(
        kind: OcrEngineKind,
        models_dir: Option<PathBuf>,
        lang: Option<String>,
    ) -> Self {
        Self {
            kind,
            models_dir,
            lang,
            inner: OnceLock::new(),
        }
    }
}

impl OcrEngine for LazyOcrEngine {
    fn name(&self) -> &str {
        match self.inner.get() {
            Some(Ok(engine)) => engine.name(),
            _ => "lazy-ocr",
        }
    }

    fn recognize(&self, image: &CapturedImage) -> ocr::Result<OcrResult> {
        if self.models_dir.is_none() && self.lang.is_none() {
            if let Some(Ok(ok_res)) = ocr_server::try_remote_ocr(image, self.kind) {
                return Ok(ok_res);
            }
        }
        let engine_res = self.inner.get_or_init(|| {
            build_ocr_engine(self.kind, self.lang.as_deref(), self.models_dir.as_deref())
                .map_err(|e| e.to_string())
        });
        match engine_res {
            Ok(engine) => engine.recognize(image),
            Err(msg) => Err(OcrError::Runtime(msg.clone())),
        }
    }
}

pub(crate) fn default_save_dir() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .map(|p| PathBuf::from(p).join("Pictures").join("FlashPin"))
        .unwrap_or_else(std::env::temp_dir)
}

fn default_save_path_for(kind: &str, width: u32, height: u32, ext: &str) -> PathBuf {
    let cfg = AppConfig::load();
    let base = if cfg.save_dir.trim().is_empty() {
        default_save_dir()
    } else {
        PathBuf::from(cfg.save_dir.trim())
    };
    let filename = config::format_save_filename(&cfg.filename_template, kind, width, height, ext);
    base.join(filename)
}

fn default_gif_save_path(rect: Rect) -> PathBuf {
    default_save_path_for(
        "record",
        rect.width.max(0) as u32,
        rect.height.max(0) as u32,
        "gif",
    )
}

pub(crate) fn maybe_play_capture_sound() {
    if AppConfig::load().play_capture_sound {
        unsafe {
            let _ = MessageBeep(MB_OK);
        }
    }
}

pub(crate) fn maybe_show_capture_toast(title: &str, body: &str) {
    if AppConfig::load().show_capture_toast {
        notify::show_desktop_toast(title, body);
    }
}

pub(crate) fn make_pin_host_callbacks(
    models_dir: Option<PathBuf>,
    lang: Option<String>,
    no_clipboard: bool,
) -> PinHostCallbacks {
    let kind = AppConfig::load().ocr_engine_kind();
    let ocr_engine: Arc<dyn OcrEngine> = Arc::new(LazyOcrEngine::new(kind, models_dir, lang));
    PinHostCallbacks {
        ocr_engine: Some(ocr_engine),
        auto_ocr: false,
        on_copy_image: Arc::new(move |img| {
            if no_clipboard {
                return Ok(());
            }
            clipboard::copy_image_to_clipboard(img)?;
            maybe_play_capture_sound();
            maybe_show_capture_toast(
                "闪贴 已复制贴图",
                &format!("{}×{} 已写入剪贴板", img.width, img.height),
            );
            Ok(())
        }),
        on_copy_text: Arc::new(move |text| {
            if no_clipboard {
                return Ok(());
            }
            clipboard::copy_text_to_clipboard(text)?;
            maybe_show_capture_toast(
                "闪贴 OCR 已复制",
                &format!("已复制 {} 个字符", text.chars().count()),
            );
            Ok(())
        }),
        on_save_image: Arc::new(move |img| {
            let path = default_save_path_for("pin", img.width, img.height, "png");
            img.save_png(&path)?;
            if !no_clipboard {
                let _ = HistoryStore::default_store().record_image(img, "pin_save", None);
                maybe_play_capture_sound();
                maybe_show_capture_toast("闪贴 贴图已保存", &path.display().to_string());
            }
            Ok(path)
        }),
        on_save_as: (!no_clipboard).then(|| {
            Arc::new(|img: &CapturedImage| {
                let def = default_save_path_for("pin", img.width, img.height, "png");
                let Some(path) = dialogs::pick_save_image_path(&def) else {
                    return Ok(None);
                };
                img.save_image(&path)?;
                let _ = HistoryStore::default_store().record_image(img, "pin_save", None);
                maybe_play_capture_sound();
                maybe_show_capture_toast("闪贴 贴图已保存", &path.display().to_string());
                Ok(Some(path))
            }) as PinSaveAsFn
        }),
        on_translate_text: Some(make_translate_cb()),
        on_translate_stream: Some(make_translate_stream_cb()),
        on_render_note_image: Some(
            Arc::new(|text: &str| clipboard::render_text_note_image(text)) as RenderNoteFn,
        ),
    }
}

fn save_last_snip_rect(rect: Rect) {
    if !rect.is_valid() {
        return;
    }
    let mut cfg = AppConfig::load();
    cfg.last_snip_rect = Some([rect.x, rect.y, rect.width, rect.height]);
    let _ = cfg.save();
}

fn run_settings(cfg: AppConfig, initial_tab: SettingsInitialTab) -> Result<()> {
    let prev_auto = cfg.auto_start;
    run_settings_window(
        cfg.to_settings_draft(),
        initial_tab,
        SettingsCallbacks {
            on_save: Arc::new(move |draft| {
                let updated = AppConfig::from_settings_draft(draft)?;
                if updated.auto_start != prev_auto || updated.auto_start {
                    config::apply_auto_start(updated.auto_start)?;
                }
                updated.save()
            }),
            on_pick_folder: Some(Arc::new(dialogs::pick_folder)),
            on_test_translate: Some(Arc::new(|draft: &pin_ui::SettingsDraft| {
                let cfg = AppConfig::from_settings_draft(draft)?;
                translate::translate_text(&cfg, "Hello")
            })),
            on_check_update: Some(Arc::new(
                |manifest_url: &str| match updater::check_for_update(manifest_url)? {
                    updater::UpdateCheckOutcome::UpToDate { current, latest } => {
                        Ok(UpdateCheckInfo {
                            has_update: false,
                            current_version: current,
                            latest_version: latest,
                            pub_date: String::new(),
                            notes: String::new(),
                            payload_json: String::new(),
                        })
                    }
                    updater::UpdateCheckOutcome::Available(m) => {
                        let payload_json = serde_json::to_string(&m)?;
                        Ok(UpdateCheckInfo {
                            has_update: true,
                            current_version: env!("CARGO_PKG_VERSION").to_string(),
                            latest_version: m.version,
                            pub_date: m.pub_date,
                            notes: m.notes,
                            payload_json,
                        })
                    }
                },
            )),
            on_apply_update: Some(Arc::new(|payload_json: &str| {
                let manifest: updater::UpdateManifest = serde_json::from_str(payload_json)?;
                updater::download_and_apply_update(&manifest)
            })),
        },
    )
}

pub(crate) fn make_translate_cb() -> TranslateTextFn {
    Arc::new(|text: &str| {
        let cfg = AppConfig::load();
        translate::translate_text(&cfg, text)
    })
}

pub(crate) fn make_translate_stream_cb() -> TranslateStreamFn {
    Arc::new(|text: &str, on_delta: &mut dyn FnMut(&str)| {
        let cfg = AppConfig::load();
        translate::translate_text_stream(&cfg, text, on_delta)
    })
}

fn run_snip(
    output: Option<PathBuf>,
    engine_kind: OcrEngineKind,
    models_dir: Option<PathBuf>,
    lang: Option<String>,
    auto_ocr: bool,
    no_clipboard: bool,
) -> Result<()> {
    let app_cfg = AppConfig::load();
    let (screenshot, desktop_rect) =
        capture_virtual_desktop_fast(CaptureBackend::Auto, app_cfg.capture_cursor)?;
    let preconverted_rgba = Some(screenshot.to_rgba());

    let detector = Box::new(Win32RegionDetector::new());
    let ocr_engine: Arc<dyn OcrEngine> = Arc::new(LazyOcrEngine::new(
        engine_kind,
        models_dir.clone(),
        lang.clone(),
    ));

    let action = run_snip_overlay(SnipOverlayOptions {
        screenshot,
        preconverted_rgba,
        desktop_rect,
        detector,
        ocr_engine: Some(ocr_engine),
        auto_ocr,
        last_rect: app_cfg
            .last_snip_rect
            .map(|[x, y, w, h]| Rect::new(x, y, w, h)),
        default_watermark: app_cfg.default_watermark(),
        on_translate_text: Some(make_translate_cb()),
        on_translate_stream: Some(make_translate_stream_cb()),
    })?;

    handle_snip_action(action, output, engine_kind, models_dir, lang, no_clipboard)
}

pub(crate) fn handle_snip_action(
    action: SnipAction,
    output: Option<PathBuf>,
    engine_kind: OcrEngineKind,
    models_dir: Option<PathBuf>,
    lang: Option<String>,
    no_clipboard: bool,
) -> Result<()> {
    match action {
        SnipAction::CopyImage {
            image: img,
            screen_rect,
        } => {
            if !no_clipboard {
                clipboard::copy_image_to_clipboard(&img)?;
            }
            if let Some(path) = output {
                img.save_image(&path)?;
                if !no_clipboard {
                    maybe_show_capture_toast("闪贴 已保存截图", &path.display().to_string());
                }
                println!(
                    "Snipped {}x{} -> saved to {}",
                    img.width,
                    img.height,
                    path.display()
                );
            } else {
                if !no_clipboard {
                    maybe_show_capture_toast(
                        "闪贴 已复制截图",
                        &format!("{}×{} 已写入剪贴板", img.width, img.height),
                    );
                }
                println!("Snipped {}x{} to clipboard.", img.width, img.height);
            }
            if !no_clipboard {
                let img_bg = img.clone();
                std::thread::spawn(move || {
                    save_last_snip_rect(screen_rect);
                    let _ = HistoryStore::default_store().record_image(&img_bg, "snip", None);
                });
                maybe_play_capture_sound();
            }
        }
        SnipAction::PinImage {
            image,
            screen_rect,
            ocr_result,
        } => {
            if !no_clipboard
                && ocr_result.is_none()
                && snip_host::try_spawn_pin_via_host(
                    &image,
                    Some((screen_rect.x, screen_rect.y)),
                    false,
                    engine_kind,
                    1,
                    None,
                )
            {
                let img_bg = image.clone();
                std::thread::spawn(move || {
                    save_last_snip_rect(screen_rect);
                    let _ = HistoryStore::default_store().record_image(&img_bg, "pin", None);
                });
                maybe_play_capture_sound();
                println!(
                    "Pinned {}x{} via host at ({}, {}).",
                    image.width, image.height, screen_rect.x, screen_rect.y
                );
                return Ok(());
            }

            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let evt_name = format!("Local\\FlashPinPinReady_{}_{}", std::process::id(), ts);
            let mut evt_wide: Vec<u16> = evt_name.encode_utf16().collect();
            evt_wide.push(0);
            let ready_handle =
                unsafe { CreateEventW(None, true, false, PCWSTR(evt_wide.as_ptr())).ok() };

            spawn_pin_process(
                &image,
                (screen_rect.x, screen_rect.y),
                ocr_result.as_ref(),
                engine_kind,
                models_dir.as_deref(),
                lang.as_deref(),
                no_clipboard,
                ready_handle.as_ref().map(|_| evt_name.as_str()),
            )?;

            if !no_clipboard {
                let img_bg = image.clone();
                let ocr_bg = ocr_result
                    .as_ref()
                    .map(|r| r.text.clone())
                    .filter(|s| !s.is_empty());
                std::thread::spawn(move || {
                    save_last_snip_rect(screen_rect);
                    let _ = HistoryStore::default_store().record_image(
                        &img_bg,
                        "pin",
                        ocr_bg.as_deref(),
                    );
                });
                maybe_play_capture_sound();
            }

            if let Some(evt) = ready_handle {
                unsafe {
                    let _ = WaitForSingleObject(evt, 550);
                    let _ = CloseHandle(evt);
                }
            }
            println!(
                "Pinned {}x{} at ({}, {}).",
                image.width, image.height, screen_rect.x, screen_rect.y
            );
        }
        SnipAction::SaveImage {
            image: img,
            screen_rect,
        } => {
            if !no_clipboard {
                save_last_snip_rect(screen_rect);
            }
            let def_path = default_save_path_for("snip", img.width, img.height, "png");
            let path = if let Some(path) = output {
                path
            } else if no_clipboard {
                def_path
            } else {
                let Some(picked) = dialogs::pick_save_image_path(&def_path) else {
                    println!("Save cancelled.");
                    return Ok(());
                };
                picked
            };
            img.save_image(&path)?;
            if !no_clipboard {
                let _ = HistoryStore::default_store().record_image(&img, "save", None);
                maybe_play_capture_sound();
                maybe_show_capture_toast("闪贴 已保存截图", &path.display().to_string());
            }
            println!("Saved {}x{} -> {}", img.width, img.height, path.display());
        }
        SnipAction::StartScroll { screen_rect } => {
            if !no_clipboard {
                save_last_snip_rect(screen_rect);
            }
            spawn_scroll_child(screen_rect, no_clipboard)?;
            println!(
                "Started scroll capture at ({}, {}, {}x{}).",
                screen_rect.x, screen_rect.y, screen_rect.width, screen_rect.height
            );
        }
        SnipAction::StartRecord { screen_rect } => {
            if !no_clipboard {
                save_last_snip_rect(screen_rect);
            }
            let cfg = AppConfig::load();
            let fmt = if cfg.record_format.eq_ignore_ascii_case("mp4") {
                RecordFormat::Mp4
            } else {
                RecordFormat::Gif
            };
            let init_fps = if fmt == RecordFormat::Mp4 { 24 } else { 10 };
            spawn_record_child(screen_rect, init_fps, fmt, no_clipboard)?;
            println!(
                "Started screen record at ({}, {}, {}x{}).",
                screen_rect.x, screen_rect.y, screen_rect.width, screen_rect.height
            );
        }
        SnipAction::CopyText(text) => {
            if !no_clipboard && !text.is_empty() {
                clipboard::copy_text_to_clipboard(&text)?;
                maybe_play_capture_sound();
                maybe_show_capture_toast(
                    "闪贴 OCR 已复制",
                    &format!("已复制 {} 个字符", text.chars().count()),
                );
            }
            println!("OCR copied {} chars:\n{}", text.chars().count(), text);
        }
        SnipAction::CopyColor(color_str) => {
            if !no_clipboard {
                clipboard::copy_text_to_clipboard(&color_str)?;
                maybe_play_capture_sound();
                maybe_show_capture_toast("闪贴 已复制色值", &color_str);
            }
            println!("Picked color {color_str}");
        }
        SnipAction::Cancelled => {
            println!("Snip cancelled.");
        }
    }
    Ok(())
}

fn run_scroll_capture(
    rect: Rect,
    auto_scroll: bool,
    direction: ScrollDirection,
    no_clipboard: bool,
) -> Result<()> {
    let monitors = enumerate_monitors()?;
    let desktop_rect = VirtualDesktop::from_monitors(monitors)
        .whole_rect()
        .ok_or_else(|| anyhow!("no monitors available"))?;

    let action = run_scroll_capture_window(ScrollWindowOptions {
        capture_rect: rect,
        desktop_rect,
        auto_scroll_default: auto_scroll,
        initial_direction: direction,
    })?;

    match action {
        ScrollFinishAction::CopyImage(img) => {
            if !no_clipboard {
                clipboard::copy_image_to_clipboard(&img)?;
                let _ = HistoryStore::default_store().record_image(&img, "scroll", None);
                maybe_play_capture_sound();
                maybe_show_capture_toast(
                    "闪贴 长截图已复制",
                    &format!("{}×{} 已写入剪贴板", img.width, img.height),
                );
            }
            println!("Scroll capture copied {}x{}.", img.width, img.height);
        }
        ScrollFinishAction::PinImage {
            image: img,
            screen_rect,
        } => {
            if !no_clipboard {
                save_last_snip_rect(screen_rect);
                let _ = HistoryStore::default_store().record_image(&img, "scroll", None);
                maybe_play_capture_sound();
            }
            let app_cfg = AppConfig::load();
            if no_clipboard
                || !snip_host::try_spawn_pin_via_host(
                    &img,
                    Some((screen_rect.x, screen_rect.y)),
                    false,
                    app_cfg.ocr_engine_kind(),
                    1,
                    None,
                )
            {
                spawn_pin_process(
                    &img,
                    (screen_rect.x, screen_rect.y),
                    None,
                    app_cfg.ocr_engine_kind(),
                    None,
                    None,
                    no_clipboard,
                    None,
                )?;
            }
            println!("Pinned scroll capture {}x{}.", img.width, img.height);
        }
        ScrollFinishAction::PinAndOcr {
            image: img,
            screen_rect,
        } => {
            if !no_clipboard {
                save_last_snip_rect(screen_rect);
                maybe_play_capture_sound();
            }
            let app_cfg = AppConfig::load();
            let eng_kind = app_cfg.ocr_engine_kind();
            if no_clipboard
                || !snip_host::try_spawn_pin_via_host(
                    &img,
                    Some((screen_rect.x, screen_rect.y)),
                    true,
                    eng_kind,
                    1,
                    None,
                )
            {
                spawn_pin_process(
                    &img,
                    (screen_rect.x, screen_rect.y),
                    None,
                    eng_kind,
                    None,
                    None,
                    no_clipboard,
                    None,
                )?;
            }
            if !no_clipboard {
                let engine = LazyOcrEngine::new(eng_kind, None, None);
                let ocr_res = engine.recognize(&img).ok();
                let ocr_text = ocr_res.as_ref().map(|r| r.text.as_str());
                let _ = HistoryStore::default_store().record_image(&img, "scroll", ocr_text);
                if let Some(res) = ocr_res {
                    if !res.text.trim().is_empty() {
                        let _ = clipboard::copy_text_to_clipboard(&res.text);
                        maybe_show_capture_toast(
                            "闪贴 长截图已贴图并 OCR",
                            &format!("已复制 {} 个识别字符", res.text.chars().count()),
                        );
                    }
                }
            }
            println!("Pinned & OCR scroll capture {}x{}.", img.width, img.height);
        }
        ScrollFinishAction::SaveImage(img) => {
            let def_path = default_save_path_for("scroll", img.width, img.height, "png");
            let path = if no_clipboard {
                def_path
            } else {
                let Some(picked) = dialogs::pick_save_image_path(&def_path) else {
                    println!("Scroll save cancelled.");
                    return Ok(());
                };
                picked
            };
            img.save_image(&path)?;
            if !no_clipboard {
                let _ = HistoryStore::default_store().record_image(&img, "scroll", None);
                maybe_play_capture_sound();
                maybe_show_capture_toast("闪贴 长截图已保存", &path.display().to_string());
            }
            println!(
                "Scroll capture saved {}x{} -> {}",
                img.width,
                img.height,
                path.display()
            );
        }
        ScrollFinishAction::Cancelled => {
            println!("Scroll capture cancelled.");
        }
    }
    Ok(())
}

fn run_record_command(
    rect: Rect,
    fps: u16,
    format: Option<RecordFormat>,
    no_clipboard: bool,
) -> Result<()> {
    let monitors = enumerate_monitors()?;
    let desktop_rect = VirtualDesktop::from_monitors(monitors)
        .whole_rect()
        .ok_or_else(|| anyhow!("no monitors available"))?;
    let app_cfg = AppConfig::load();
    let rec_fmt = format.unwrap_or_else(|| {
        if app_cfg.record_format.eq_ignore_ascii_case("mp4") {
            RecordFormat::Mp4
        } else {
            RecordFormat::Gif
        }
    });
    let save_path = match rec_fmt {
        RecordFormat::Gif => default_gif_save_path(rect),
        RecordFormat::Mp4 => default_gif_save_path(rect).with_extension("mp4"),
    };

    let action = run_record_window(RecordWindowOptions {
        capture_rect: rect,
        desktop_rect,
        save_path,
        format: rec_fmt,
        initial_fps: fps,
        include_cursor: app_cfg.capture_cursor,
        highlight_clicks: app_cfg.record_highlight_clicks,
        record_system_audio: app_cfg.record_system_audio,
        record_microphone: app_cfg.record_microphone,
        on_pick_save_path: (!no_clipboard).then(|| {
            Arc::new(|default_p: &Path| dialogs::pick_save_gif_path(default_p)) as PickSavePathFn
        }),
        on_pick_mp4_path: (!no_clipboard).then(|| {
            Arc::new(|default_p: &Path| dialogs::pick_save_mp4_path(default_p)) as PickSavePathFn
        }),
    })?;

    match action {
        RecordFinishAction::Saved { path, frames } => {
            if !no_clipboard {
                maybe_show_capture_toast(
                    "闪贴 录屏已保存",
                    &format!("{frames} 帧 -> {}", path.display()),
                );
            }
            println!("Recorded ({frames} frames) -> {}", path.display());
        }
        RecordFinishAction::Cancelled => {
            println!("Recording cancelled.");
        }
    }
    Ok(())
}

fn run_pin_clipboard(no_clipboard: bool) -> Result<()> {
    if no_clipboard {
        println!("Skipped reading clipboard (--no-clipboard).");
        return Ok(());
    }
    let app_cfg = AppConfig::load();
    match clipboard::read_clipboard_content() {
        Some(ClipboardContent::Image(img)) => {
            let w = img.width;
            let h = img.height;
            if !snip_host::try_spawn_pin_via_host(
                &img,
                Some((120, 120)),
                false,
                app_cfg.ocr_engine_kind(),
                1,
                None,
            ) {
                spawn_pin_process(
                    &img,
                    (120, 120),
                    None,
                    app_cfg.ocr_engine_kind(),
                    None,
                    None,
                    false,
                    None,
                )?;
            }
            maybe_play_capture_sound();
            println!("Pinned clipboard image {w}x{h}.");
        }
        Some(ClipboardContent::Text(text)) => {
            let chars = text.chars().count();
            let img = clipboard::render_text_note_image(&text)?;
            if !snip_host::try_spawn_pin_via_host(
                &img,
                Some((120, 120)),
                false,
                app_cfg.ocr_engine_kind(),
                1,
                Some(&text),
            ) {
                spawn_pin_process(
                    &img,
                    (120, 120),
                    None,
                    app_cfg.ocr_engine_kind(),
                    None,
                    None,
                    false,
                    None,
                )?;
            }
            maybe_play_capture_sound();
            println!("Pinned clipboard text note ({chars} chars).");
        }
        None => {
            notify::show_desktop_toast("闪贴 剪贴板为空", "当前剪贴板没有可贴图的图片或文本");
            println!("Clipboard has no image or text to pin.");
        }
    }
    Ok(())
}

fn run_history_gallery(engine_kind: OcrEngineKind, no_clipboard: bool) -> Result<()> {
    let entries = HistoryStore::default_store().list();
    let ocr_engine: Arc<dyn OcrEngine> = Arc::new(LazyOcrEngine::new(engine_kind, None, None));
    let ocr_for_cb = ocr_engine.clone();

    let callbacks = HistoryCallbacks {
        on_copy_image: Arc::new(move |path: &Path| {
            if no_clipboard {
                return Ok(());
            }
            let img = CapturedImage::from_file(path)?;
            clipboard::copy_image_to_clipboard(&img)
        }),
        on_pin_image: Arc::new(move |path: &Path, _ocr_text: &str| {
            let img = CapturedImage::from_file(path)?;
            if !no_clipboard
                && snip_host::try_spawn_pin_via_host(
                    &img,
                    Some((80, 80)),
                    false,
                    engine_kind,
                    1,
                    None,
                )
            {
                return Ok(());
            }
            spawn_pin_process(
                &img,
                (80, 80),
                None,
                engine_kind,
                None,
                None,
                no_clipboard,
                None,
            )
        }),
        on_copy_text: Arc::new(move |text: &str| {
            if no_clipboard || text.is_empty() {
                return Ok(());
            }
            clipboard::copy_text_to_clipboard(text)
        }),
        on_ocr_image: Arc::new(move |path: &Path| {
            let img = CapturedImage::from_file(path)?;
            let res = ocr_for_cb.recognize(&img).map_err(|e| anyhow!("{e}"))?;
            if let Some(id) = path.file_stem().and_then(|s| s.to_str()) {
                let _ = HistoryStore::default_store().update_ocr_text(id, &res.text);
            }
            Ok(res.text)
        }),
        on_open_file: Arc::new(|path: &Path| {
            std::process::Command::new("explorer.exe")
                .arg("/select,")
                .arg(path)
                .spawn()?;
            Ok(())
        }),
        on_delete: Arc::new(|id: &str| HistoryStore::default_store().delete(id)),
        on_clear_all: Arc::new(|| HistoryStore::default_store().clear_all()),
    };

    run_history_window(entries, callbacks)
}

#[allow(clippy::too_many_arguments)]
fn run_pin(
    input: PathBuf,
    pos: Option<(i32, i32)>,
    ocr_json: Option<PathBuf>,
    delete_temp: bool,
    engine_kind: OcrEngineKind,
    models_dir: Option<PathBuf>,
    lang: Option<String>,
    auto_ocr: bool,
    no_clipboard: bool,
    ready_event: Option<String>,
) -> Result<()> {
    let image = CapturedImage::from_file_or_raw(&input)?;
    let initial_ocr = match &ocr_json {
        Some(path) => {
            let txt = std::fs::read_to_string(path)?;
            serde_json::from_str::<OcrResult>(&txt).ok()
        }
        None => None,
    };

    if delete_temp {
        let _ = std::fs::remove_file(&input);
        if let Some(path) = &ocr_json {
            let _ = std::fs::remove_file(path);
        }
    }

    let mut cb = make_pin_host_callbacks(models_dir.clone(), lang.clone(), no_clipboard);
    let app_cfg = AppConfig::load();
    cb.ocr_engine = Some(Arc::new(LazyOcrEngine::new(engine_kind, models_dir, lang)));
    run_pin_window(PinWindowOptions {
        image,
        initial_screen_pos: pos,
        initial_ocr,
        ocr_engine: cb.ocr_engine,
        auto_ocr,
        on_copy_image: cb.on_copy_image,
        on_copy_text: cb.on_copy_text,
        on_save_image: cb.on_save_image,
        on_save_as: cb.on_save_as,
        on_translate_text: cb.on_translate_text,
        on_translate_stream: cb.on_translate_stream,
        ready_event_name: ready_event,
        initial_note_text: None,
        initial_group: 1,
        default_watermark: app_cfg.default_watermark(),
        on_render_note_image: cb.on_render_note_image,
    })
}

#[allow(clippy::too_many_arguments)]
fn spawn_pin_process(
    image: &CapturedImage,
    pos: (i32, i32),
    ocr_result: Option<&OcrResult>,
    engine_kind: OcrEngineKind,
    models_dir: Option<&Path>,
    lang: Option<&str>,
    no_clipboard: bool,
    ready_event: Option<&str>,
) -> Result<()> {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let pid = std::process::id();
    let temp_dir = std::env::temp_dir();
    let raw_path = temp_dir.join(format!("flashpin_pin_{pid}_{ts}.bgra"));
    image.save_raw_bgra(&raw_path)?;

    let exe = std::env::current_exe()?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--pin")
        .arg(&raw_path)
        .arg("--pos")
        .arg(format!("{},{}", pos.0, pos.1))
        .arg("--delete-temp")
        .arg("--engine")
        .arg(match engine_kind {
            OcrEngineKind::Auto => "auto",
            OcrEngineKind::Paddle => "paddle",
            OcrEngineKind::Windows => "windows",
        });

    if let Some(evt) = ready_event {
        cmd.arg("--ready-event").arg(evt);
    }

    if let Some(ocr_res) = ocr_result {
        let json_path = temp_dir.join(format!("flashpin_pin_{pid}_{ts}.ocr.json"));
        std::fs::write(&json_path, serde_json::to_string(ocr_res)?)?;
        cmd.arg("--ocr-json").arg(json_path);
    }
    if let Some(dir) = models_dir {
        cmd.arg("--models-dir").arg(dir);
    }
    if let Some(l) = lang {
        cmd.arg("--lang").arg(l);
    }
    if no_clipboard {
        cmd.arg("--no-clipboard");
    }
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.spawn()?;
    Ok(())
}

pub(crate) fn spawn_snip_child(
    auto_ocr: bool,
    engine_kind: OcrEngineKind,
    models_dir: Option<&Path>,
    lang: Option<&str>,
) -> Result<()> {
    let exe = std::env::current_exe()?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--snip");
    if auto_ocr {
        cmd.arg("--auto-ocr");
    }
    let engine_arg = match engine_kind {
        OcrEngineKind::Auto => "auto",
        OcrEngineKind::Paddle => "paddle",
        OcrEngineKind::Windows => "windows",
    };
    cmd.arg("--engine").arg(engine_arg);
    if let Some(dir) = models_dir {
        cmd.arg("--models-dir").arg(dir);
    }
    if let Some(l) = lang {
        cmd.arg("--lang").arg(l);
    }
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.spawn()?;
    Ok(())
}

pub(crate) fn spawn_settings_child(tab: Option<&str>) -> Result<()> {
    let exe = std::env::current_exe()?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--settings");
    if let Some(t) = tab {
        cmd.arg("--tab").arg(t);
    }
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.spawn()?;
    Ok(())
}

fn spawn_scroll_child(rect: Rect, no_clipboard: bool) -> Result<()> {
    let exe = std::env::current_exe()?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--scroll").arg("--rect").arg(format!(
        "{},{},{},{}",
        rect.x, rect.y, rect.width, rect.height
    ));
    if no_clipboard {
        cmd.arg("--no-clipboard");
    }
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.spawn()?;
    Ok(())
}

pub(crate) fn spawn_history_child() -> Result<()> {
    let exe = std::env::current_exe()?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--history");
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.spawn()?;
    Ok(())
}

pub(crate) fn spawn_snip_host_child(
    models_dir: Option<&Path>,
    lang: Option<&str>,
    initial_snip: Option<(bool, OcrEngineKind)>,
) -> Result<std::process::Child> {
    let exe = std::env::current_exe()?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--snip-host");
    if let Some((auto_ocr, engine_kind)) = initial_snip {
        cmd.arg("--initial-snip");
        if auto_ocr {
            cmd.arg("--auto-ocr");
        }
        let engine_arg = match engine_kind {
            OcrEngineKind::Auto => "auto",
            OcrEngineKind::Paddle => "paddle",
            OcrEngineKind::Windows => "windows",
        };
        cmd.arg("--engine").arg(engine_arg);
    }
    if let Some(dir) = models_dir {
        cmd.arg("--models-dir").arg(dir);
    }
    if let Some(l) = lang {
        cmd.arg("--lang").arg(l);
    }
    cmd.creation_flags(CREATE_NO_WINDOW);
    Ok(cmd.spawn()?)
}

fn spawn_record_child(
    rect: Rect,
    fps: u16,
    format: RecordFormat,
    no_clipboard: bool,
) -> Result<()> {
    let exe = std::env::current_exe()?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--record")
        .arg("--rect")
        .arg(format!(
            "{},{},{},{}",
            rect.x, rect.y, rect.width, rect.height
        ))
        .arg("--fps")
        .arg(fps.to_string())
        .arg("--format")
        .arg(match format {
            RecordFormat::Gif => "gif",
            RecordFormat::Mp4 => "mp4",
        });
    if no_clipboard {
        cmd.arg("--no-clipboard");
    }
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.spawn()?;
    Ok(())
}

pub(crate) fn spawn_pin_clipboard_child() -> Result<()> {
    let exe = std::env::current_exe()?;
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--pin-clipboard");
    cmd.creation_flags(CREATE_NO_WINDOW);
    cmd.spawn()?;
    Ok(())
}
