use std::ffi::c_void;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Result};
use capture::{capture_virtual_desktop_fast, CaptureBackend, CapturedImage, Rect};
use ocr::OcrEngine;
use pin_ui::{
    run_prewarmed_snip_host, EguiContext, HostSignal, PinWindowOptions, SnipAction, SnipTrigger,
};
use serde::{Deserialize, Serialize};
use windows::Win32::System::Threading::{
    GetCurrentProcess, ProcessPowerThrottling, SetPriorityClass, SetProcessInformation,
    ABOVE_NORMAL_PRIORITY_CLASS, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
};

use crate::history::HistoryStore;
use crate::{
    handle_snip_action, make_pin_host_callbacks, maybe_play_capture_sound, save_last_snip_rect,
    LazyOcrEngine, OcrEngineKind,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SnipHostLock {
    port: u16,
    token: String,
    pid: u32,
}

fn lock_file_path() -> PathBuf {
    std::env::temp_dir().join("flashpin-snip-host.json")
}

fn generate_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id() as u128;
    let mixed = nanos ^ (pid.wrapping_mul(0x517C_C1B7_2722_0A95));
    format!("{mixed:032x}")
}

fn engine_to_str(kind: OcrEngineKind) -> &'static str {
    match kind {
        OcrEngineKind::Auto => "auto",
        OcrEngineKind::Paddle => "paddle",
        OcrEngineKind::Windows => "windows",
    }
}

fn parse_engine_str(s: &str) -> OcrEngineKind {
    match s {
        "paddle" => OcrEngineKind::Paddle,
        "windows" => OcrEngineKind::Windows,
        _ => OcrEngineKind::Auto,
    }
}

struct HostLockCleanup {
    path: PathBuf,
    port: u16,
    shutdown: Arc<AtomicBool>,
}

impl Drop for HostLockCleanup {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        let _ = std::fs::remove_file(&self.path);
        let _ = TcpStream::connect_timeout(
            &SocketAddr::from(([127, 0, 0, 1], self.port)),
            Duration::from_millis(60),
        );
    }
}

fn build_snip_trigger(
    auto_ocr: bool,
    engine_kind: OcrEngineKind,
    models_dir: Option<&Path>,
    lang: Option<&str>,
) -> Result<SnipTrigger> {
    let cfg = crate::config::AppConfig::load();
    let (screenshot, desktop_rect) =
        capture_virtual_desktop_fast(CaptureBackend::Auto, cfg.capture_cursor)?;
    let preconverted_rgba = Some(screenshot.to_rgba());
    let ocr_engine: Arc<dyn OcrEngine> = Arc::new(LazyOcrEngine::new(
        engine_kind,
        models_dir.map(Path::to_path_buf),
        lang.map(str::to_string),
    ));
    let last_rect = cfg
        .last_snip_rect
        .map(|r| Rect::new(r[0], r[1], r[2], r[3]));
    Ok(SnipTrigger {
        screenshot,
        preconverted_rgba,
        desktop_rect,
        auto_ocr,
        ocr_engine: Some(ocr_engine),
        last_rect,
        default_watermark: cfg.default_watermark(),
        on_translate_text: Some(crate::make_translate_cb()),
        on_translate_stream: Some(crate::make_translate_stream_cb()),
    })
}

