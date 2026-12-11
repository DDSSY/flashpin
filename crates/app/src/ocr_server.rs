use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, Result};
use capture::CapturedImage;
use ocr::{OcrEngine, OcrError, OcrResult};
use serde::{Deserialize, Serialize};

use crate::{build_ocr_engine, OcrEngineKind};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ServerLockInfo {
    port: u16,
    token: String,
    engine: String,
    pid: u32,
}

fn lock_file_path() -> PathBuf {
    std::env::temp_dir().join("flashpin-ocr-server.json")
}

fn engine_to_byte(kind: OcrEngineKind) -> u8 {
    match kind {
        OcrEngineKind::Auto => 0,
        OcrEngineKind::Paddle => 1,
        OcrEngineKind::Windows => 2,
    }
}

fn engine_from_byte(b: u8) -> OcrEngineKind {
    match b {
        1 => OcrEngineKind::Paddle,
        2 => OcrEngineKind::Windows,
        _ => OcrEngineKind::Auto,
    }
}

fn engine_label(kind: OcrEngineKind) -> &'static str {
    match kind {
        OcrEngineKind::Auto => "auto",
        OcrEngineKind::Paddle => "paddle",
        OcrEngineKind::Windows => "windows",
    }
}

fn generate_token() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id() as u128;
    let mixed = nanos ^ (pid.wrapping_mul(0x9E37_79B9_7F4A_7C15));
    format!("{mixed:032x}")
}

/// Keeps a background loopback TCP server holding an already-initialized `OcrEngine`
/// so spawned `--snip` / `--pin` / `--ocr` processes get warm sub-second inference.
pub(crate) struct OcrServerGuard {
    port: u16,
    lock_path: PathBuf,
    shutdown: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl OcrServerGuard {
    pub fn start(
        default_engine: OcrEngineKind,
        models_dir: Option<PathBuf>,
        lang: Option<String>,
    ) -> Result<Self> {
        Self::start_with_lock(lock_file_path(), default_engine, models_dir, lang, None)
    }

    fn start_with_lock(
        lock_path: PathBuf,
        default_engine: OcrEngineKind,
        models_dir: Option<PathBuf>,
        lang: Option<String>,
        prewarmed_override: Option<Arc<dyn OcrEngine>>,
    ) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(false)?;

        let token = generate_token();
        let lock_info = ServerLockInfo {
            port,
            token: token.clone(),
            engine: engine_label(default_engine).to_string(),
            pid: std::process::id(),
        };
        std::fs::write(&lock_path, serde_json::to_string(&lock_info)?)?;

        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_bg = Arc::clone(&shutdown);
        let engine_cell: Arc<OnceLock<std::result::Result<Arc<dyn OcrEngine>, String>>> =
            Arc::new(OnceLock::new());
        if let Some(eng) = prewarmed_override {
            let _ = engine_cell.set(Ok(eng));
        } else {
            // Warm up default engine immediately on background thread so first user snip is fast.
            let warm_cell = Arc::clone(&engine_cell);
            let mdir = models_dir.clone();
            let l = lang.clone();
            thread::spawn(move || {
                let _ = warm_cell.get_or_init(|| {
                    build_ocr_engine(default_engine, l.as_deref(), mdir.as_deref())
                        .map(Arc::from)
                        .map_err(|e| e.to_string())
                });
            });
        }

        let handle = thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                if shutdown_bg.load(Ordering::Acquire) {
                    break;
                }
                let cell = Arc::clone(&engine_cell);
                let expected_tok = token.clone();
                let mdir = models_dir.clone();
                let l = lang.clone();
                handle_client(
                    stream,
                    &expected_tok,
                    default_engine,
                    &cell,
                    mdir.as_deref(),
                    l.as_deref(),
                );
            }
        });

        Ok(Self {
            port,
            lock_path,
            shutdown,
            handle: Some(handle),
        })
    }
}

impl Drop for OcrServerGuard {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        let _ = std::fs::remove_file(&self.lock_path);
        // Wake blocking `listener.accept()`.
        let _ = TcpStream::connect_timeout(
            &SocketAddr::from(([127, 0, 0, 1], self.port)),
            Duration::from_millis(80),
        );
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn handle_client(
    mut stream: TcpStream,
    expected_token: &str,
    default_engine: OcrEngineKind,
    engine_cell: &OnceLock<std::result::Result<Arc<dyn OcrEngine>, String>>,
    models_dir: Option<&Path>,
    lang: Option<&str>,
) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));

    let res: Result<OcrResult> = (|| {
        let tok_len = read_u32(&mut stream)? as usize;
        if tok_len > 256 {
            return Err(anyhow!("invalid token length"));
        }
        let mut tok_buf = vec![0u8; tok_len];
        stream.read_exact(&mut tok_buf)?;
        if tok_buf != expected_token.as_bytes() {
            return Err(anyhow!("unauthorized ocr request"));
        }

        let mut eng_byte = [0u8; 1];
        stream.read_exact(&mut eng_byte)?;
        let requested_kind = engine_from_byte(eng_byte[0]);

        let width = read_u32(&mut stream)?;
        let height = read_u32(&mut stream)?;
        let bgra_len = read_u32(&mut stream)? as usize;
        if bgra_len > 128 * 1024 * 1024 || bgra_len != (width as usize) * (height as usize) * 4 {
            return Err(anyhow!("invalid image payload dimensions"));
        }
        let mut bgra = vec![0u8; bgra_len];
        stream.read_exact(&mut bgra)?;

        let img = CapturedImage {
            width,
            height,
            bgra,
        };

        let reuse_prewarmed = requested_kind == default_engine
            || (default_engine == OcrEngineKind::Auto
                && requested_kind == OcrEngineKind::Paddle
                && engine_cell
                    .get()
                    .and_then(|r| r.as_ref().ok())
                    .is_some_and(|e| e.name() == "paddle-onnx-ocr"));

        if reuse_prewarmed {
            let eng = engine_cell
                .get_or_init(|| {
                    build_ocr_engine(default_engine, lang, models_dir)
                        .map(Arc::from)
                        .map_err(|e| e.to_string())
                })
                .as_ref()
                .map_err(|msg| anyhow!("{msg}"))?;
            Ok(eng.recognize(&img)?)
        } else {
            let eng = build_ocr_engine(requested_kind, lang, models_dir)?;
            Ok(eng.recognize(&img)?)
        }
    })();

    match res {
        Ok(ocr_res) => {
            if let Ok(json) = serde_json::to_vec(&ocr_res) {
                let _ = stream.write_all(&[1u8]);
                let _ = stream.write_all(&(json.len() as u32).to_le_bytes());
                let _ = stream.write_all(&json);
            }
        }
        Err(err) => {
            let msg = err.to_string();
            let _ = stream.write_all(&[0u8]);
            let _ = stream.write_all(&(msg.len() as u32).to_le_bytes());
            let _ = stream.write_all(msg.as_bytes());
        }
    }
}

