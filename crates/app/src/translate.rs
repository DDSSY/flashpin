use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::mem::size_of;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};

use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use windows::core::{w, Error as WinError, PCWSTR, PWSTR};
use windows::Win32::Foundation::{GlobalFree, HGLOBAL};
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpGetIEProxyConfigForCurrentUser, WinHttpOpen,
    WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_NAMED_PROXY,
    WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_CURRENT_USER_IE_PROXY_CONFIG, WINHTTP_FLAG_SECURE,
    WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_OPTION_ENABLE_HTTP_PROTOCOL, WINHTTP_PROTOCOL_FLAG_HTTP2,
    WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};

use crate::config::AppConfig;

pub(crate) const BLOCK_TRANSLATE_PREFIX: &str = "__FLASHPIN_BLOCKS_V1__\n";
const MAX_TRANSLATE_CACHE_ENTRIES: usize = 2000;

struct WinHttpHandle(*mut c_void);

unsafe impl Send for WinHttpHandle {}
unsafe impl Sync for WinHttpHandle {}

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum ProxyMode {
    NoProxy,
    Named {
        proxy: String,
        bypass: Option<String>,
    },
    AutoProxy,
}

struct HttpPool {
    proxy_mode: Option<ProxyMode>,
    session: Option<Arc<WinHttpHandle>>,
    connects: HashMap<(String, u16), Arc<WinHttpHandle>>,
}

type TranslateCacheMap = HashMap<(String, String, String), String>;
type UnsupportedFastSet = HashSet<(String, String)>;

static HTTP_POOL: OnceLock<Mutex<HttpPool>> = OnceLock::new();
static TRANSLATE_CACHE: OnceLock<Mutex<TranslateCacheMap>> = OnceLock::new();
static CACHE_FLUSH_SCHEDULED: AtomicBool = AtomicBool::new(false);
static FAST_MODE_UNSUPPORTED: OnceLock<Mutex<UnsupportedFastSet>> = OnceLock::new();

unsafe fn pwstr_to_string_and_free(ptr: PWSTR) -> Option<String> {
    if ptr.0.is_null() {
        return None;
    }
    let out = ptr.to_string().ok().filter(|s| !s.trim().is_empty());
    let _ = GlobalFree(Some(HGLOBAL(ptr.0.cast())));
    out
}

fn resolve_winhttp_proxy_mode() -> ProxyMode {
    unsafe {
        let mut cfg = WINHTTP_CURRENT_USER_IE_PROXY_CONFIG::default();
        if WinHttpGetIEProxyConfigForCurrentUser(&mut cfg).is_err() {
            return ProxyMode::AutoProxy;
        }
        let auto_url = pwstr_to_string_and_free(cfg.lpszAutoConfigUrl);
        let proxy = pwstr_to_string_and_free(cfg.lpszProxy);
        let bypass = pwstr_to_string_and_free(cfg.lpszProxyBypass);

        if cfg.fAutoDetect.as_bool() || auto_url.is_some() {
            ProxyMode::AutoProxy
        } else if let Some(proxy) = proxy {
            ProxyMode::Named { proxy, bypass }
        } else {
            ProxyMode::NoProxy
        }
    }
}

fn get_or_create_connect(
    host: &str,
    port: u16,
) -> Result<(Arc<WinHttpHandle>, Arc<WinHttpHandle>)> {
    let mode = resolve_winhttp_proxy_mode();
    let pool_mutex = HTTP_POOL.get_or_init(|| {
        Mutex::new(HttpPool {
            proxy_mode: None,
            session: None,
            connects: HashMap::new(),
        })
    });

    let mut pool = pool_mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());

    if pool.proxy_mode.as_ref() != Some(&mode) || pool.session.is_none() {
        let raw_session = unsafe {
            match &mode {
                ProxyMode::NoProxy => WinHttpOpen(
                    w!("FlashPin/1.0"),
                    WINHTTP_ACCESS_TYPE_NO_PROXY,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    0,
                ),
                ProxyMode::AutoProxy => WinHttpOpen(
                    w!("FlashPin/1.0"),
                    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                    PCWSTR::null(),
                    PCWSTR::null(),
                    0,
                ),
                ProxyMode::Named { proxy, bypass } => {
                    let proxy_w: Vec<u16> =
                        proxy.encode_utf16().chain(std::iter::once(0)).collect();
                    let bypass_w: Option<Vec<u16>> = bypass
                        .as_ref()
                        .map(|b| b.encode_utf16().chain(std::iter::once(0)).collect());
                    WinHttpOpen(
                        w!("FlashPin/1.0"),
                        WINHTTP_ACCESS_TYPE_NAMED_PROXY,
                        PCWSTR::from_raw(proxy_w.as_ptr()),
                        bypass_w
                            .as_ref()
                            .map_or(PCWSTR::null(), |b| PCWSTR::from_raw(b.as_ptr())),
                        0,
                    )
                }
            }
        };
        if raw_session.is_null() {
            bail!("WinHttpOpen 失败");
        }
        unsafe {
            let _ = WinHttpSetTimeouts(raw_session, 5_000, 8_000, 15_000, 35_000);
            let http2_flag: u32 = WINHTTP_PROTOCOL_FLAG_HTTP2;
            let _ = WinHttpSetOption(
                Some(raw_session),
                WINHTTP_OPTION_ENABLE_HTTP_PROTOCOL,
                Some(&http2_flag.to_ne_bytes()),
            );
        }
        pool.session = Some(Arc::new(WinHttpHandle(raw_session)));
        pool.proxy_mode = Some(mode);
        pool.connects.clear();
    }

    let session = Arc::clone(pool.session.as_ref().expect("session initialized"));
    let key = (host.to_ascii_lowercase(), port);
    if let Some(conn) = pool.connects.get(&key) {
        return Ok((session, Arc::clone(conn)));
    }

    let host_w: Vec<u16> = host.encode_utf16().chain(std::iter::once(0)).collect();
    let raw_conn = unsafe { WinHttpConnect(session.0, PCWSTR::from_raw(host_w.as_ptr()), port, 0) };
    if raw_conn.is_null() {
        bail!("WinHttpConnect 连接 {host} 失败");
    }
    let conn = Arc::new(WinHttpHandle(raw_conn));
    if pool.connects.len() >= 16 {
        pool.connects.clear();
    }
    pool.connects.insert(key, Arc::clone(&conn));
    Ok((session, conn))
}