/// Runs the on-demand DX12/winit/egui snip overlay host process (`--snip-host`).
/// When `initial_snip` is provided, captures and freezes the desktop immediately before
/// creating the UI so the first frame presents instantaneously and pins hand off in-process.
pub(crate) fn run_snip_host_process(
    models_dir: Option<PathBuf>,
    lang: Option<String>,
    initial_snip: Option<(bool, OcrEngineKind)>,
) -> Result<()> {
    unsafe {
        let state = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: 0,
        };
        let _ = SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            &state as *const _ as *const c_void,
            std::mem::size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
        let _ = SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS);
    }

    let (tx, rx) = mpsc::channel::<HostSignal>();
    if let Some((auto_ocr, engine_kind)) = initial_snip {
        match build_snip_trigger(
            auto_ocr,
            engine_kind,
            models_dir.as_deref(),
            lang.as_deref(),
        ) {
            Ok(trig) => {
                let _ = tx.send(HostSignal::Trigger(trig));
            }
            Err(e) => {
                eprintln!("initial snip trigger capture failed: {e}");
            }
        }
    }
    let wake_ctx: Arc<Mutex<Option<EguiContext>>> = Arc::new(Mutex::new(None));
    let (guard, _listener_thread) = start_listener_with_lock(
        lock_file_path(),
        tx,
        Arc::clone(&wake_ctx),
        models_dir.clone(),
        lang.clone(),
    )?;

    let cb_models = models_dir.clone();
    let cb_lang = lang.clone();
    let pin_callbacks = make_pin_host_callbacks(models_dir.clone(), lang.clone(), false);
    let res = run_prewarmed_snip_host(
        rx,
        wake_ctx,
        pin_callbacks,
        Arc::new(move |action| {
            if let SnipAction::PinImage {
                image,
                screen_rect,
                ocr_result,
            } = action
            {
                // The resident host already created the in-process HostedPin viewport;
                // only archive to history and play optional sound without spawning a child `--pin`.
                let ocr_text = ocr_result
                    .as_ref()
                    .map(|r| r.text.clone())
                    .filter(|s| !s.is_empty());
                save_last_snip_rect(screen_rect);
                let _ =
                    HistoryStore::default_store().record_image(&image, "pin", ocr_text.as_deref());
                maybe_play_capture_sound();
                return;
            }
            let engine_kind = crate::config::AppConfig::load().ocr_engine_kind();
            if let Err(e) = handle_snip_action(
                action,
                None,
                engine_kind,
                cb_models.clone(),
                cb_lang.clone(),
                false,
            ) {
                eprintln!("prewarmed snip action failed: {e}");
            }
        }),
    );

    drop(guard);
    res
}

fn request_host_wakeup(wake_ctx: &Arc<Mutex<Option<EguiContext>>>) {
    if let Ok(guard) = wake_ctx.lock() {
        if let Some(ctx) = guard.as_ref() {
            ctx.request_repaint();
        }
    }
}