/// Attempts to offload OCR recognition to a running Tray resident server.
/// Returns `None` if no server is active or reachable so caller falls back cleanly.
pub(crate) fn try_remote_ocr(
    image: &CapturedImage,
    engine_kind: OcrEngineKind,
) -> Option<ocr::Result<OcrResult>> {
    try_remote_ocr_from_lock(&lock_file_path(), image, engine_kind)
}

fn try_remote_ocr_from_lock(
    lock_path: &Path,
    image: &CapturedImage,
    engine_kind: OcrEngineKind,
) -> Option<ocr::Result<OcrResult>> {
    let raw = std::fs::read_to_string(lock_path).ok()?;
    let info: ServerLockInfo = serde_json::from_str(&raw).ok()?;

    let addr = SocketAddr::from(([127, 0, 0, 1], info.port));
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(150)).ok()?;
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));

    let tok_bytes = info.token.as_bytes();
    let mut header = Vec::with_capacity(17 + tok_bytes.len());
    header.extend_from_slice(&(tok_bytes.len() as u32).to_le_bytes());
    header.extend_from_slice(tok_bytes);
    header.push(engine_to_byte(engine_kind));
    header.extend_from_slice(&image.width.to_le_bytes());
    header.extend_from_slice(&image.height.to_le_bytes());
    header.extend_from_slice(&(image.bgra.len() as u32).to_le_bytes());
    stream.write_all(&header).ok()?;
    stream.write_all(&image.bgra).ok()?;

    let mut status = [0u8; 1];
    stream.read_exact(&mut status).ok()?;
    let payload_len = read_u32(&mut stream).ok()? as usize;
    if payload_len > 32 * 1024 * 1024 {
        return None;
    }
    let mut payload = vec![0u8; payload_len];
    stream.read_exact(&mut payload).ok()?;

    if status[0] == 1 {
        let parsed: OcrResult = serde_json::from_slice(&payload).ok()?;
        Some(Ok(parsed))
    } else {
        let msg = String::from_utf8_lossy(&payload).to_string();
        Some(Err(OcrError::Runtime(msg)))
    }
}

fn read_u32(r: &mut impl Read) -> Result<u32> {
    let mut buf = [0u8; 4];
    r.read_exact(&mut buf)?;
    Ok(u32::from_le_bytes(buf))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ocr::{OcrLine, OcrRect};

    struct MockEngine;
    impl OcrEngine for MockEngine {
        fn name(&self) -> &str {
            "mock-warm-ocr"
        }
        fn recognize(&self, image: &CapturedImage) -> ocr::Result<OcrResult> {
            Ok(OcrResult {
                engine: "mock-warm-ocr".into(),
                language: "zh-en".into(),
                angle_deg: None,
                text: format!("ok {}x{}", image.width, image.height),
                lines: vec![OcrLine {
                    text: "ok".into(),
                    rect: OcrRect {
                        x: 0.0,
                        y: 0.0,
                        width: 10.0,
                        height: 10.0,
                    },
                    words: Vec::new(),
                }],
            })
        }
    }

    #[test]
    fn resident_server_loopback_roundtrip_and_cleanup() {
        let lock_path =
            std::env::temp_dir().join(format!("flashpin_ocr_srv_test_{}.json", std::process::id()));
        let guard = OcrServerGuard::start_with_lock(
            lock_path.clone(),
            OcrEngineKind::Auto,
            None,
            None,
            Some(Arc::new(MockEngine)),
        )
        .unwrap();
        assert!(lock_path.is_file());

        let img = CapturedImage::new_filled(16, 12, [10, 20, 30, 255]).unwrap();
        let res = try_remote_ocr_from_lock(&lock_path, &img, OcrEngineKind::Auto)
            .expect("server should answer")
            .unwrap();
        assert_eq!(res.engine, "mock-warm-ocr");
        assert_eq!(res.text, "ok 16x12");

        drop(guard);
        assert!(!lock_path.exists());
    }
}