#[derive(Serialize, Deserialize)]
struct PersistedCacheEntry {
    m: String,
    l: String,
    s: String,
    t: String,
}

fn translate_cache_path() -> Option<PathBuf> {
    AppConfig::config_path()
        .parent()
        .map(|p| p.join("translate_cache.json"))
}

fn load_persisted_cache() -> TranslateCacheMap {
    let mut map = HashMap::new();
    let Some(path) = translate_cache_path() else {
        return map;
    };
    let Ok(raw) = std::fs::read_to_string(path) else {
        return map;
    };
    let Ok(entries) = serde_json::from_str::<Vec<PersistedCacheEntry>>(&raw) else {
        return map;
    };
    for e in entries.into_iter().take(MAX_TRANSLATE_CACHE_ENTRIES) {
        if !e.s.trim().is_empty() && !e.t.trim().is_empty() {
            map.insert(cache_key(&e.m, &e.l, &e.s), e.t);
        }
    }
    map
}

fn schedule_cache_flush() {
    if CACHE_FLUSH_SCHEDULED
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    std::thread::spawn(|| {
        std::thread::sleep(std::time::Duration::from_millis(450));
        CACHE_FLUSH_SCHEDULED.store(false, Ordering::Release);
        let Some(path) = translate_cache_path() else {
            return;
        };
        let snapshot: Vec<PersistedCacheEntry> = {
            let map = cache_mutex()
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            map.iter()
                .take(MAX_TRANSLATE_CACHE_ENTRIES)
                .map(|((m, l, s), t)| PersistedCacheEntry {
                    m: m.clone(),
                    l: l.clone(),
                    s: s.clone(),
                    t: t.clone(),
                })
                .collect()
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string(&snapshot) {
            let _ = std::fs::write(path, json);
        }
    });
}

fn cache_mutex() -> &'static Mutex<TranslateCacheMap> {
    TRANSLATE_CACHE.get_or_init(|| Mutex::new(load_persisted_cache()))
}

fn cache_key(model: &str, target_lang: &str, source: &str) -> (String, String, String) {
    (
        model.trim().to_string(),
        target_lang.trim().to_string(),
        source.trim().to_string(),
    )
}

fn cache_get(model: &str, target_lang: &str, source: &str) -> Option<String> {
    let map = cache_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    map.get(&cache_key(model, target_lang, source)).cloned()
}

fn cache_put(model: &str, target_lang: &str, source: &str, translated: &str) {
    let trimmed = translated.trim();
    if source.trim().is_empty() || trimmed.is_empty() {
        return;
    }
    let mut map = cache_mutex()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if map.len() >= MAX_TRANSLATE_CACHE_ENTRIES {
        map.clear();
    }
    map.insert(cache_key(model, target_lang, source), trimmed.to_string());
    drop(map);
    schedule_cache_flush();
}

pub(crate) fn thinking_disable_patch(model: &str) -> Option<(&'static str, Value)> {
    let lower = model.trim().to_ascii_lowercase();
    if lower.contains("qwen") {
        Some(("enable_thinking", Value::Bool(false)))
    } else if lower.contains("gemini")
        && (lower.contains("2.5") || lower.contains("3") || lower.contains("flash"))
    {
        Some(("reasoning_effort", Value::String("none".to_string())))
    } else {
        None
    }
}