fn start_listener_with_lock(
    lock_path: PathBuf,
    tx: mpsc::Sender<HostSignal>,
    wake_ctx: Arc<Mutex<Option<EguiContext>>>,
    models_dir: Option<PathBuf>,
    lang: Option<String>,
) -> Result<(HostLockCleanup, thread::JoinHandle<()>)> {
    let listener = TcpListener::bind("127.0.0.1:0")?;
    let port = listener.local_addr()?.port();
    let token = generate_token();
    let info = SnipHostLock {
        port,
        token: token.clone(),
        pid: std::process::id(),
    };
    std::fs::write(&lock_path, serde_json::to_string(&info)?)?;

    let shutdown = Arc::new(AtomicBool::new(false));
    let shutdown_bg = Arc::clone(&shutdown);
    let guard = HostLockCleanup {
        path: lock_path,
        port,
        shutdown,
    };

    let handle = thread::spawn(move || {
        for mut stream in listener.incoming().flatten() {
            if shutdown_bg.load(Ordering::Acquire) {
                break;
            }
            let _ = stream.set_nodelay(true);
            let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
            let mut req_buf = Vec::new();
            if stream.read_to_end(&mut req_buf).is_err() {
                continue;
            }
            let req = String::from_utf8_lossy(&req_buf);
            let parts: Vec<&str> = req.trim().split('|').collect();
            let Some(&req_tok) = parts.first() else {
                continue;
            };
            if req_tok != token {
                let _ = stream.write_all(b"ERR unauthorized");
                continue;
            }
            let Some(&cmd) = parts.get(1) else {
                continue;
            };
            match cmd {
                "QUIT" => {
                    let _ = tx.send(HostSignal::Quit);
                    request_host_wakeup(&wake_ctx);
                    let _ = stream.write_all(b"OK");
                    break;
                }
                "SNIP" => {
                    let auto_ocr = parts.get(2).copied() == Some("1");
                    let engine_kind = parse_engine_str(parts.get(3).copied().unwrap_or("auto"));
                    let trig_res = build_snip_trigger(
                        auto_ocr,
                        engine_kind,
                        models_dir.as_deref(),
                        lang.as_deref(),
                    );
                    match trig_res {
                        Ok(trig) => {
                            if tx.send(HostSignal::Trigger(trig)).is_ok() {
                                request_host_wakeup(&wake_ctx);
                                let _ = stream.write_all(b"OK");
                            } else {
                                let _ = stream.write_all(b"ERR host closed");
                            }
                        }
                        Err(e) => {
                            let _ = stream.write_all(format!("ERR {e}").as_bytes());
                        }
                    }
                }
                "PIN" => {
                    // Format: PIN|<path_hex>|<x_or_empty>|<y_or_empty>|<auto_ocr_0_1>|<engine>|<group>|<note_hex>
                    let pin_res: Result<PinWindowOptions> = (|| {
                        let path_bytes = parts
                            .get(2)
                            .and_then(|s| hex_decode(s))
                            .ok_or_else(|| anyhow!("missing image path"))?;
                        let img_path = PathBuf::from(String::from_utf8(path_bytes)?);
                        let image = CapturedImage::from_file_or_raw(&img_path)?;
                        let _ = std::fs::remove_file(&img_path);

                        let px = parts.get(3).and_then(|s| s.parse::<i32>().ok());
                        let py = parts.get(4).and_then(|s| s.parse::<i32>().ok());
                        let initial_screen_pos = px.zip(py);
                        let auto_ocr = parts.get(5).copied() == Some("1");
                        let _engine_kind =
                            parse_engine_str(parts.get(6).copied().unwrap_or("auto"));
                        let initial_group = parts
                            .get(7)
                            .and_then(|s| s.parse::<u8>().ok())
                            .unwrap_or(1)
                            .clamp(1, 4);
                        let initial_note_text = parts
                            .get(8)
                            .filter(|s| !s.is_empty())
                            .and_then(|s| hex_decode(s))
                            .and_then(|b| String::from_utf8(b).ok());

                        let cb = make_pin_host_callbacks(models_dir.clone(), lang.clone(), false);
                        let cfg = crate::config::AppConfig::load();
                        Ok(PinWindowOptions {
                            image,
                            initial_screen_pos,
                            initial_ocr: None,
                            ocr_engine: cb.ocr_engine,
                            auto_ocr: auto_ocr || cb.auto_ocr,
                            on_copy_image: cb.on_copy_image,
                            on_copy_text: cb.on_copy_text,
                            on_save_image: cb.on_save_image,
                            on_save_as: cb.on_save_as,
                            on_translate_text: cb.on_translate_text,
                            on_translate_stream: cb.on_translate_stream,
                            ready_event_name: None,
                            initial_note_text,
                            initial_group,
                            default_watermark: cfg.default_watermark(),
                            on_render_note_image: cb.on_render_note_image,
                        })
                    })();
                    match pin_res {
                        Ok(opts) => {
                            if tx.send(HostSignal::SpawnPin(Box::new(opts))).is_ok() {
                                request_host_wakeup(&wake_ctx);
                                let _ = stream.write_all(b"OK");
                            } else {
                                let _ = stream.write_all(b"ERR host closed");
                            }
                        }
                        Err(e) => {
                            let _ = stream.write_all(format!("ERR {e}").as_bytes());
                        }
                    }
                }
                "TOGGLE_GROUP" => {
                    let group = parts.get(2).and_then(|s| s.parse::<u8>().ok()).unwrap_or(0);
                    if tx.send(HostSignal::TogglePinGroup(group)).is_ok() {
                        request_host_wakeup(&wake_ctx);
                        let _ = stream.write_all(b"OK");
                    } else {
                        let _ = stream.write_all(b"ERR host closed");
                    }
                }
                "RESTORE_PIN" => {
                    if tx.send(HostSignal::RestoreLastPin).is_ok() {
                        request_host_wakeup(&wake_ctx);
                        let _ = stream.write_all(b"OK");
                    } else {
                        let _ = stream.write_all(b"ERR host closed");
                    }
                }
                _ => {
                    let _ = stream.write_all(b"ERR unknown");
                }
            }
        }
    });

    Ok((guard, handle))
}

