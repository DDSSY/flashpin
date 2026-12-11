use std::ffi::c_void;
use std::io::Read;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use flate2::read::DeflateDecoder;
use serde::{Deserialize, Serialize};
use windows::core::{w, Error as WinError, PCWSTR, PWSTR};
use windows::Win32::Foundation::{GlobalFree, HGLOBAL};
use windows::Win32::Networking::WinHttp::{
    WinHttpCloseHandle, WinHttpConnect, WinHttpGetIEProxyConfigForCurrentUser, WinHttpOpen,
    WinHttpOpenRequest, WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData,
    WinHttpReceiveResponse, WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_NAMED_PROXY,
    WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_CURRENT_USER_IE_PROXY_CONFIG, WINHTTP_FLAG_SECURE,
    WINHTTP_OPEN_REQUEST_FLAGS, WINHTTP_OPTION_REDIRECT_POLICY,
    WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, WM_CLOSE};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const MAX_MANIFEST_BYTES: usize = 1024 * 1024;
const MAX_UPDATE_ARCHIVE_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct UpdateManifest {
    pub version: String,
    #[serde(default)]
    pub pub_date: String,
    #[serde(default)]
    pub notes: String,
    pub app_zip_url: String,
    #[serde(default)]
    pub app_zip_sha256: String,
    #[serde(default)]
    pub mirror_app_zip_url: String,
    #[serde(default)]
    pub setup_url: String,
    #[serde(default)]
    pub models_version: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum UpdateCheckOutcome {
    UpToDate { current: String, latest: String },
    Available(UpdateManifest),
}

struct WinHttpHandle(*mut c_void);

impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

unsafe fn pwstr_to_string_and_free(ptr: PWSTR) -> Option<String> {
    if ptr.0.is_null() {
        return None;
    }
    let out = ptr.to_string().ok().filter(|s| !s.trim().is_empty());
    let _ = GlobalFree(Some(HGLOBAL(ptr.0.cast())));
    out
}

fn open_winhttp_session() -> Result<WinHttpHandle> {
    unsafe {
        let mut ie_cfg = WINHTTP_CURRENT_USER_IE_PROXY_CONFIG::default();
        let mut auto_detect = true;
        let mut proxy_str = None;
        let mut bypass_str = None;
        if WinHttpGetIEProxyConfigForCurrentUser(&mut ie_cfg).is_ok() {
            let auto_url = pwstr_to_string_and_free(ie_cfg.lpszAutoConfigUrl);
            proxy_str = pwstr_to_string_and_free(ie_cfg.lpszProxy);
            bypass_str = pwstr_to_string_and_free(ie_cfg.lpszProxyBypass);
            auto_detect = ie_cfg.fAutoDetect.as_bool() || auto_url.is_some();
        }

        let ua = concat!("FlashPin/", env!("CARGO_PKG_VERSION"));
        let ua_w: Vec<u16> = ua.encode_utf16().chain(std::iter::once(0)).collect();
        let raw = if auto_detect {
            WinHttpOpen(
                PCWSTR::from_raw(ua_w.as_ptr()),
                WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        } else if let Some(proxy) = proxy_str {
            let proxy_w: Vec<u16> = proxy.encode_utf16().chain(std::iter::once(0)).collect();
            let bypass_w = bypass_str.as_ref().map(|b| {
                b.encode_utf16()
                    .chain(std::iter::once(0))
                    .collect::<Vec<u16>>()
            });
            WinHttpOpen(
                PCWSTR::from_raw(ua_w.as_ptr()),
                WINHTTP_ACCESS_TYPE_NAMED_PROXY,
                PCWSTR::from_raw(proxy_w.as_ptr()),
                bypass_w
                    .as_ref()
                    .map_or(PCWSTR::null(), |b| PCWSTR::from_raw(b.as_ptr())),
                0,
            )
        } else {
            WinHttpOpen(
                PCWSTR::from_raw(ua_w.as_ptr()),
                WINHTTP_ACCESS_TYPE_NO_PROXY,
                PCWSTR::null(),
                PCWSTR::null(),
                0,
            )
        };
        if raw.is_null() {
            bail!("WinHttpOpen 失败: {}", WinError::from_thread());
        }
        let handle = WinHttpHandle(raw);
        let _ = WinHttpSetTimeouts(handle.0, 6_000, 10_000, 15_000, 60_000);
        let policy = WINHTTP_OPTION_REDIRECT_POLICY_ALWAYS;
        let _ = WinHttpSetOption(
            Some(handle.0),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&policy.to_ne_bytes()),
        );
        Ok(handle)
    }
}

struct ParsedUrl {
    https: bool,
    host: String,
    port: u16,
    path_and_query: String,
}

fn parse_http_url(raw_url: &str) -> Result<ParsedUrl> {
    let url = raw_url.trim();
    let (https, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        bail!("更新地址必须以 https://、http:// 或 file:// 开头");
    };

    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() {
        bail!("更新地址缺少主机名");
    }

    let (host, port) = if let Some(bracket_end) = authority.find(']') {
        let host = &authority[1..bracket_end];
        let port = authority[bracket_end + 1..]
            .strip_prefix(':')
            .map(|p| p.parse::<u16>())
            .transpose()
            .context("无效端口号")?
            .unwrap_or(if https { 443 } else { 80 });
        (host.to_string(), port)
    } else if let Some((h, p)) = authority.rsplit_once(':') {
        let port = p.parse::<u16>().context("无效端口号")?;
        (h.to_string(), port)
    } else {
        (authority.to_string(), if https { 443 } else { 80 })
    };

    Ok(ParsedUrl {
        https,
        host,
        port,
        path_and_query: path_and_query.to_string(),
    })
}

fn fetch_bytes(url: &str, max_bytes: usize) -> Result<Vec<u8>> {
    let trimmed = url.trim();
    if let Some(local_raw) = trimmed.strip_prefix("file://") {
        let normalized = local_raw
            .strip_prefix('/')
            .filter(|s| s.as_bytes().get(1) == Some(&b':'))
            .unwrap_or(local_raw)
            .replace('/', "\\");
        let meta = std::fs::metadata(&normalized)
            .with_context(|| format!("读取本地更新文件失败: {normalized}"))?;
        if meta.len() as usize > max_bytes {
            bail!("更新文件体积超过限制 ({} bytes)", meta.len());
        }
        return std::fs::read(&normalized)
            .with_context(|| format!("读取本地更新文件失败: {normalized}"));
    }

    let parsed = parse_http_url(trimmed)?;
    let session = open_winhttp_session()?;
    let host_w: Vec<u16> = parsed
        .host
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let conn =
        unsafe { WinHttpConnect(session.0, PCWSTR::from_raw(host_w.as_ptr()), parsed.port, 0) };
    if conn.is_null() {
        bail!("连接更新服务器 {} 失败", parsed.host);
    }
    let conn = WinHttpHandle(conn);

    let path_w: Vec<u16> = parsed
        .path_and_query
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let flags = if parsed.https {
        WINHTTP_FLAG_SECURE
    } else {
        WINHTTP_OPEN_REQUEST_FLAGS(0)
    };
    let req = unsafe {
        WinHttpOpenRequest(
            conn.0,
            w!("GET"),
            PCWSTR::from_raw(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        )
    };
    if req.is_null() {
        bail!("创建更新请求失败");
    }
    let req = WinHttpHandle(req);

    unsafe {
        WinHttpSendRequest(req.0, None, None, 0, 0, 0)
            .map_err(|e| anyhow!("发送更新请求失败: {e}"))?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut())
            .map_err(|e| anyhow!("接收更新响应失败: {e}"))?;

        let mut status_code: u32 = 0;
        let mut status_len: u32 = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status_code as *mut u32 as *mut c_void),
            &mut status_len,
            std::ptr::null_mut(),
        )
        .map_err(|e| anyhow!("读取 HTTP 状态码失败: {e}"))?;

        if !(200..300).contains(&status_code) {
            bail!("更新服务器返回 HTTP {status_code}");
        }

        let mut out = Vec::new();
        loop {
            let mut avail: u32 = 0;
            WinHttpQueryDataAvailable(req.0, &mut avail)
                .map_err(|e| anyhow!("查询响应长度失败: {e}"))?;
            if avail == 0 {
                break;
            }
            if out.len().saturating_add(avail as usize) > max_bytes {
                bail!("更新包体大小超出安全限制");
            }
            let chunk_len = avail.min(65_536) as usize;
            let mut buf = vec![0u8; chunk_len];
            let mut read: u32 = 0;
            WinHttpReadData(req.0, buf.as_mut_ptr().cast(), chunk_len as u32, &mut read)
                .map_err(|e| anyhow!("读取更新数据失败: {e}"))?;
            if read == 0 {
                break;
            }
            out.extend_from_slice(&buf[..read as usize]);
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedSemver {
    major: u64,
    minor: u64,
    patch: u64,
    pre: Vec<String>,
}

fn parse_semver(raw: &str) -> Result<ParsedSemver> {
    let trimmed = raw.trim().trim_start_matches(['v', 'V']);
    let core_and_pre = trimmed.split('+').next().unwrap_or(trimmed);
    let (core, pre_str) = match core_and_pre.split_once('-') {
        Some((c, p)) => (c, Some(p)),
        None => (core_and_pre, None),
    };
    let mut nums = core.split('.');
    let major = nums
        .next()
        .and_then(|s| s.parse::<u64>().ok())
        .ok_or_else(|| anyhow!("无效版本号: {raw}"))?;
    let minor = nums
        .next()
        .map(|s| s.parse::<u64>())
        .transpose()
        .map_err(|_| anyhow!("无效版本号: {raw}"))?
        .unwrap_or(0);
    let patch = nums
        .next()
        .map(|s| s.parse::<u64>())
        .transpose()
        .map_err(|_| anyhow!("无效版本号: {raw}"))?
        .unwrap_or(0);
    let pre = pre_str
        .map(|p| {
            p.split('.')
                .filter(|seg| !seg.is_empty())
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default();
    Ok(ParsedSemver {
        major,
        minor,
        patch,
        pre,
    })
}

pub(crate) fn is_newer_version(remote: &str, current: &str) -> bool {
    let (Ok(r), Ok(c)) = (parse_semver(remote), parse_semver(current)) else {
        return false;
    };
    match (r.major, r.minor, r.patch).cmp(&(c.major, c.minor, c.patch)) {
        std::cmp::Ordering::Greater => true,
        std::cmp::Ordering::Less => false,
        std::cmp::Ordering::Equal => match (c.pre.is_empty(), r.pre.is_empty()) {
            // Stable release > pre-release on the same major.minor.patch.
            (false, true) => true,
            (true, false) | (true, true) => false,
            (false, false) => r.pre > c.pre,
        },
    }
}

fn push_unique_url(urls: &mut Vec<String>, candidate: String) {
    let trimmed = candidate.trim();
    if !trimmed.is_empty() && !urls.iter().any(|u| u == trimmed) {
        urls.push(trimmed.to_string());
    }
}

/// Expands a direct URL plus an optional explicit mirror into an ordered fallback list,
/// adding China GitHub proxy mirrors automatically for `github.com` release URLs.
pub(crate) fn expand_github_mirror_urls(
    primary: &str,
    explicit_mirror: Option<&str>,
) -> Vec<String> {
    let mut urls = Vec::new();
    let trimmed = primary.trim();
    if !trimmed.is_empty() {
        push_unique_url(&mut urls, trimmed.to_string());
    }
    if let Some(mirror) = explicit_mirror {
        push_unique_url(&mut urls, mirror.to_string());
    }
    if trimmed.starts_with("https://github.com/")
        || trimmed.starts_with("https://raw.githubusercontent.com/")
    {
        push_unique_url(&mut urls, format!("https://ghfast.top/{trimmed}"));
        push_unique_url(&mut urls, format!("https://gh-proxy.org/{trimmed}"));
    }
    urls
}

pub(crate) fn check_for_update(manifest_url: &str) -> Result<UpdateCheckOutcome> {
    let url = manifest_url.trim();
    if url.is_empty() {
        bail!("请先填写更新清单地址 (latest.json)");
    }
    let candidates = expand_github_mirror_urls(url, None);
    let mut last_err = None;
    let mut parsed_manifest: Option<UpdateManifest> = None;
    for candidate in &candidates {
        match fetch_bytes(candidate, MAX_MANIFEST_BYTES).and_then(|bytes| {
            serde_json::from_slice::<UpdateManifest>(&bytes)
                .context("解析更新清单 latest.json 失败")
        }) {
            Ok(m) => {
                parsed_manifest = Some(m);
                break;
            }
            Err(e) => last_err = Some(e),
        }
    }
    let manifest = parsed_manifest
        .ok_or_else(|| last_err.unwrap_or_else(|| anyhow!("获取更新清单 latest.json 失败")))?;
    let current = env!("CARGO_PKG_VERSION").to_string();
    if is_newer_version(&manifest.version, &current) {
        Ok(UpdateCheckOutcome::Available(manifest))
    } else {
        Ok(UpdateCheckOutcome::UpToDate {
            current,
            latest: manifest.version,
        })
    }
}

/// Pure-Rust SHA-256 digest returned as lowercase hex.
pub(crate) fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity((data.len() + 9 + 63) & !63);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

fn le_u16(b: &[u8]) -> u16 {
    u16::from_le_bytes([b[0], b[1]])
}

fn le_u32(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

/// Extracts `flashpin.exe` (or the first `*.exe` entry) from a PKZIP archive,
/// supporting Store (0) and Deflate (8) with CRC-32 + MZ header verification.
pub(crate) fn extract_exe_from_archive(bytes: &[u8]) -> Result<Vec<u8>> {
    if bytes.starts_with(b"MZ") {
        return Ok(bytes.to_vec());
    }
    if bytes.len() < 22 {
        bail!("更新包格式无效");
    }

    let min_search = bytes.len().saturating_sub(65_557);
    let eocd_pos = (min_search..=bytes.len() - 22)
        .rev()
        .find(|&i| &bytes[i..i + 4] == b"PK\x05\x06")
        .ok_or_else(|| anyhow!("未找到 ZIP 结束标志"))?;

    let total_entries = le_u16(&bytes[eocd_pos + 10..eocd_pos + 12]) as usize;
    let cd_size = le_u32(&bytes[eocd_pos + 12..eocd_pos + 16]) as usize;
    let cd_offset = le_u32(&bytes[eocd_pos + 16..eocd_pos + 20]) as usize;
    if cd_offset.saturating_add(cd_size) > bytes.len() {
        bail!("ZIP 中央目录越界");
    }

    let mut pos = cd_offset;
    let mut fallback_entry: Option<(usize, u16, u32, u32, u32)> = None;
    let mut exact_entry: Option<(usize, u16, u32, u32, u32)> = None;

    for _ in 0..total_entries {
        if pos + 46 > bytes.len() || &bytes[pos..pos + 4] != b"PK\x01\x02" {
            bail!("ZIP 中央目录项损坏");
        }
        let method = le_u16(&bytes[pos + 10..pos + 12]);
        let crc = le_u32(&bytes[pos + 16..pos + 20]);
        let comp_size = le_u32(&bytes[pos + 20..pos + 24]);
        let uncomp_size = le_u32(&bytes[pos + 24..pos + 28]);
        let name_len = le_u16(&bytes[pos + 28..pos + 30]) as usize;
        let extra_len = le_u16(&bytes[pos + 30..pos + 32]) as usize;
        let comment_len = le_u16(&bytes[pos + 32..pos + 34]) as usize;
        let local_offset = le_u32(&bytes[pos + 42..pos + 46]) as usize;

        if pos + 46 + name_len + extra_len + comment_len > bytes.len() {
            bail!("ZIP 文件名字段越界");
        }
        let name = String::from_utf8_lossy(&bytes[pos + 46..pos + 46 + name_len]);
        let lower = name.to_ascii_lowercase();
        let meta = (local_offset, method, crc, comp_size, uncomp_size);
        if lower == "flashpin.exe"
            || lower.ends_with("/flashpin.exe")
            || lower.ends_with("\\flashpin.exe")
        {
            exact_entry = Some(meta);
            break;
        }
        if fallback_entry.is_none() && lower.ends_with(".exe") {
            fallback_entry = Some(meta);
        }
        pos += 46 + name_len + extra_len + comment_len;
    }

    let (local_offset, method, expected_crc, comp_size, uncomp_size) = exact_entry
        .or(fallback_entry)
        .ok_or_else(|| anyhow!("更新包中未找到 flashpin.exe"))?;

    if local_offset + 30 > bytes.len() || &bytes[local_offset..local_offset + 4] != b"PK\x03\x04" {
        bail!("ZIP 本地文件头损坏");
    }
    let l_name_len = le_u16(&bytes[local_offset + 26..local_offset + 28]) as usize;
    let l_extra_len = le_u16(&bytes[local_offset + 28..local_offset + 30]) as usize;
    let data_start = local_offset + 30 + l_name_len + l_extra_len;
    let data_end = data_start.saturating_add(comp_size as usize);
    if data_end > bytes.len() {
        bail!("ZIP 压缩数据越界");
    }
    let compressed = &bytes[data_start..data_end];

    let extracted = match method {
        0 => compressed.to_vec(),
        8 => {
            let mut decoder = DeflateDecoder::new(compressed);
            let mut out = Vec::with_capacity(uncomp_size as usize);
            decoder
                .read_to_end(&mut out)
                .context("解压 Deflate 更新流失败")?;
            out
        }
        other => bail!("不支持的 ZIP 压缩方式 ({other})"),
    };

    if extracted.len() != uncomp_size as usize {
        bail!(
            "更新文件解压长度不匹配 (期望 {uncomp_size}，实际 {})",
            extracted.len()
        );
    }
    let actual_crc = crc32fast::hash(&extracted);
    if actual_crc != expected_crc {
        bail!("更新文件 CRC-32 校验失败");
    }
    if !extracted.starts_with(b"MZ") {
        bail!("更新文件不是有效的 Windows 可执行文件");
    }
    Ok(extracted)
}

pub(crate) fn swap_binary_atomically(exe_path: &Path, new_exe_bytes: &[u8]) -> Result<PathBuf> {
    if !new_exe_bytes.starts_with(b"MZ") {
        bail!("新程序文件缺少 MZ 文件头");
    }
    let new_path = exe_path.with_extension("exe.new");
    let old_path = exe_path.with_extension("exe.old");
    if old_path.exists() {
        let _ = std::fs::remove_file(&old_path);
    }
    std::fs::write(&new_path, new_exe_bytes)
        .with_context(|| format!("写入临时更新文件失败: {}", new_path.display()))?;

    if exe_path.exists() {
        std::fs::rename(exe_path, &old_path)
            .with_context(|| format!("备份旧主程序失败: {}", old_path.display()))?;
    }
    if let Err(err) = std::fs::rename(&new_path, exe_path) {
        if old_path.exists() && !exe_path.exists() {
            let _ = std::fs::rename(&old_path, exe_path);
        }
        return Err(err).context("替换新主程序失败");
    }
    Ok(old_path)
}

pub(crate) fn cleanup_old_binary_on_boot() {
    if let Ok(exe) = std::env::current_exe() {
        for ext in ["exe.old", "exe.new"] {
            let candidate = exe.with_extension(ext);
            if candidate.is_file() {
                let _ = std::fs::remove_file(candidate);
            }
        }
    }
}

fn close_running_tray_before_relaunch() -> bool {
    unsafe {
        let Ok(tray_hwnd) = FindWindowW(w!("FlashPinTrayWindowClass"), None) else {
            return false;
        };
        if tray_hwnd.is_invalid() {
            return false;
        }
        let _ = PostMessageW(
            Some(tray_hwnd),
            WM_CLOSE,
            Default::default(),
            Default::default(),
        );
        for _ in 0..30 {
            std::thread::sleep(Duration::from_millis(80));
            if FindWindowW(w!("FlashPinTrayWindowClass"), None)
                .map(|h| h.is_invalid())
                .unwrap_or(true)
            {
                break;
            }
        }
        true
    }
}

pub(crate) fn download_and_apply_update(manifest: &UpdateManifest) -> Result<String> {
    let urls = expand_github_mirror_urls(
        &manifest.app_zip_url,
        Some(manifest.mirror_app_zip_url.as_str()),
    );
    if urls.is_empty() {
        bail!("更新清单缺少下载地址");
    }

    let expected_sha = manifest.app_zip_sha256.trim().to_ascii_lowercase();
    let mut last_err = None;
    let mut verified_exe_bytes = None;
    for url in &urls {
        let attempt = fetch_bytes(url, MAX_UPDATE_ARCHIVE_BYTES).and_then(|archive| {
            if !expected_sha.is_empty() {
                let actual_sha = sha256_hex(&archive);
                if actual_sha != expected_sha {
                    bail!("SHA-256 校验失败 (期望 {expected_sha}，实际 {actual_sha})");
                }
            }
            extract_exe_from_archive(&archive)
        });
        match attempt {
            Ok(exe_bytes) => {
                verified_exe_bytes = Some(exe_bytes);
                break;
            }
            Err(e) => last_err = Some(e),
        }
    }
    let new_exe_bytes =
        verified_exe_bytes.ok_or_else(|| last_err.unwrap_or_else(|| anyhow!("下载更新包失败")))?;
    let cur_exe = std::env::current_exe().context("无法获取当前程序路径")?;
    let _old_path = swap_binary_atomically(&cur_exe, &new_exe_bytes)?;

    let was_tray_running = close_running_tray_before_relaunch();
    if was_tray_running {
        let mut cmd = std::process::Command::new(&cur_exe);
        cmd.arg("--tray");
        cmd.creation_flags(CREATE_NO_WINDOW);
        let _ = cmd.spawn();
    }

    Ok(manifest.version.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::DeflateEncoder, Compression};
    use std::io::Write;

    fn build_single_entry_zip(filename: &str, payload: &[u8], deflate: bool) -> Vec<u8> {
        let crc = crc32fast::hash(payload);
        let (method, data) = if deflate {
            let mut enc = DeflateEncoder::new(Vec::new(), Compression::fast());
            enc.write_all(payload).unwrap();
            (8u16, enc.finish().unwrap())
        } else {
            (0u16, payload.to_vec())
        };
        let name_b = filename.as_bytes();

        let mut out = Vec::new();
        // Local file header
        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_b);
        out.extend_from_slice(&data);

        let cd_offset = out.len() as u32;
        out.extend_from_slice(b"PK\x01\x02");
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&20u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&method.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&(data.len() as u32).to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name_b.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(name_b);

        let cd_size = (out.len() as u32) - cd_offset;
        out.extend_from_slice(b"PK\x05\x06");
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn semver_comparison_handles_v_prefix_and_prerelease() {
        assert!(is_newer_version("1.0.1", "1.0.0"));
        assert!(is_newer_version("v1.2.0", "1.0.9"));
        assert!(is_newer_version("1.0.0", "1.0.0-beta.1"));
        assert!(!is_newer_version("1.0.0", "1.0.0"));
        assert!(!is_newer_version("1.0.0-rc.1", "1.0.0"));
        assert!(!is_newer_version("0.9.9", "1.0.0"));
    }

    #[test]
    fn extracts_stored_and_deflated_exe_and_swaps_atomically() {
        let fake_exe = b"MZ\x90\x00FlashPinFakeExecutablePayload0123456789";
        let stored_zip = build_single_entry_zip("flashpin.exe", fake_exe, false);
        let deflated_zip = build_single_entry_zip("bin/flashpin.exe", fake_exe, true);

        assert_eq!(extract_exe_from_archive(&stored_zip).unwrap(), fake_exe);
        assert_eq!(extract_exe_from_archive(&deflated_zip).unwrap(), fake_exe);

        let tmp = std::env::temp_dir().join(format!("flashpin_swap_{}.exe", std::process::id()));
        std::fs::write(&tmp, b"MZold").unwrap();
        let old = swap_binary_atomically(&tmp, fake_exe).unwrap();
        assert_eq!(std::fs::read(&tmp).unwrap(), fake_exe);
        assert_eq!(std::fs::read(&old).unwrap(), b"MZold");
        let _ = std::fs::remove_file(&tmp);
        let _ = std::fs::remove_file(&old);
    }

    #[test]
    fn expands_github_urls_with_mirror_fallbacks() {
        let urls = expand_github_mirror_urls(
            "https://github.com/DDSSY/flashpin/releases/latest/download/latest.json",
            None,
        );
        assert_eq!(
            urls,
            vec![
                "https://github.com/DDSSY/flashpin/releases/latest/download/latest.json",
                "https://ghfast.top/https://github.com/DDSSY/flashpin/releases/latest/download/latest.json",
                "https://gh-proxy.org/https://github.com/DDSSY/flashpin/releases/latest/download/latest.json",
            ]
        );

        let with_explicit = expand_github_mirror_urls(
            "https://github.com/DDSSY/flashpin/releases/download/v1.1.0/app.zip",
            Some("https://ghfast.top/https://github.com/DDSSY/flashpin/releases/download/v1.1.0/app.zip"),
        );
        assert_eq!(with_explicit.len(), 3);

        let custom = expand_github_mirror_urls("https://updates.example.com/latest.json", None);
        assert_eq!(custom, vec!["https://updates.example.com/latest.json"]);
    }
}