fn is_fast_mode_supported(cfg: &AppConfig) -> bool {
    if !cfg.translate_fast_mode {
        return false;
    }
    let set = FAST_MODE_UNSUPPORTED
        .get_or_init(|| Mutex::new(HashSet::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    !set.contains(&(
        cfg.translate_api_url.trim().to_string(),
        cfg.translate_model.trim().to_string(),
    ))
}

fn mark_fast_mode_unsupported(cfg: &AppConfig) {
    let mut set = FAST_MODE_UNSUPPORTED
        .get_or_init(|| Mutex::new(HashSet::new()))
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    set.insert((
        cfg.translate_api_url.trim().to_string(),
        cfg.translate_model.trim().to_string(),
    ));
}

fn apply_fast_mode_patch(mut payload: Value, use_fast_patch: bool, model: &str) -> String {
    if use_fast_patch {
        if let (Some(obj), Some((k, v))) = (payload.as_object_mut(), thinking_disable_patch(model))
        {
            obj.insert(k.to_string(), v);
        }
    }
    payload.to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedUrl {
    https: bool,
    host: String,
    port: u16,
    path: String,
}

fn normalize_chat_completions_path(raw_path: &str) -> String {
    let trimmed = raw_path.trim_end_matches('/');
    if trimmed.is_empty() {
        return "/v1/chat/completions".to_string();
    }
    if trimmed.ends_with("/v1")
        || trimmed.ends_with("/v1beta/openai")
        || trimmed.ends_with("/compatible-mode/v1")
    {
        return format!("{trimmed}/chat/completions");
    }
    raw_path.to_string()
}

fn parse_http_url(raw: &str) -> Result<ParsedUrl> {
    let trimmed = raw.trim();
    let (https, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (false, r)
    } else {
        bail!("翻译接口 URL 必须以 http:// 或 https:// 开头");
    };

    let (authority, raw_path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/v1/chat/completions"),
    };
    if authority.is_empty() {
        bail!("翻译接口 URL 缺少主机名");
    }

    let (host, port) = if let Some((h, p)) = authority.rsplit_once(':') {
        let parsed_port: u16 = p.parse().context("翻译接口端口无效")?;
        (h.to_string(), parsed_port)
    } else {
        (authority.to_string(), if https { 443 } else { 80 })
    };

    Ok(ParsedUrl {
        https,
        host,
        port,
        path: normalize_chat_completions_path(raw_path),
    })
}

pub(crate) fn build_openai_translate_payload_value(
    model: &str,
    target_lang: &str,
    text: &str,
    stream: bool,
) -> Value {
    json!({
        "model": if model.trim().is_empty() { "gpt-4o-mini" } else { model.trim() },
        "temperature": 0.1,
        "stream": stream,
        "messages": [
            {
                "role": "system",
                "content": format!("Translate the OCR text into {target_lang}. Preserve natural line breaks. Output ONLY the translation.")
            },
            {
                "role": "user",
                "content": text
            }
        ]
    })
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn build_openai_translate_payload(model: &str, target_lang: &str, text: &str) -> String {
    build_openai_translate_payload_value(model, target_lang, text, false).to_string()
}

pub(crate) fn is_target_chinese(target_lang: &str) -> bool {
    let lower = target_lang.trim().to_ascii_lowercase();
    lower.starts_with("zh") || target_lang.contains('中') || target_lang.contains('汉')
}

pub(crate) fn is_target_english(target_lang: &str) -> bool {
    let lower = target_lang.trim().to_ascii_lowercase();
    lower.starts_with("en") || target_lang.contains('英') || lower.contains("english")
}

fn is_cjk_ideograph(ch: char) -> bool {
    matches!(
        ch as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF
    )
}

fn is_other_non_latin_script(ch: char) -> bool {
    let cp = ch as u32;
    (0x3040..=0x30FF).contains(&cp) // Kana
        || (0xAC00..=0xD7AF).contains(&cp) // Hangul
        || (0x0400..=0x04FF).contains(&cp) // Cyrillic
        || (0x0600..=0x06FF).contains(&cp) // Arabic
}

/// Returns `true` only when `text` contains meaningful translatable text not already in `target_lang`.
pub(crate) fn block_needs_translation_for_target(text: &str, target_lang: &str) -> bool {
    let t = text.trim();
    if t.is_empty() {
        return false;
    }

    let cjk_count = t.chars().filter(|&c| is_cjk_ideograph(c)).count();
    let other_script_count = t.chars().filter(|&c| is_other_non_latin_script(c)).count();
    let has_alpha = t
        .chars()
        .any(|c| c.is_alphabetic() || cjk_count > 0 || other_script_count > 0);
    if !has_alpha {
        return false;
    }

    // Skip single-character non-CJK glyphs/icons (e.g. "X", "A", "→") and pure dimensions like "1920x1080".
    if cjk_count == 0 && other_script_count == 0 {
        if t.chars().count() <= 1 {
            return false;
        }
        if t.chars().all(|c| {
            c.is_ascii_digit()
                || matches!(
                    c,
                    '.' | ',' | ':' | '-' | '/' | '×' | 'x' | 'X' | '%' | '+' | ' '
                )
        }) {
            return false;
        }
        // Skip timestamps / telemetry values like "141 ms" / "100px" / "2.4s".
        let ascii_alpha_len = t.chars().filter(|c| c.is_ascii_alphabetic()).count();
        let has_digit = t.chars().any(|c| c.is_ascii_digit());
        if has_digit && ascii_alpha_len <= 3 {
            return false;
        }
    }

    if is_target_chinese(target_lang) {
        if cjk_count > 0 && other_script_count == 0 {
            let mut max_ascii_word = 0usize;
            let mut ascii_word_count = 0usize;
            for w in t.split(|c: char| !c.is_ascii_alphabetic()) {
                if !w.is_empty() {
                    max_ascii_word = max_ascii_word.max(w.len());
                    if w.len() >= 2 {
                        ascii_word_count += 1;
                    }
                }
            }
            if max_ascii_word < 3 || cjk_count >= ascii_word_count {
                return false;
            }
        }
    } else if is_target_english(target_lang)
        && cjk_count == 0
        && other_script_count == 0
        && t.is_ascii()
    {
        return false;
    }

    true
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn build_openai_blocks_translate_payload(
    model: &str,
    target_lang: &str,
    blocks: &[String],
) -> String {
    let blocks_json = serde_json::to_string(blocks).unwrap_or_else(|_| "[]".to_string());
    let expected_len = blocks.len();
    let payload = json!({
        "model": if model.trim().is_empty() { "gpt-4o-mini" } else { model.trim() },
        "temperature": 0.2,
        "messages": [
            {
                "role": "system",
                "content": format!(
                    "You are a concise, accurate UI/document translator. The user will give you a JSON array of {expected_len} text blocks extracted from an image. Translate each block independently into {target_lang}. Output ONLY a valid JSON array of strings of the EXACT same length ({expected_len}), preserving 1-to-1 order without merging, splitting, adding markdown code fences, or adding any commentary."
                )
            },
            {
                "role": "user",
                "content": blocks_json
            }
        ]
    });
    payload.to_string()
}

pub(crate) fn build_openai_indexed_blocks_payload_value(
    model: &str,
    target_lang: &str,
    chunk: &[(usize, String)],
) -> Value {
    let mut map = serde_json::Map::with_capacity(chunk.len());
    for (idx, text) in chunk {
        map.insert(idx.to_string(), Value::String(text.clone()));
    }
    let blocks_json = Value::Object(map).to_string();
    json!({
        "model": if model.trim().is_empty() { "gpt-4o-mini" } else { model.trim() },
        "temperature": 0.1,
        "messages": [
            {
                "role": "system",
                "content": format!(
                    "Translate every JSON string value into {target_lang}. Output ONLY a valid JSON object with the exact same numeric keys and no markdown fences."
                )
            },
            {
                "role": "user",
                "content": blocks_json
            }
        ]
    })
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn build_openai_indexed_blocks_payload(
    model: &str,
    target_lang: &str,
    chunk: &[(usize, String)],
) -> String {
    build_openai_indexed_blocks_payload_value(model, target_lang, chunk).to_string()
}

pub(crate) fn extract_json_string_map(raw: &str) -> Option<HashMap<usize, String>> {
    let trimmed = raw.trim();
    let unfenced = if let Some(inner) = trimmed.strip_prefix("```") {
        let body = inner
            .strip_prefix("json")
            .or_else(|| inner.strip_prefix("JSON"))
            .unwrap_or(inner);
        body.trim().strip_suffix("```").unwrap_or(body).trim()
    } else {
        trimmed
    };

    let obj_slice = if unfenced.starts_with('{') && unfenced.ends_with('}') {
        unfenced
    } else {
        let start = unfenced.find('{')?;
        let end = unfenced.rfind('}')?;
        if end <= start {
            return None;
        }
        &unfenced[start..=end]
    };

    let map = serde_json::from_str::<serde_json::Map<String, Value>>(obj_slice).ok()?;
    let mut out = HashMap::with_capacity(map.len());
    for (k, v) in map {
        if let (Ok(idx), Some(s)) = (k.trim().parse::<usize>(), v.as_str()) {
            out.insert(idx, s.trim().to_string());
        }
    }
    (!out.is_empty()).then_some(out)
}

pub(crate) fn extract_json_string_array(raw: &str) -> Option<Vec<String>> {
    let trimmed = raw.trim();
    let unfenced = if let Some(inner) = trimmed.strip_prefix("```") {
        let body = inner
            .strip_prefix("json")
            .or_else(|| inner.strip_prefix("JSON"))
            .unwrap_or(inner);
        body.trim().strip_suffix("```").unwrap_or(body).trim()
    } else {
        trimmed
    };

    if let Ok(arr) = serde_json::from_str::<Vec<String>>(unfenced) {
        return Some(arr);
    }

    let start = unfenced.find('[')?;
    let end = unfenced.rfind(']')?;
    if end <= start {
        return None;
    }
    serde_json::from_str::<Vec<String>>(&unfenced[start..=end]).ok()
}

pub(crate) fn parse_openai_translate_response(raw_json: &str) -> Result<String> {
    let val: Value = serde_json::from_str(raw_json).with_context(|| {
        format!(
            "翻译返回 JSON 解析失败: {}",
            &raw_json[..raw_json.len().min(200)]
        )
    })?;

    if let Some(err_msg) = val
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(|m| m.as_str())
    {
        bail!("翻译接口返回错误: {err_msg}");
    }

    let content = val
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c0| c0.get("message"))
        .and_then(|m| m.get("content"))
        .and_then(|s| s.as_str())
        .ok_or_else(|| anyhow!("翻译响应缺少 choices[0].message.content"))?;

    Ok(content.trim().to_string())
}

fn format_winhttp_error(stage: &str, err: &WinError) -> anyhow::Error {
    let code = err.code().0 as u32;
    let hint = match code {
        0x8007_2EFD => "无法连接翻译服务器（请检查网络、代理设置或接口地址是否可达）",
        0x8007_2EE2 => "连接翻译服务器超时（请检查网络延迟或代理节点）",
        0x8007_2EE7 => "域名解析失败（请检查接口 URL 主机名或 DNS/代理）",
        0x8007_2F8F => "TLS/SSL 握手或证书验证失败",
        0x8007_2EFE => "与服务器连接意外中断",
        _ => "",
    };
    if hint.is_empty() {
        anyhow!("{stage} 失败: {err}")
    } else {
        anyhow!("{hint} ({stage}: 0x{code:08X})")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SseLineOutcome {
    Done,
    Delta(String),
    Ignore,
}

pub(crate) fn parse_sse_data_line(line: &str) -> SseLineOutcome {
    let trimmed = line.trim();
    let Some(raw) = trimmed.strip_prefix("data:") else {
        return SseLineOutcome::Ignore;
    };
    let payload = raw.trim();
    if payload.is_empty() {
        return SseLineOutcome::Ignore;
    }
    if payload == "[DONE]" {
        return SseLineOutcome::Done;
    }
    let Ok(val) = serde_json::from_str::<Value>(payload) else {
        return SseLineOutcome::Ignore;
    };
    if let Some(piece) = val
        .get("choices")
        .and_then(|c| c.get(0))
        .and_then(|c0| {
            c0.get("delta")
                .and_then(|d| d.get("content"))
                .or_else(|| c0.get("message").and_then(|m| m.get("content")))
        })
        .and_then(|s| s.as_str())
    {
        if !piece.is_empty() {
            return SseLineOutcome::Delta(piece.to_string());
        }
    }
    SseLineOutcome::Ignore
}

pub(crate) fn choose_block_chunk_size(total_uncached: usize) -> usize {
    if total_uncached <= 12 {
        3
    } else {
        6
    }
}

fn read_all_response_bytes(req: *mut c_void) -> Result<Vec<u8>> {
    let mut resp_bytes = Vec::new();
    unsafe {
        loop {
            let mut avail = 0u32;
            WinHttpQueryDataAvailable(req, &mut avail)
                .map_err(|e| format_winhttp_error("WinHttpQueryDataAvailable", &e))?;
            if avail == 0 {
                break;
            }
            let chunk_len = (avail as usize).min(65536);
            let mut chunk = vec![0u8; chunk_len];
            let mut read = 0u32;
            WinHttpReadData(
                req,
                chunk.as_mut_ptr() as *mut c_void,
                chunk_len as u32,
                &mut read,
            )
            .map_err(|e| format_winhttp_error("WinHttpReadData", &e))?;
            if read == 0 {
                break;
            }
            resp_bytes.extend_from_slice(&chunk[..read as usize]);
        }
    }
    Ok(resp_bytes)
}

#[derive(Debug)]
struct HttpStatusError {
    status: u32,
    err: anyhow::Error,
}

impl std::fmt::Display for HttpStatusError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.err)
    }
}

impl std::error::Error for HttpStatusError {}

fn is_bad_request_param_err(err: &anyhow::Error) -> bool {
    err.downcast_ref::<HttpStatusError>()
        .is_some_and(|e| e.status == 400 || e.status == 422)
}

fn format_http_error(status_code: u32, resp_bytes: &[u8]) -> anyhow::Error {
    let resp_str = String::from_utf8_lossy(resp_bytes);
    let inner = if let Ok(val) = serde_json::from_str::<Value>(&resp_str) {
        if let Some(msg) = val
            .get("error")
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
        {
            anyhow!("翻译接口 HTTP {status_code}: {msg}")
        } else {
            let preview: String = resp_str.chars().take(180).collect();
            anyhow!("翻译接口返回 HTTP {status_code}: {preview}")
        }
    } else {
        let preview: String = resp_str.chars().take(180).collect();
        anyhow!("翻译接口返回 HTTP {status_code}: {preview}")
    };
    anyhow::Error::new(HttpStatusError {
        status: status_code,
        err: inner,
    })
}

fn send_openai_request_with_fallback(
    cfg: &AppConfig,
    parsed: &ParsedUrl,
    payload: Value,
) -> Result<String> {
    let use_fast =
        is_fast_mode_supported(cfg) && thinking_disable_patch(&cfg.translate_model).is_some();
    let body_str = apply_fast_mode_patch(payload.clone(), use_fast, &cfg.translate_model);
    match send_openai_request(cfg, parsed, &body_str) {
        Ok(ok) => Ok(ok),
        Err(e) if use_fast && is_bad_request_param_err(&e) => {
            mark_fast_mode_unsupported(cfg);
            let fallback_body = payload.to_string();
            send_openai_request(cfg, parsed, &fallback_body)
        }
        Err(e) => Err(e),
    }
}

fn send_openai_request_stream_with_fallback(
    cfg: &AppConfig,
    parsed: &ParsedUrl,
    payload: Value,
    on_delta: &mut dyn FnMut(&str),
) -> Result<String> {
    let use_fast =
        is_fast_mode_supported(cfg) && thinking_disable_patch(&cfg.translate_model).is_some();
    let body_str = apply_fast_mode_patch(payload.clone(), use_fast, &cfg.translate_model);
    match send_openai_request_stream(cfg, parsed, &body_str, on_delta) {
        Ok(ok) => Ok(ok),
        Err(e) if use_fast && is_bad_request_param_err(&e) => {
            mark_fast_mode_unsupported(cfg);
            let fallback_body = payload.to_string();
            send_openai_request_stream(cfg, parsed, &fallback_body, on_delta)
        }
        Err(e) => Err(e),
    }
}

fn send_openai_request(cfg: &AppConfig, parsed: &ParsedUrl, body_str: &str) -> Result<String> {
    let (_session, connect) = get_or_create_connect(&parsed.host, parsed.port)?;
    let body_bytes = body_str.as_bytes();
    let path_w: Vec<u16> = parsed
        .path
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let headers_str = format!(
        "Content-Type: application/json\r\nAuthorization: Bearer {}\r\n",
        cfg.translate_api_key.trim()
    );
    let headers_w: Vec<u16> = headers_str.encode_utf16().collect();

    unsafe {
        let flags = if parsed.https {
            WINHTTP_FLAG_SECURE
        } else {
            WINHTTP_OPEN_REQUEST_FLAGS(0)
        };
        let req = WinHttpHandle(WinHttpOpenRequest(
            connect.0,
            w!("POST"),
            PCWSTR::from_raw(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        ));
        if req.0.is_null() {
            bail!("WinHttpOpenRequest 失败");
        }

        WinHttpSendRequest(
            req.0,
            Some(&headers_w),
            Some(body_bytes.as_ptr() as *const c_void),
            body_bytes.len() as u32,
            body_bytes.len() as u32,
            0,
        )
        .map_err(|e| format_winhttp_error("WinHttpSendRequest", &e))?;

        WinHttpReceiveResponse(req.0, std::ptr::null_mut())
            .map_err(|e| format_winhttp_error("WinHttpReceiveResponse", &e))?;

        let mut status_code: u32 = 0;
        let mut status_len = size_of::<u32>() as u32;
        let _ = WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status_code as *mut u32).cast::<c_void>()),
            &mut status_len,
            std::ptr::null_mut(),
        );

        let resp_bytes = read_all_response_bytes(req.0)?;
        if status_code >= 400 {
            return Err(format_http_error(status_code, &resp_bytes));
        }
        let resp_str = String::from_utf8_lossy(&resp_bytes);
        parse_openai_translate_response(&resp_str)
    }
}

fn send_openai_request_stream(
    cfg: &AppConfig,
    parsed: &ParsedUrl,
    body_str: &str,
    on_delta: &mut dyn FnMut(&str),
) -> Result<String> {
    let (_session, connect) = get_or_create_connect(&parsed.host, parsed.port)?;
    let body_bytes = body_str.as_bytes();
    let path_w: Vec<u16> = parsed
        .path
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let headers_str = format!(
        "Accept: text/event-stream, application/json\r\nContent-Type: application/json\r\nAuthorization: Bearer {}\r\n",
        cfg.translate_api_key.trim()
    );
    let headers_w: Vec<u16> = headers_str.encode_utf16().collect();

    unsafe {
        let flags = if parsed.https {
            WINHTTP_FLAG_SECURE
        } else {
            WINHTTP_OPEN_REQUEST_FLAGS(0)
        };
        let req = WinHttpHandle(WinHttpOpenRequest(
            connect.0,
            w!("POST"),
            PCWSTR::from_raw(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        ));
        if req.0.is_null() {
            bail!("WinHttpOpenRequest 失败");
        }

        WinHttpSendRequest(
            req.0,
            Some(&headers_w),
            Some(body_bytes.as_ptr() as *const c_void),
            body_bytes.len() as u32,
            body_bytes.len() as u32,
            0,
        )
        .map_err(|e| format_winhttp_error("WinHttpSendRequest", &e))?;

        WinHttpReceiveResponse(req.0, std::ptr::null_mut())
            .map_err(|e| format_winhttp_error("WinHttpReceiveResponse", &e))?;

        let mut status_code: u32 = 0;
        let mut status_len = size_of::<u32>() as u32;
        let _ = WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some((&mut status_code as *mut u32).cast::<c_void>()),
            &mut status_len,
            std::ptr::null_mut(),
        );

        if status_code >= 400 {
            let err_bytes = read_all_response_bytes(req.0)?;
            return Err(format_http_error(status_code, &err_bytes));
        }

        let mut raw_bytes = Vec::new();
        let mut line_bytes = Vec::new();
        let mut accumulated = String::new();
        let mut saw_sse = false;
        let mut done = false;

        while !done {
            let mut avail = 0u32;
            WinHttpQueryDataAvailable(req.0, &mut avail)
                .map_err(|e| format_winhttp_error("WinHttpQueryDataAvailable", &e))?;
            if avail == 0 {
                break;
            }
            let chunk_len = (avail as usize).min(4096);
            let mut chunk = vec![0u8; chunk_len];
            let mut read = 0u32;
            WinHttpReadData(
                req.0,
                chunk.as_mut_ptr() as *mut c_void,
                chunk_len as u32,
                &mut read,
            )
            .map_err(|e| format_winhttp_error("WinHttpReadData", &e))?;
            if read == 0 {
                break;
            }
            let slice = &chunk[..read as usize];
            raw_bytes.extend_from_slice(slice);
            line_bytes.extend_from_slice(slice);

            let mut consumed = 0usize;
            while let Some(rel_nl) = line_bytes[consumed..].iter().position(|&b| b == b'\n') {
                let end = consumed + rel_nl;
                let line = String::from_utf8_lossy(&line_bytes[consumed..end]);
                if line.trim_start().starts_with("data:") {
                    saw_sse = true;
                }
                match parse_sse_data_line(&line) {
                    SseLineOutcome::Done => {
                        done = true;
                        consumed = end + 1;
                        break;
                    }
                    SseLineOutcome::Delta(piece) => {
                        accumulated.push_str(&piece);
                        on_delta(&piece);
                    }
                    SseLineOutcome::Ignore => {}
                }
                consumed = end + 1;
            }
            if consumed > 0 {
                line_bytes.drain(..consumed);
            }
        }

        if !done && !line_bytes.is_empty() {
            let tail = String::from_utf8_lossy(&line_bytes);
            if tail.trim_start().starts_with("data:") {
                saw_sse = true;
            }
            if let SseLineOutcome::Delta(piece) = parse_sse_data_line(&tail) {
                accumulated.push_str(&piece);
                on_delta(&piece);
            }
        }

        if saw_sse {
            let trimmed = accumulated.trim();
            if !trimmed.is_empty() {
                return Ok(trimmed.to_string());
            }
        }

        let resp_str = String::from_utf8_lossy(&raw_bytes);
        let parsed_resp = parse_openai_translate_response(&resp_str)?;
        on_delta(&parsed_resp);
        Ok(parsed_resp)
    }
}

fn validate_and_prepare<'a>(cfg: &'a AppConfig, text: &str) -> Result<(ParsedUrl, &'a str)> {
    if text.trim().is_empty() {
        bail!("待翻译文本为空");
    }
    if cfg.translate_api_url.trim().is_empty() {
        bail!("尚未配置翻译接口 URL，请在「设置 -> OCR 与翻译」中填写");
    }
    if cfg.translate_api_key.trim().is_empty() {
        bail!("尚未配置翻译 API Key，请在「设置 -> OCR 与翻译」中填写");
    }

    let parsed = parse_http_url(&cfg.translate_api_url)?;
    let target_lang = if cfg.translate_target_lang.trim().is_empty() {
        "简体中文"
    } else {
        cfg.translate_target_lang.trim()
    };
    Ok((parsed, target_lang))
}

pub(crate) fn deduplicate_block_sources(
    uncached: Vec<(usize, String)>,
) -> (Vec<(usize, String)>, Vec<Vec<usize>>) {
    let mut unique_sources: Vec<(usize, String)> = Vec::new();
    let mut dup_targets: Vec<Vec<usize>> = Vec::new();
    let mut seen: HashMap<String, usize> = HashMap::new();

    for (orig_idx, text) in uncached {
        let key = text.trim().to_string();
        if let Some(&uid) = seen.get(&key) {
            dup_targets[uid].push(orig_idx);
        } else {
            let uid = unique_sources.len();
            seen.insert(key, uid);
            unique_sources.push((uid, text));
            dup_targets.push(vec![orig_idx]);
        }
    }
    (unique_sources, dup_targets)
}

fn translate_blocks_progressive(
    cfg: &AppConfig,
    parsed: &ParsedUrl,
    target_lang: &str,
    blocks_raw: &str,
    on_patch: &mut dyn FnMut(&str),
) -> Result<String> {
    let blocks: Vec<String> = serde_json::from_str(blocks_raw).context("无效的批量翻译块格式")?;
    if blocks.is_empty() {
        return Ok("[]".to_string());
    }

    let mut results = vec![String::new(); blocks.len()];
    let mut cached_map = serde_json::Map::new();
    let mut uncached = Vec::new();

    for (idx, blk) in blocks.into_iter().enumerate() {
        if !block_needs_translation_for_target(&blk, target_lang) {
            continue;
        }
        if let Some(hit) = cache_get(&cfg.translate_model, target_lang, &blk) {
            results[idx] = hit.clone();
            cached_map.insert(idx.to_string(), Value::String(hit));
        } else {
            uncached.push((idx, blk));
        }
    }

    if !cached_map.is_empty() {
        let patch_json = Value::Object(cached_map).to_string();
        on_patch(&patch_json);
    }

    if uncached.is_empty() {
        return Ok(serde_json::to_string(&results)?);
    }

    let (unique_sources, dup_targets) = deduplicate_block_sources(uncached);
    let chunk_size = choose_block_chunk_size(unique_sources.len());
    let chunks: Vec<&[(usize, String)]> = unique_sources.chunks(chunk_size).collect();
    let total_chunks = chunks.len();
    let worker_count = total_chunks.min(6);
    let next_idx = AtomicUsize::new(0);
    let (tx, rx) = mpsc::channel::<Result<Vec<(usize, String, String)>>>();

    let mut first_err: Option<anyhow::Error> = None;
    let mut any_ok = results.iter().any(|s| !s.is_empty());

    std::thread::scope(|s| {
        for _ in 0..worker_count {
            let tx = tx.clone();
            let next_ref = &next_idx;
            let chunks_ref = &chunks;
            s.spawn(move || loop {
                let ci = next_ref.fetch_add(1, Ordering::AcqRel);
                if ci >= chunks_ref.len() {
                    break;
                }
                let chunk = chunks_ref[ci];
                let payload = build_openai_indexed_blocks_payload_value(
                    &cfg.translate_model,
                    target_lang,
                    chunk,
                );
                let outcome =
                    send_openai_request_with_fallback(cfg, parsed, payload).map(|reply| {
                        let mut mapped = Vec::new();
                        if let Some(map) = extract_json_string_map(&reply) {
                            for (uid, src) in chunk {
                                if let Some(val) = map.get(uid) {
                                    mapped.push((*uid, src.clone(), val.clone()));
                                }
                            }
                        } else if let Some(arr) = extract_json_string_array(&reply) {
                            if arr.len() == chunk.len() {
                                for ((uid, src), val) in chunk.iter().zip(arr) {
                                    mapped.push((*uid, src.clone(), val));
                                }
                            }
                        }
                        mapped
                    });
                let _ = tx.send(outcome);
            });
        }
        drop(tx);

        for _ in 0..total_chunks {
            let Ok(outcome) = rx.recv() else {
                break;
            };
            match outcome {
                Ok(pairs) => {
                    any_ok = true;
                    let mut patch = serde_json::Map::new();
                    for (uid, src, tr) in pairs {
                        cache_put(&cfg.translate_model, target_lang, &src, &tr);
                        if let Some(targets) = dup_targets.get(uid) {
                            for &orig_idx in targets {
                                if orig_idx < results.len() {
                                    results[orig_idx] = tr.clone();
                                }
                                patch.insert(orig_idx.to_string(), Value::String(tr.clone()));
                            }
                        }
                    }
                    if !patch.is_empty() {
                        let patch_json = Value::Object(patch).to_string();
                        on_patch(&patch_json);
                    }
                }
                Err(e) => {
                    if first_err.is_none() {
                        first_err = Some(e);
                    }
                }
            }
        }
    });

    if !any_ok {
        if let Some(err) = first_err {
            return Err(err);
        }
    }
    Ok(serde_json::to_string(&results)?)
}

/// Streams OCR translation tokens (or progressive block JSON patches for `__PIXPIN_BLOCKS_V1__`).
pub(crate) fn translate_text_stream(
    cfg: &AppConfig,
    text: &str,
    on_delta: &mut dyn FnMut(&str),
) -> Result<String> {
    let (parsed, target_lang) = validate_and_prepare(cfg, text)?;

    if let Some(blocks_raw) = text.strip_prefix(BLOCK_TRANSLATE_PREFIX) {
        return translate_blocks_progressive(cfg, &parsed, target_lang, blocks_raw, on_delta);
    }

    if let Some(hit) = cache_get(&cfg.translate_model, target_lang, text) {
        on_delta(&hit);
        return Ok(hit);
    }

    let payload =
        build_openai_translate_payload_value(&cfg.translate_model, target_lang, text, true);
    let out = send_openai_request_stream_with_fallback(cfg, &parsed, payload, on_delta)?;
    cache_put(&cfg.translate_model, target_lang, text, &out);
    Ok(out)
}

/// Translates OCR text via the configured OpenAI-compatible HTTP/HTTPS endpoint using WinHTTP.
pub(crate) fn translate_text(cfg: &AppConfig, text: &str) -> Result<String> {
    let (parsed, target_lang) = validate_and_prepare(cfg, text)?;

    if let Some(blocks_raw) = text.strip_prefix(BLOCK_TRANSLATE_PREFIX) {
        return translate_blocks_progressive(cfg, &parsed, target_lang, blocks_raw, &mut |_| {});
    }

    if let Some(hit) = cache_get(&cfg.translate_model, target_lang, text) {
        return Ok(hit);
    }

    let payload =
        build_openai_translate_payload_value(&cfg.translate_model, target_lang, text, false);
    let out = send_openai_request_with_fallback(cfg, &parsed, payload)?;
    cache_put(&cfg.translate_model, target_lang, text, &out);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_openai_translate_payload_and_normalizes_v1_urls() {
        let bare = parse_http_url("https://api.example.com").unwrap();
        assert_eq!(bare.path, "/v1/chat/completions");

        let with_v1 = parse_http_url("https://api.example.com/v1").unwrap();
        assert_eq!(with_v1.path, "/v1/chat/completions");

        let dashscope =
            parse_http_url("https://dashscope.aliyuncs.com/compatible-mode/v1/").unwrap();
        assert_eq!(dashscope.path, "/compatible-mode/v1/chat/completions");

        let explicit = parse_http_url("https://api.example.com/v1/chat/completions").unwrap();
        assert!(explicit.https);
        assert_eq!(explicit.host, "api.example.com");
        assert_eq!(explicit.port, 443);
        assert_eq!(explicit.path, "/v1/chat/completions");

        let json_str = build_openai_translate_payload("gpt-4o-mini", "简体中文", "Hello World");
        let v: Value = serde_json::from_str(&json_str).unwrap();
        assert_eq!(v["model"], "gpt-4o-mini");
        assert_eq!(v["messages"][1]["content"], "Hello World");
        assert!(v["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("简体中文"));
    }

    #[test]
    fn builds_and_extracts_structured_block_translations() {
        let blocks = vec!["First title".to_string(), "Second paragraph".to_string()];
        let payload = build_openai_blocks_translate_payload("gpt-4o-mini", "简体中文", &blocks);
        let v: Value = serde_json::from_str(&payload).unwrap();
        assert_eq!(
            v["messages"][1]["content"],
            r#"["First title","Second paragraph"]"#
        );

        let fenced = "```json\n[\"第一个标题\", \"第二段话\"]\n```";
        assert_eq!(
            extract_json_string_array(fenced).unwrap(),
            vec!["第一个标题", "第二段话"]
        );

        let with_note = "Here is the array:\n[\"标题\", \"正文\"]\nDone.";
        assert_eq!(
            extract_json_string_array(with_note).unwrap(),
            vec!["标题", "正文"]
        );
    }

    #[test]
    fn parses_openai_translate_response() {
        let ok_raw = r#"{
            "id": "chatcmpl-123",
            "choices": [{
                "index": 0,
                "message": { "role": "assistant", "content": "  你好，世界  " }
            }]
        }"#;
        assert_eq!(
            parse_openai_translate_response(ok_raw).unwrap(),
            "你好，世界"
        );

        let err_raw = r#"{"error":{"message":"invalid api key"}}"#;
        assert!(parse_openai_translate_response(err_raw).is_err());
    }

    #[test]
    fn filters_noise_and_same_language_blocks_for_target() {
        assert!(!block_needs_translation_for_target("X", "简体中文"));
        assert!(!block_needs_translation_for_target("+", "简体中文"));
        assert!(!block_needs_translation_for_target("←", "简体中文"));
        assert!(!block_needs_translation_for_target("1920x1080", "简体中文"));
        assert!(!block_needs_translation_for_target("141 ms", "简体中文"));
        assert!(!block_needs_translation_for_target("新建对话", "简体中文"));
        assert!(!block_needs_translation_for_target(
            "3. OCR与翻译弹窗支持平滑拖动（overlay.rs）",
            "简体中文"
        ));

        assert!(block_needs_translation_for_target("Overview", "简体中文"));
        assert!(block_needs_translation_for_target(
            "We build security into our services",
            "简体中文"
        ));
        assert!(block_needs_translation_for_target(
            "3. OCR translation",
            "简体中文"
        ));
    }

    #[test]
    fn builds_and_extracts_indexed_block_map() {
        let chunk = vec![
            (0usize, "Overview".to_string()),
            (5usize, "Save".to_string()),
        ];
        let payload = build_openai_indexed_blocks_payload("gpt-4o-mini", "简体中文", &chunk);
        let v: Value = serde_json::from_str(&payload).unwrap();
        let body: Value =
            serde_json::from_str(v["messages"][1]["content"].as_str().unwrap()).unwrap();
        assert_eq!(body["0"], "Overview");
        assert_eq!(body["5"], "Save");

        let fenced = "```json\n{\"0\": \"概览\", \"5\": \"保存\"}\n```";
        let map = extract_json_string_map(fenced).unwrap();
        assert_eq!(map.get(&0).map(String::as_str), Some("概览"));
        assert_eq!(map.get(&5).map(String::as_str), Some("保存"));
    }

    #[test]
    fn parses_sse_delta_and_done_lines() {
        assert_eq!(
            parse_sse_data_line(r#"data: {"choices":[{"delta":{"content":"你好"}}]}"#),
            SseLineOutcome::Delta("你好".to_string())
        );
        assert_eq!(parse_sse_data_line("data: [DONE]"), SseLineOutcome::Done);
        assert_eq!(parse_sse_data_line(": keepalive"), SseLineOutcome::Ignore);
        assert_eq!(
            parse_sse_data_line(r#"data: {"choices":[{"delta":{}}]}"#),
            SseLineOutcome::Ignore
        );
    }

    #[test]
    fn chooses_dynamic_chunk_sizes_and_caches_translations() {
        assert_eq!(choose_block_chunk_size(2), 3);
        assert_eq!(choose_block_chunk_size(8), 3);
        assert_eq!(choose_block_chunk_size(20), 6);

        cache_put("test-model-unit", "简体中文", "Save changes", "保存更改");
        assert_eq!(
            cache_get("test-model-unit", "简体中文", "  Save changes  ").as_deref(),
            Some("保存更改")
        );
        assert!(cache_get("test-model-unit", "English", "Save changes").is_none());
    }

    #[test]
    fn deduplicates_identical_blocks_and_detects_thinking_disable_models() {
        let (unique, dup_targets) = deduplicate_block_sources(vec![
            (0, "Save".to_string()),
            (2, "Cancel".to_string()),
            (5, "  Save ".to_string()),
        ]);
        assert_eq!(unique.len(), 2);
        assert_eq!(unique[0], (0, "Save".to_string()));
        assert_eq!(dup_targets[0], vec![0, 5]);
        assert_eq!(dup_targets[1], vec![2]);

        assert_eq!(
            thinking_disable_patch("qwen3-8b-instruct"),
            Some(("enable_thinking", Value::Bool(false)))
        );
        assert_eq!(
            thinking_disable_patch("gemini-2.5-flash"),
            Some(("reasoning_effort", Value::String("none".to_string())))
        );
        assert!(thinking_disable_patch("gpt-4o-mini").is_none());
    }
}