/// Attempts to trigger an already-warmed `--snip-host` process instantaneously.
/// Returns `true` if triggered successfully; `false` if unavailable so caller falls back to `spawn_snip_child`.
pub(crate) fn try_trigger_prewarmed_snip(auto_ocr: bool, engine: OcrEngineKind) -> bool {
    let payload = format!(
        "SNIP|{}|{}",
        if auto_ocr { "1" } else { "0" },
        engine_to_str(engine)
    );
    send_host_command(&lock_file_path(), &payload)
}

pub(crate) fn try_shutdown_prewarmed_host() {
    let _ = send_host_command(&lock_file_path(), "QUIT");
}

pub(crate) fn try_spawn_pin_via_host(
    img: &CapturedImage,
    pos: Option<(i32, i32)>,
    auto_ocr: bool,
    engine: OcrEngineKind,
    group: u8,
    note_text: Option<&str>,
) -> bool {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = std::env::temp_dir().join(format!(
        "flashpin_host_pin_{}_{}.bgra",
        std::process::id(),
        nanos
    ));
    if img.save_raw_bgra(&tmp_path).is_err() {
        return false;
    }
    let path_hex = hex_encode(tmp_path.to_string_lossy().as_bytes());
    let px = pos.map(|(x, _)| x.to_string()).unwrap_or_default();
    let py = pos.map(|(_, y)| y.to_string()).unwrap_or_default();
    let note_hex = note_text
        .map(|s| hex_encode(s.as_bytes()))
        .unwrap_or_default();
    let payload = format!(
        "PIN|{path_hex}|{px}|{py}|{}|{}|{}|{note_hex}",
        if auto_ocr { "1" } else { "0" },
        engine_to_str(engine),
        group.clamp(1, 4),
    );
    let ok = send_host_command(&lock_file_path(), &payload);
    if !ok {
        let _ = std::fs::remove_file(&tmp_path);
    }
    ok
}

pub(crate) fn try_toggle_pin_group_via_host(group: u8) -> bool {
    send_host_command(&lock_file_path(), &format!("TOGGLE_GROUP|{group}"))
}

pub(crate) fn try_restore_last_pin() -> bool {
    send_host_command(&lock_file_path(), "RESTORE_PIN")
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(s.len() / 2);
    for pair in s.as_bytes().as_chunks::<2>().0 {
        let hi = (pair[0] as char).to_digit(16)? as u8;
        let lo = (pair[1] as char).to_digit(16)? as u8;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn send_host_command(lock_path: &Path, command_suffix: &str) -> bool {
    let Ok(raw) = std::fs::read_to_string(lock_path) else {
        return false;
    };
    let Ok(info) = serde_json::from_str::<SnipHostLock>(&raw) else {
        return false;
    };
    let addr = SocketAddr::from(([127, 0, 0, 1], info.port));
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_millis(150)) else {
        return false;
    };
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

    let msg = format!("{}|{}", info.token, command_suffix);
    if stream.write_all(msg.as_bytes()).is_err() {
        return false;
    }
    let _ = stream.shutdown(std::net::Shutdown::Write);

    let mut resp = [0u8; 64];
    match stream.read(&mut resp) {
        Ok(n) if n >= 2 => &resp[..2] == b"OK",
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snip_host_protocol_quit_and_cleanup() {
        let lock_path = std::env::temp_dir().join(format!(
            "flashpin_snip_host_test_{}.json",
            std::process::id()
        ));
        let (tx, rx) = mpsc::channel();
        let wake_ctx = Arc::new(Mutex::new(None));
        let (guard, handle) =
            start_listener_with_lock(lock_path.clone(), tx, wake_ctx, None, None).unwrap();
        assert!(lock_path.is_file());

        assert!(send_host_command(&lock_path, "QUIT"));
        assert!(matches!(
            rx.recv_timeout(Duration::from_secs(2)),
            Ok(HostSignal::Quit)
        ));

        let _ = handle.join();
        drop(guard);
        assert!(!lock_path.exists());
    }
}
