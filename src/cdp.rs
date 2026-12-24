//! Pure-Rust Chrome DevTools Protocol (CDP) client & Boss Web AI chat relay.
//!
//! Zero Python, zero external crates — uses std `TcpStream`, RFC 6455 WebSocket, SHA-1,
//! Base64, and `serde_json` to inspect and drive any Chromium-based Web AI tab running
//! inside the embedded Wayland `Boss` tab under `stage-profiles/chrome`.
//!
//! Safety boundary: detects login screens and anti-bot/CAPTCHA challenges and returns
//! `NeedsLogin` / `ChallengeBlocked` immediately — never attempts to bypass them.

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::model::WorkspaceData;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BossPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub url: &'static str,
}

pub const BOSS_PRESETS: &[BossPreset] = &[
    BossPreset {
        id: "gemini",
        label: "Gemini",
        url: "https://gemini.google.com/app",
    },
    BossPreset {
        id: "chatgpt",
        label: "ChatGPT",
        url: "https://chatgpt.com",
    },
    BossPreset {
        id: "claude",
        label: "Claude",
        url: "https://claude.ai/new",
    },
    BossPreset {
        id: "deepseek",
        label: "DeepSeek",
        url: "https://chat.deepseek.com",
    },
    BossPreset {
        id: "grok",
        label: "Grok",
        url: "https://grok.com",
    },
];

/// Resolves a preset slug (`gemini`, `chatgpt`, `claude`, `deepseek`, `grok`) or raw URL
/// into `(label, url)`. Accepts `https://` / `http://` URLs directly (rejects unsafe schemes).
#[must_use]
pub fn resolve_boss_target(input: &str) -> Option<(String, String)> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Some((
            BOSS_PRESETS[0].label.to_string(),
            BOSS_PRESETS[0].url.to_string(),
        ));
    }
    let lower = trimmed.to_ascii_lowercase();
    if let Some(preset) = BOSS_PRESETS
        .iter()
        .find(|p| p.id == lower || p.label.to_ascii_lowercase() == lower)
    {
        return Some((preset.label.to_string(), preset.url.to_string()));
    }
    if lower.starts_with("https://") || lower.starts_with("http://") {
        let host = host_from_url(trimmed).unwrap_or_else(|| "Boss".to_string());
        return Some((label_from_host(&host), trimmed.to_string()));
    }
    if trimmed.contains('.') && !trimmed.contains(' ') {
        let url = format!("https://{trimmed}");
        let host = host_from_url(&url).unwrap_or_else(|| "Boss".to_string());
        return Some((label_from_host(&host), url));
    }
    None
}

/// Resolves a preset, URL, or free-text AI search query for the Boss URL/search bar.
/// Rejects unsafe schemes (`javascript:`, `file:`, `data:`).
#[must_use]
pub fn resolve_boss_target_or_search(input: &str) -> Option<(String, String)> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return resolve_boss_target("");
    }
    let low = trimmed.to_ascii_lowercase();
    if low.starts_with("javascript:") || low.starts_with("file:") || low.starts_with("data:") {
        return None;
    }
    if let Some(hit) = resolve_boss_target(trimmed) {
        return Some(hit);
    }
    let short: String = trimmed.chars().take(16).collect();
    Some((
        format!("Search: {short}"),
        format!("https://duckduckgo.com/?q={}", url_encode(trimmed)),
    ))
}

#[must_use]
pub fn host_from_url(url: &str) -> Option<String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))?;
    let host_port = rest.split(['/', '?', '#']).next()?;
    let host = host_port.split(':').next()?.trim().to_ascii_lowercase();
    (!host.is_empty()).then_some(host)
}

fn label_from_host(host: &str) -> String {
    let h = host.strip_prefix("www.").unwrap_or(host);
    if h.contains("chatgpt") || h.contains("openai") {
        return "ChatGPT".to_string();
    }
    if h.contains("claude") {
        return "Claude".to_string();
    }
    if h.contains("gemini") {
        return "Gemini".to_string();
    }
    if h.contains("deepseek") {
        return "DeepSeek".to_string();
    }
    if h.contains("grok") {
        return "Grok".to_string();
    }
    let first = h.split('.').next().unwrap_or("Web AI");
    let mut chars = first.chars();
    match chars.next() {
        Some(c) => format!("{}{}", c.to_ascii_uppercase(), chars.as_str()),
        None => "Web AI".to_string(),
    }
}

#[derive(Debug, Clone)]
pub struct CdpTarget {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub url: String,
    pub ws_url: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BossPageState {
    NotOpen,
    Loading,
    Ready,
    NeedsLogin,
    ChallengeBlocked,
    Error,
}

impl BossPageState {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::NotOpen => "Not open",
            Self::Loading => "Loading",
            Self::Ready => "Ready",
            Self::NeedsLogin => "Sign in needed",
            Self::ChallengeBlocked => "Challenge blocked",
            Self::Error => "Error",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BossPageProbe {
    pub state: BossPageState,
    pub url: String,
    pub title: String,
    pub input_found: bool,
    pub is_streaming: bool,
    pub msg_count: usize,
    pub last_reply: String,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BossAskResult {
    pub state: BossPageState,
    pub url: String,
    pub title: String,
    pub reply: String,
    pub elapsed_ms: u64,
    #[serde(default)]
    pub cancelled: bool,
    #[serde(default)]
    pub timed_out: bool,
    #[serde(default)]
    pub reason: Option<String>,
}

#[must_use]
pub fn read_devtools_active_port(profile_dir: &Path) -> Option<u16> {
    let text = fs::read_to_string(profile_dir.join("DevToolsActivePort")).ok()?;
    text.lines().next()?.trim().parse::<u16>().ok()
}

/// Discovers the CDP port exclusively for PF's embedded `stage-profiles/chrome` profile
/// so we never collide with or accidentally drive the user's host desktop Chrome (`9222`).
#[must_use]
pub fn discover_embedded_cdp_port(profile_dir: &Path) -> Option<u16> {
    let port = read_devtools_active_port(profile_dir)?;
    let (status, _) = http_request(port, "GET", "/json/version", 400).ok()?;
    (status == 200).then_some(port)
}

pub fn base64_encode(data: &[u8]) -> String {
    const TBL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = if chunk.len() > 1 {
            u32::from(chunk[1])
        } else {
            0
        };
        let b2 = if chunk.len() > 2 {
            u32::from(chunk[2])
        } else {
            0
        };
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TBL[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TBL[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TBL[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TBL[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [
        0x6745_2301,
        0xEFCD_AB89,
        0x98BA_DCFE,
        0x1032_5476,
        0xC3D2_E1F0,
    ];
    let mut msg = data.to_vec();
    let bit_len = (data.len() as u64) * 8;
    msg.push(0x80);
    while (msg.len() % 64) != 56 {
        msg.push(0);
    }
    msg.extend_from_slice(&bit_len.to_be_bytes());

    for block in msg.as_chunks::<64>().0 {
        let mut w = [0u32; 80];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h[0], h[1], h[2], h[3], h[4]);
        for (i, &wi) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5A82_7999u32),
                20..=39 => (b ^ c ^ d, 0x6ED9_EBA1u32),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1B_BCDCu32),
                _ => (b ^ c ^ d, 0xCA62_C1D6u32),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(wi);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
    }

    let mut out = [0u8; 20];
    for (i, word) in h.iter().enumerate() {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
    }
    out
}

pub fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn decode_chunked(mut body: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    while let Some(pos) = body.windows(2).position(|w| w == b"\r\n") {
        let size_line = std::str::from_utf8(&body[..pos]).map_err(|_| "Bad chunk header")?;
        let hex_part = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(hex_part, 16)
            .map_err(|_| format!("Bad chunk size '{hex_part}'"))?;
        body = &body[pos + 2..];
        if size == 0 {
            break;
        }
        if body.len() < size {
            return Err("Truncated chunked HTTP body".to_string());
        }
        out.extend_from_slice(&body[..size]);
        body = body.get(size + 2..).unwrap_or(&[]);
    }
    Ok(out)
}

pub fn http_request(
    port: u16,
    method: &str,
    path: &str,
    timeout_ms: u64,
) -> Result<(u16, String), String> {
    let addr: SocketAddr = format!("127.0.0.1:{port}")
        .parse()
        .map_err(|e| format!("Bad port {port}: {e}"))?;
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(timeout_ms.min(1500)))
        .map_err(|e| format!("CDP port {port} unreachable: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_millis(timeout_ms)));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(timeout_ms)));

    let req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n"
    );
    stream
        .write_all(req.as_bytes())
        .and_then(|_| stream.flush())
        .map_err(|e| format!("HTTP write failed: {e}"))?;

    let mut hdr_buf = Vec::with_capacity(512);
    let mut one = [0u8; 1];
    loop {
        stream
            .read_exact(&mut one)
            .map_err(|e| format!("HTTP header read failed: {e}"))?;
        hdr_buf.push(one[0]);
        if hdr_buf.ends_with(b"\r\n\r\n") {
            break;
        }
        if hdr_buf.len() > 16384 {
            return Err("HTTP response header too large".to_string());
        }
    }

    let headers = String::from_utf8_lossy(&hdr_buf);
    let status = headers
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .ok_or_else(|| "Missing HTTP status code".to_string())?;

    let mut content_len: Option<usize> = None;
    let mut is_chunked = false;
    for line in headers.lines().skip(1) {
        if let Some((k, v)) = line.split_once(':') {
            let kl = k.trim().to_ascii_lowercase();
            let vl = v.trim();
            if kl == "content-length" {
                content_len = vl.parse::<usize>().ok();
            } else if kl == "transfer-encoding" && vl.to_ascii_lowercase().contains("chunked") {
                is_chunked = true;
            }
        }
    }

    let decoded = if let Some(len) = content_len {
        let mut body = vec![0u8; len];
        if len > 0 {
            stream
                .read_exact(&mut body)
                .map_err(|e| format!("HTTP body read failed: {e}"))?;
        }
        body
    } else if is_chunked {
        let mut raw = Vec::new();
        loop {
            let mut chunk_buf = [0u8; 4096];
            match stream.read(&mut chunk_buf) {
                Ok(0) => break,
                Ok(n) => {
                    raw.extend_from_slice(&chunk_buf[..n]);
                    if raw.ends_with(b"\r\n0\r\n\r\n") || raw == b"0\r\n\r\n" {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        decode_chunked(&raw)?
    } else {
        let mut raw = Vec::new();
        let _ = stream.read_to_end(&mut raw);
        raw
    };

    Ok((status, String::from_utf8_lossy(&decoded).into_owned()))
}

pub fn fetch_cdp_targets(port: u16) -> Result<Vec<CdpTarget>, String> {
    let (status, body) = http_request(port, "GET", "/json/list", 1500)?;
    if status != 200 {
        return Err(format!("HTTP {status} from /json/list"));
    }
    let arr: Vec<Value> = serde_json::from_str(&body).map_err(|e| format!("Bad JSON: {e}"))?;
    Ok(arr
        .into_iter()
        .map(|item| CdpTarget {
            id: item
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            kind: item
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            title: item
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            url: item
                .get("url")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
            ws_url: item
                .get("webSocketDebuggerUrl")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        })
        .collect())
}

pub fn select_boss_page_target(port: u16, url_hint: Option<&str>) -> Result<CdpTarget, String> {
    let pages: Vec<CdpTarget> = fetch_cdp_targets(port)?
        .into_iter()
        .filter(|t| t.kind == "page" && !t.ws_url.is_empty())
        .collect();
    if pages.is_empty() {
        return Err(format!("No debuggable page tabs on CDP port {port}"));
    }
    if let Some(hint) = url_hint.filter(|s| !s.trim().is_empty())
        && let Some(host) = host_from_url(hint)
    {
        let bare = host.strip_prefix("www.").unwrap_or(&host);
        if let Some(hit) = pages
            .iter()
            .find(|t| t.url.to_ascii_lowercase().contains(bare))
        {
            return Ok(hit.clone());
        }
    }
    // Prefer any known AI chat host over unrelated stage tabs.
    for ai_host in [
        "gemini.google.com",
        "chatgpt.com",
        "claude.ai",
        "chat.deepseek.com",
        "grok.com",
    ] {
        if let Some(hit) = pages
            .iter()
            .find(|t| t.url.to_ascii_lowercase().contains(ai_host))
        {
            return Ok(hit.clone());
        }
    }
    if let Some(web) = pages.iter().find(|t| {
        t.url.starts_with("http://")
            || t.url.starts_with("https://")
            || t.url.starts_with("file://")
    }) {
        return Ok(web.clone());
    }
    Ok(pages.into_iter().next().expect("checked non-empty"))
}

pub fn navigate_target(ws_url: &str, url: &str) -> Result<(), String> {
    let mut ws = WsClient::connect(ws_url, 5000)?;
    let _ = ws.rpc(1, "Page.navigate", json!({ "url": url }))?;
    Ok(())
}

pub fn reload_target(ws_url: &str) -> Result<(), String> {
    let mut ws = WsClient::connect(ws_url, 5000)?;
    let _ = ws.rpc(1, "Page.reload", json!({}))?;
    Ok(())
}

pub struct WsClient {
    stream: TcpStream,
    nonce_counter: u64,
}

impl WsClient {
    pub fn connect(ws_url: &str, timeout_ms: u64) -> Result<Self, String> {
        let rest = ws_url
            .strip_prefix("ws://")
            .ok_or_else(|| format!("Unsupported WebSocket URL '{ws_url}'"))?;
        let (host_port, path) = match rest.find('/') {
            Some(idx) => (&rest[..idx], &rest[idx..]),
            None => (rest, "/"),
        };
        let mut stream = TcpStream::connect(host_port)
            .map_err(|e| format!("WebSocket TCP connect failed ({host_port}): {e}"))?;
        let _ = stream.set_read_timeout(Some(Duration::from_millis(timeout_ms)));
        let _ = stream.set_write_timeout(Some(Duration::from_millis(timeout_ms)));

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(1);
        let mut key_raw = [0u8; 16];
        key_raw[..8].copy_from_slice(&(nanos as u64).to_le_bytes());
        key_raw[8..].copy_from_slice(
            &((std::process::id() as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)).to_le_bytes(),
        );
        let ws_key = base64_encode(&key_raw);

        let handshake = format!(
            "GET {path} HTTP/1.1\r\nHost: {host_port}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {ws_key}\r\nSec-WebSocket-Version: 13\r\n\r\n"
        );
        stream
            .write_all(handshake.as_bytes())
            .and_then(|_| stream.flush())
            .map_err(|e| format!("WebSocket handshake write failed: {e}"))?;

        let mut hdr_buf = Vec::with_capacity(512);
        let mut one = [0u8; 1];
        loop {
            stream
                .read_exact(&mut one)
                .map_err(|e| format!("WebSocket handshake read failed: {e}"))?;
            hdr_buf.push(one[0]);
            if hdr_buf.ends_with(b"\r\n\r\n") {
                break;
            }
            if hdr_buf.len() > 8192 {
                return Err("WebSocket handshake header too large".to_string());
            }
        }
        let hdr_str = String::from_utf8_lossy(&hdr_buf);
        let status_line = hdr_str.lines().next().unwrap_or("");
        if !status_line.contains("101") {
            return Err(format!("WebSocket upgrade rejected: {status_line}"));
        }

        let accept_input = format!("{ws_key}258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
        let expected_accept = base64_encode(&sha1(accept_input.as_bytes()));
        let accept_ok = hdr_str.lines().any(|line| {
            if let Some((k, v)) = line.split_once(':') {
                k.trim().eq_ignore_ascii_case("sec-websocket-accept") && v.trim() == expected_accept
            } else {
                false
            }
        });
        if !accept_ok {
            return Err("Invalid Sec-WebSocket-Accept from Chrome".to_string());
        }

        Ok(Self {
            stream,
            nonce_counter: (nanos as u64) ^ 0x517c_c1b7_2722_0a95,
        })
    }

    fn write_frame(&mut self, opcode: u8, payload: &[u8]) -> Result<(), String> {
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x80 | (opcode & 0x0f));
        let len = payload.len();
        if len < 126 {
            frame.push(0x80 | (len as u8));
        } else if len <= 0xffff {
            frame.push(0x80 | 126);
            frame.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            frame.push(0x80 | 127);
            frame.extend_from_slice(&(len as u64).to_be_bytes());
        }
        self.nonce_counter = self
            .nonce_counter
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1);
        let mask = ((self.nonce_counter >> 16) as u32).to_be_bytes();
        frame.extend_from_slice(&mask);
        for (i, &b) in payload.iter().enumerate() {
            frame.push(b ^ mask[i & 3]);
        }
        self.stream
            .write_all(&frame)
            .and_then(|_| stream_flush(&mut self.stream))
            .map_err(|e| format!("WebSocket write failed: {e}"))
    }

    pub fn send_text(&mut self, text: &str) -> Result<(), String> {
        self.write_frame(0x1, text.as_bytes())
    }

    pub fn recv_text(&mut self) -> Result<String, String> {
        let mut msg = Vec::new();
        loop {
            let mut hdr = [0u8; 2];
            self.stream
                .read_exact(&mut hdr)
                .map_err(|e| format!("WebSocket read header failed: {e}"))?;
            let fin = (hdr[0] & 0x80) != 0;
            let opcode = hdr[0] & 0x0f;
            let masked = (hdr[1] & 0x80) != 0;
            let len7 = hdr[1] & 0x7f;

            let payload_len: usize = match len7 {
                0..=125 => usize::from(len7),
                126 => {
                    let mut b = [0u8; 2];
                    self.stream
                        .read_exact(&mut b)
                        .map_err(|e| format!("WebSocket read len16 failed: {e}"))?;
                    usize::from(u16::from_be_bytes(b))
                }
                _ => {
                    let mut b = [0u8; 8];
                    self.stream
                        .read_exact(&mut b)
                        .map_err(|e| format!("WebSocket read len64 failed: {e}"))?;
                    usize::try_from(u64::from_be_bytes(b))
                        .map_err(|_| "WebSocket frame too large".to_string())?
                }
            };
            if payload_len > 32 * 1024 * 1024 {
                return Err("WebSocket payload exceeded 32MB safety cap".to_string());
            }

            let mask = if masked {
                let mut m = [0u8; 4];
                self.stream
                    .read_exact(&mut m)
                    .map_err(|e| format!("WebSocket read mask failed: {e}"))?;
                Some(m)
            } else {
                None
            };

            let mut buf = vec![0u8; payload_len];
            if payload_len > 0 {
                self.stream
                    .read_exact(&mut buf)
                    .map_err(|e| format!("WebSocket read payload failed: {e}"))?;
            }
            if let Some(m) = mask {
                for (i, b) in buf.iter_mut().enumerate() {
                    *b ^= m[i & 3];
                }
            }

            match opcode {
                0x8 => return Err("WebSocket closed by Chrome".to_string()),
                0x9 => {
                    let _ = self.write_frame(0xA, &buf);
                }
                0xA => {}
                0x0..=0x2 => {
                    msg.extend_from_slice(&buf);
                    if fin {
                        return String::from_utf8(msg)
                            .map_err(|e| format!("Non-UTF8 WebSocket message: {e}"));
                    }
                }
                other => return Err(format!("Unsupported WebSocket opcode {other}")),
            }
        }
    }

    pub fn rpc(&mut self, id: i64, method: &str, params: Value) -> Result<Value, String> {
        let req = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        self.send_text(&req.to_string())?;
        loop {
            let text = self.recv_text()?;
            let Ok(parsed) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            if parsed.get("id").and_then(Value::as_i64) == Some(id) {
                if let Some(err) = parsed.get("error") {
                    let msg = err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("CDP error");
                    return Err(format!("CDP {method} failed: {msg}"));
                }
                return Ok(parsed.get("result").cloned().unwrap_or(Value::Null));
            }
        }
    }

    pub fn eval_json(&mut self, id: i64, expr: &str) -> Result<Value, String> {
        let res = self.rpc(
            id,
            "Runtime.evaluate",
            json!({
                "expression": expr,
                "returnByValue": true,
                "awaitPromise": true,
            }),
        )?;
        if let Some(exc) = res.get("exceptionDetails") {
            let msg = exc
                .pointer("/exception/description")
                .or_else(|| exc.get("text"))
                .and_then(Value::as_str)
                .unwrap_or("JS evaluation failed");
            return Err(msg.to_string());
        }
        Ok(res.pointer("/result/value").cloned().unwrap_or(Value::Null))
    }
}

fn stream_flush(stream: &mut TcpStream) -> std::io::Result<()> {
    stream.flush()
}

/// JS probe that classifies page readiness, detects login/CAPTCHA walls (never bypassed),
/// detects active streaming, and extracts the latest assistant reply text across major Web AI UIs.
const PROBE_BOSS_JS: &str = r#"(() => {
  const url = String(location.href || '');
  const title = String(document.title || '');
  const readyState = String(document.readyState || '');
  const lowUrl = url.toLowerCase();
  const bodyText = ((document.body && document.body.innerText) || '').toLowerCase();
  const snippet = bodyText.slice(0, 4000);

  const visible = (el) => {
    if (!el) return false;
    const r = el.getBoundingClientRect();
    const st = getComputedStyle(el);
    return r.width > 12 && r.height > 12 && st.visibility !== 'hidden' && st.display !== 'none';
  };

  // Detect anti-bot / human-verification challenges (honest stop, never bypass).
  const hasChallengeIframe = !!document.querySelector(
    'iframe[src*="turnstile"], iframe[src*="recaptcha"], iframe[src*="hcaptcha"], #cf-challenge-running'
  );
  const challengeText =
    snippet.includes('verify you are human') ||
    snippet.includes('checking your browser') ||
    snippet.includes('just a moment...') ||
    snippet.includes('complete the security check');
  if (hasChallengeIframe || (challengeText && !document.querySelector('textarea, [contenteditable="true"]'))) {
    return { state: 'challenge_blocked', url, title, inputFound: false, isStreaming: false, msgCount: 0, lastReply: '', reason: 'Verification challenge detected — complete it manually in the Boss tab.' };
  }

  // Locate prompt editor across ChatGPT, Claude, Gemini, DeepSeek, Grok, and generic chat UIs.
  const editorSelectors = [
    '#prompt-textarea',
    'div[contenteditable="true"][role="textbox"]',
    '.ProseMirror[contenteditable="true"]',
    '.ql-editor[contenteditable="true"]',
    'rich-textarea [contenteditable="true"]',
    'textarea[placeholder]',
    'textarea',
    '[contenteditable="true"]'
  ];
  let input = null;
  for (const sel of editorSelectors) {
    const els = Array.from(document.querySelectorAll(sel));
    input = els.find(visible) || null;
    if (input) break;
  }

  // Detect login walls honestly.
  const isAuthHost =
    lowUrl.includes('accounts.google.com') ||
    lowUrl.includes('auth.openai.com') ||
    lowUrl.includes('login.openai.com') ||
    lowUrl.includes('/login') ||
    lowUrl.includes('/signin') ||
    lowUrl.includes('/auth/');
  const hasPasswordInput = !!Array.from(document.querySelectorAll('input[type="password"]')).find(visible);
  if (isAuthHost || hasPasswordInput) {
    return { state: 'needs_login', url, title, inputFound: false, isStreaming: false, msgCount: 0, lastReply: '', reason: 'Sign in inside the Boss tab — your login stays saved in stage-profiles/chrome.' };
  }

  if (readyState === 'loading' && !input) {
    return { state: 'loading', url, title, inputFound: false, isStreaming: false, msgCount: 0, lastReply: '', reason: null };
  }

  if (!input) {
    const needsAuthHint = snippet.includes('sign in') || snippet.includes('log in') || snippet.includes('continue with google');
    if (needsAuthHint) {
      return { state: 'needs_login', url, title, inputFound: false, isStreaming: false, msgCount: 0, lastReply: '', reason: 'No chat box visible yet — sign in inside the Boss tab.' };
    }
    return { state: 'loading', url, title, inputFound: false, isStreaming: false, msgCount: 0, lastReply: '', reason: 'Waiting for chat input to render.' };
  }

  // Extract assistant messages across known Web AI DOM structures.
  const msgSelectors = [
    '[data-message-author-role="assistant"] .markdown',
    '[data-message-author-role="assistant"]',
    '[data-message-role="assistant"] .markdown',
    '[data-message-role="assistant"]',
    '[data-conversation-transcript] li[data-message-role="assistant"]',
    'message-content .markdown',
    'message-content',
    'model-response message-content',
    'model-response',
    '[data-testid="assistant-message"]',
    '.font-claude-message',
    '.font-claude-response',
    '.ds-markdown',
    '[data-role="assistant"]',
    'article'
  ];
  let nodes = [];
  for (const sel of msgSelectors) {
    const found = Array.from(document.querySelectorAll(sel)).filter((el) => (el.innerText || '').trim().length > 0);
    if (found.length > 0) {
      nodes = found;
      break;
    }
  }
  const msgCount = nodes.length;
  const lastReply = msgCount > 0 ? String(nodes[nodes.length - 1].innerText || '').trim() : '';

  // Detect active generation / stop button.
  const stopBtn = Array.from(document.querySelectorAll('button')).find((b) => {
    if (!visible(b)) return false;
    const lbl = ((b.getAttribute('aria-label') || '') + ' ' + (b.getAttribute('data-testid') || '') + ' ' + (b.innerText || '')).toLowerCase();
    return lbl.includes('stop generating') || lbl.includes('stop response') || lbl.includes('stop streaming') || lbl.includes('stop-button') || lbl.trim() === 'stop';
  });

  return {
    state: 'ready',
    url,
    title,
    inputFound: true,
    isStreaming: !!stopBtn,
    msgCount,
    lastReply,
    reason: null
  };
})()"#;

const FOCUS_INPUT_JS: &str = r#"(() => {
  const visible = (el) => {
    if (!el) return false;
    const r = el.getBoundingClientRect();
    const st = getComputedStyle(el);
    return r.width > 12 && r.height > 12 && st.visibility !== 'hidden' && st.display !== 'none';
  };
  const editorSelectors = [
    '#prompt-textarea',
    'div[contenteditable="true"][role="textbox"]',
    '.ProseMirror[contenteditable="true"]',
    '.ql-editor[contenteditable="true"]',
    'rich-textarea [contenteditable="true"]',
    'textarea[placeholder]',
    'textarea',
    '[contenteditable="true"]'
  ];
  for (const sel of editorSelectors) {
    const el = Array.from(document.querySelectorAll(sel)).find(visible);
    if (el) {
      el.focus();
      el.click();
      return { ok: true, tag: el.tagName.toLowerCase() };
    }
  }
  return { ok: false };
})()"#;

const CLICK_SEND_JS: &str = r#"(() => {
  const visible = (el) => {
    if (!el || el.disabled || el.getAttribute('aria-disabled') === 'true') return false;
    const r = el.getBoundingClientRect();
    const st = getComputedStyle(el);
    return r.width > 10 && r.height > 10 && st.visibility !== 'hidden' && st.display !== 'none';
  };
  const selectors = [
    'button[data-testid="send-button"]',
    'button[aria-label*="Send message" i]',
    'button[aria-label*="Send prompt" i]',
    'button[aria-label="Send" i]',
    'button.send-button',
    'button[type="submit"]'
  ];
  for (const sel of selectors) {
    const b = Array.from(document.querySelectorAll(sel)).find(visible);
    if (b) {
      b.click();
      return { clicked: true, via: sel };
    }
  }
  return { clicked: false };
})()"#;

fn parse_probe(val: Value) -> BossPageProbe {
    let state = match val
        .get("state")
        .and_then(Value::as_str)
        .unwrap_or("loading")
    {
        "ready" => BossPageState::Ready,
        "needs_login" => BossPageState::NeedsLogin,
        "challenge_blocked" => BossPageState::ChallengeBlocked,
        "error" => BossPageState::Error,
        "not_open" => BossPageState::NotOpen,
        _ => BossPageState::Loading,
    };
    BossPageProbe {
        state,
        url: val
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        title: val
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        input_found: val
            .get("inputFound")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        is_streaming: val
            .get("isStreaming")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        msg_count: val.get("msgCount").and_then(Value::as_u64).unwrap_or(0) as usize,
        last_reply: val
            .get("lastReply")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        reason: val
            .get("reason")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string),
    }
}

pub fn probe_boss_page(ws_url: &str) -> Result<BossPageProbe, String> {
    let mut ws = WsClient::connect(ws_url, 5000)?;
    let val = ws.eval_json(1, PROBE_BOSS_JS)?;
    Ok(parse_probe(val))
}

/// Sends a prompt to the live embedded Boss tab over CDP and waits for the streaming reply to finish.
/// Honors `cancel_flag` every poll tick so clicking Stop aborts immediately.
pub fn send_and_wait_boss_reply(
    port: u16,
    url_hint: Option<&str>,
    prompt: &str,
    timeout_secs: u64,
    cancel_flag: &Arc<AtomicBool>,
) -> BossAskResult {
    let started = Instant::now();
    let deadline = started + Duration::from_secs(timeout_secs.clamp(5, 300));
    let target = match select_boss_page_target(port, url_hint) {
        Ok(t) => t,
        Err(e) => {
            return BossAskResult {
                state: BossPageState::NotOpen,
                url: String::new(),
                title: String::new(),
                reply: String::new(),
                elapsed_ms: started.elapsed().as_millis() as u64,
                cancelled: false,
                timed_out: false,
                reason: Some(e),
            };
        }
    };
    let mut ws = match WsClient::connect(&target.ws_url, 15_000) {
        Ok(c) => c,
        Err(e) => {
            return BossAskResult {
                state: BossPageState::Error,
                url: target.url,
                title: target.title,
                reply: String::new(),
                elapsed_ms: started.elapsed().as_millis() as u64,
                cancelled: false,
                timed_out: false,
                reason: Some(e),
            };
        }
    };

    let mut rpc_id = 1i64;
    let baseline = match ws.eval_json(rpc_id, PROBE_BOSS_JS) {
        Ok(v) => parse_probe(v),
        Err(e) => {
            return BossAskResult {
                state: BossPageState::Error,
                url: target.url,
                title: target.title,
                reply: String::new(),
                elapsed_ms: started.elapsed().as_millis() as u64,
                cancelled: false,
                timed_out: false,
                reason: Some(e),
            };
        }
    };
    rpc_id += 1;
    if baseline.state != BossPageState::Ready {
        return BossAskResult {
            state: baseline.state,
            url: baseline.url,
            title: baseline.title,
            reply: String::new(),
            elapsed_ms: started.elapsed().as_millis() as u64,
            cancelled: false,
            timed_out: false,
            reason: baseline.reason,
        };
    }

    // Focus visible editor and insert prompt cleanly via CDP Input.insertText.
    let focus_ok = ws
        .eval_json(rpc_id, FOCUS_INPUT_JS)
        .ok()
        .and_then(|v| v.get("ok").and_then(Value::as_bool))
        .unwrap_or(false);
    rpc_id += 1;
    if !focus_ok {
        return BossAskResult {
            state: BossPageState::Error,
            url: baseline.url,
            title: baseline.title,
            reply: String::new(),
            elapsed_ms: started.elapsed().as_millis() as u64,
            cancelled: false,
            timed_out: false,
            reason: Some("Could not focus chat input in Boss tab.".to_string()),
        };
    }

    if let Err(e) = ws.rpc(rpc_id, "Input.insertText", json!({ "text": prompt })) {
        return BossAskResult {
            state: BossPageState::Error,
            url: baseline.url,
            title: baseline.title,
            reply: String::new(),
            elapsed_ms: started.elapsed().as_millis() as u64,
            cancelled: false,
            timed_out: false,
            reason: Some(e),
        };
    }
    rpc_id += 1;
    thread::sleep(Duration::from_millis(120));

    // Click site Send button if available; otherwise press Enter.
    let clicked = ws
        .eval_json(rpc_id, CLICK_SEND_JS)
        .ok()
        .and_then(|v| v.get("clicked").and_then(Value::as_bool))
        .unwrap_or(false);
    rpc_id += 1;
    if !clicked {
        let _ = ws.rpc(
            rpc_id,
            "Input.dispatchKeyEvent",
            json!({ "type": "keyDown", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13 }),
        );
        rpc_id += 1;
        let _ = ws.rpc(
            rpc_id,
            "Input.dispatchKeyEvent",
            json!({ "type": "keyUp", "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13 }),
        );
        rpc_id += 1;
    }

    // Wait for a fresh assistant reply to appear, stream, and stabilize.
    let mut saw_change = false;
    let mut last_seen = String::new();
    let mut stable_ticks = 0u32;

    while Instant::now() < deadline {
        if cancel_flag.load(Ordering::Relaxed) {
            return BossAskResult {
                state: BossPageState::Ready,
                url: baseline.url,
                title: baseline.title,
                reply: last_seen,
                elapsed_ms: started.elapsed().as_millis() as u64,
                cancelled: true,
                timed_out: false,
                reason: Some("Stopped by user.".to_string()),
            };
        }
        thread::sleep(Duration::from_millis(500));
        let Ok(val) = ws.eval_json(rpc_id, PROBE_BOSS_JS) else {
            continue;
        };
        rpc_id += 1;
        let p = parse_probe(val);
        if matches!(
            p.state,
            BossPageState::NeedsLogin | BossPageState::ChallengeBlocked
        ) {
            return BossAskResult {
                state: p.state,
                url: p.url,
                title: p.title,
                reply: last_seen,
                elapsed_ms: started.elapsed().as_millis() as u64,
                cancelled: false,
                timed_out: false,
                reason: p.reason,
            };
        }

        let changed = p.msg_count > baseline.msg_count
            || (!p.last_reply.is_empty() && p.last_reply != baseline.last_reply);
        if p.is_streaming {
            saw_change = true;
            stable_ticks = 0;
            if !p.last_reply.is_empty() {
                last_seen = p.last_reply;
            }
            continue;
        }
        if changed && !p.last_reply.is_empty() {
            saw_change = true;
            if p.last_reply == last_seen {
                stable_ticks += 1;
                if stable_ticks >= 3 {
                    return BossAskResult {
                        state: BossPageState::Ready,
                        url: p.url,
                        title: p.title,
                        reply: p.last_reply,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        cancelled: false,
                        timed_out: false,
                        reason: None,
                    };
                }
            } else {
                last_seen = p.last_reply;
                stable_ticks = 0;
            }
        } else if saw_change && !last_seen.is_empty() {
            stable_ticks += 1;
            if stable_ticks >= 3 {
                return BossAskResult {
                    state: BossPageState::Ready,
                    url: p.url,
                    title: p.title,
                    reply: last_seen,
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    cancelled: false,
                    timed_out: false,
                    reason: None,
                };
            }
        }
    }

    BossAskResult {
        state: BossPageState::Ready,
        url: baseline.url,
        title: baseline.title,
        reply: last_seen,
        elapsed_ms: started.elapsed().as_millis() as u64,
        cancelled: false,
        timed_out: true,
        reason: Some("Timed out waiting for Boss reply to finish.".to_string()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BossDecision {
    Approve,
    Revise,
    Stop,
    Unknown,
}

impl BossDecision {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Approve => "APPROVE",
            Self::Revise => "REVISE",
            Self::Stop => "STOP",
            Self::Unknown => "UNPARSED",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BossVerdict {
    pub decision: BossDecision,
    pub issues: String,
    pub next: String,
}

/// Parses machine-readable `VERDICT: APPROVE | REVISE | STOP`, `ISSUES:`, and `NEXT:` blocks
/// from a Boss reply (tolerant of markdown bolding, bullets, or em-dash suffixes).
#[must_use]
pub fn parse_boss_verdict(reply: &str) -> BossVerdict {
    let mut decision = BossDecision::Unknown;
    let mut issues = String::new();
    let mut next = String::new();
    let mut active_field: Option<&str> = None;

    for raw_line in reply.lines() {
        let clean = raw_line
            .trim()
            .trim_start_matches(['-', '*', '•', '#', ' '])
            .replace("**", "");
        let upper = clean.to_ascii_uppercase();
        if let Some(rest) = upper.strip_prefix("VERDICT:") {
            let val = rest.trim();
            if val.starts_with("APPROVE") {
                decision = BossDecision::Approve;
            } else if val.starts_with("REVISE") || val.starts_with("REJECT") {
                decision = BossDecision::Revise;
            } else if val.starts_with("STOP") || val.starts_with("HALT") {
                decision = BossDecision::Stop;
            }
            active_field = Some("verdict");
            continue;
        }
        if let Some(idx) = upper.find("ISSUES:")
            && idx <= 4
        {
            issues = clean[idx + 7..].trim().to_string();
            active_field = Some("issues");
            continue;
        }
        if let Some(idx) = upper.find("NEXT:")
            && idx <= 4
        {
            next = clean[idx + 5..].trim().to_string();
            active_field = Some("next");
            continue;
        }
        if !clean.is_empty() {
            match active_field {
                Some("issues") if issues.len() < 320 => {
                    if !issues.is_empty() {
                        issues.push(' ');
                    }
                    issues.push_str(&clean);
                }
                Some("next") if next.len() < 320 => {
                    if !next.is_empty() {
                        next.push(' ');
                    }
                    next.push_str(&clean);
                }
                _ => {}
            }
        }
    }

    BossVerdict {
        decision,
        issues,
        next,
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CouncilEntry {
    pub tab_id: String,
    pub label: String,
    pub url: String,
    pub state: BossPageState,
    pub verdict: BossVerdict,
    pub reply: String,
    pub elapsed_ms: u64,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CouncilResult {
    pub agreement: String,
    pub agreed: bool,
    pub entries: Vec<CouncilEntry>,
}

/// Compares multiple Boss responses by structured verdict to surface disagreements immediately.
#[must_use]
pub fn summarize_council(entries: Vec<CouncilEntry>) -> CouncilResult {
    let decisions: Vec<BossDecision> = entries
        .iter()
        .filter(|e| e.state == BossPageState::Ready && e.verdict.decision != BossDecision::Unknown)
        .map(|e| e.verdict.decision)
        .collect();
    if decisions.len() < 2 {
        return CouncilResult {
            agreement: "INSUFFICIENT_VERDICTS".to_string(),
            agreed: false,
            entries,
        };
    }
    let first = decisions[0];
    let all_same = decisions.iter().all(|&d| d == first);
    let agreement = if all_same {
        format!("UNANIMOUS:{}", first.label())
    } else {
        "SPLIT".to_string()
    };
    CouncilResult {
        agreement,
        agreed: all_same,
        entries,
    }
}

/// Builds a compact live evidence packet (changed files, git diff stat, latest screenshots,
/// and Work log test/result lines) so Boss reviews real proof rather than prose vibes.
#[must_use]
pub fn build_evidence_packet(ws: &WorkspaceData, project_dir: Option<&Path>) -> String {
    let mut out = String::from("[PF EVIDENCE PACKET]\n");
    if let Some(dir) = project_dir.filter(|p| p.exists()) {
        out.push_str(&format!("Project dir: {}\n", dir.display()));
        if let Ok(o) = std::process::Command::new("git")
            .args(["status", "--short"])
            .current_dir(dir)
            .output()
            && o.status.success()
        {
            let st = String::from_utf8_lossy(&o.stdout);
            let lines: Vec<&str> = st.lines().take(18).collect();
            if !lines.is_empty() {
                out.push_str("Changed files:\n");
                for l in lines {
                    out.push_str(&format!("  {l}\n"));
                }
            }
        }
        if let Ok(o) = std::process::Command::new("git")
            .args(["diff", "--stat"])
            .current_dir(dir)
            .output()
            && o.status.success()
        {
            let diff = String::from_utf8_lossy(&o.stdout);
            let trimmed = diff.trim();
            if !trimmed.is_empty() {
                let tail: Vec<&str> = trimmed.lines().rev().take(8).collect();
                out.push_str("Diff stat:\n");
                for l in tail.into_iter().rev() {
                    out.push_str(&format!("  {l}\n"));
                }
            }
        }
        let ev_dir = dir.join("evidence");
        if let Ok(rd) = fs::read_dir(&ev_dir) {
            let mut imgs: Vec<(std::time::SystemTime, String)> = rd
                .flatten()
                .filter_map(|e| {
                    let p = e.path();
                    let ext = p.extension()?.to_str()?.to_ascii_lowercase();
                    if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "webp") {
                        let m = e.metadata().ok()?.modified().ok()?;
                        Some((m, p.display().to_string()))
                    } else {
                        None
                    }
                })
                .collect();
            imgs.sort_by(|a, b| b.0.cmp(&a.0));
            if !imgs.is_empty() {
                out.push_str("Recent screenshots:\n");
                for (_, p) in imgs.into_iter().take(4) {
                    out.push_str(&format!("  - {p}\n"));
                }
            }
        }
    }
    if let Some(aid) = ws.active_work_artifact_id.as_deref()
        && let Some(art) = ws.artifact(aid)
    {
        out.push_str(&format!(
            "Active artifact: {} ({})\n",
            art.display_name, art.path
        ));
    }
    let test_lines: Vec<String> = ws
        .events
        .iter()
        .rev()
        .filter(|e| {
            let s = e.summary.to_ascii_lowercase();
            s.contains("test")
                || s.contains("passed")
                || s.contains("failed")
                || s.contains("build")
                || s.contains("verdict")
                || s.contains("screenshot")
        })
        .take(5)
        .map(|e| format!("- {} {}: {}", e.timestamp, e.from_label, e.summary))
        .collect();
    if !test_lines.is_empty() {
        out.push_str("Recent test/build/review signals:\n");
        for l in test_lines {
            out.push_str(&format!("{l}\n"));
        }
    }
    out.push_str("[/PF EVIDENCE PACKET]\n\n");
    out
}

/// Formats a concise Boss Role + Harness Bootstrap Brief so the embedded Web AI Boss
/// immediately understands its identity, boundaries, Leader + workers, Work surface, and rules.
#[must_use]
pub fn build_boss_context_snapshot(ws: &WorkspaceData) -> String {
    let max_rounds = ws.boss_max_rounds.max(1);
    let mut out = String::from("[PF WORKSPACE CONTEXT]\n");
    out.push_str(
        "ROLE: You are the BOSS inside Productivity Workspace (a pure-Rust multi-agent desktop orchestrator).\n",
    );
    out.push_str(
        "HARNESS BOUNDARY: You run inside a sandboxed Web AI browser tab with NO direct terminal, shell, or filesystem access. ",
    );
    out.push_str(
        "The LEADER agent runs outside the browser in a real PTY with tools, MCP/IPC, and parallel workers, and exchanges messages with you through a local CDP bridge.\n",
    );
    out.push_str(&format!(
        "REPLY CONTRACT: Wait for Leader reports or instructions from the user. Keep replies concise and decisive using:\n  1. VERDICT: APPROVE | REVISE | STOP\n  2. ISSUES: exact defects, risks, or missing checks\n  3. NEXT: concrete instructions for Leader/workers (max {max_rounds} auto review rounds)\nNever claim you edited files or ran commands yourself.\n",
    ));
    if !ws.rules.is_empty() {
        out.push_str("Active Rules:\n");
        for r in ws.rules.iter().filter(|r| r.enabled) {
            out.push_str(&format!("- [{}] {}\n", r.recipient_scope, r.text));
        }
    }
    if !ws.workers.is_empty() {
        out.push_str("Workers managed by Leader:\n");
        for w in &ws.workers {
            out.push_str(&format!(
                "- {} ({}) [{} · {} done]\n",
                w.name,
                w.backend_pill(),
                w.status.label(),
                w.done_count()
            ));
        }
    }
    if let Some(aid) = ws.active_work_artifact_id.as_deref()
        && let Some(art) = ws.artifact(aid)
    {
        out.push_str(&format!(
            "Work surface: {} ({})\n",
            art.display_name, art.path
        ));
    }
    if !ws.events.is_empty() {
        out.push_str("Recent Work log:\n");
        for ev in ws.events.iter().rev().take(6) {
            out.push_str(&format!(
                "- {} {}: {}\n",
                ev.timestamp, ev.from_label, ev.summary
            ));
        }
    }
    out.push_str("[/PF WORKSPACE CONTEXT]\n\n");
    out
}

/// Returns true only when it is safe to auto-send the Boss Bootstrap Brief into a fresh chat.
/// Never runs when logged out, challenge-blocked, busy, mid-stream, or inside an existing thread.
#[must_use]
pub fn should_auto_brief(
    probe: &BossPageProbe,
    already_briefed: bool,
    auto_mode: bool,
    boss_busy: bool,
) -> bool {
    auto_mode
        && !boss_busy
        && !already_briefed
        && probe.state == BossPageState::Ready
        && probe.input_found
        && probe.msg_count == 0
        && !probe.is_streaming
}

/// Tracks direct replies inside the Boss web UI for the `Fwd` toggle.
/// Captures the initial baseline silently on first sight or URL change so old chat history is
/// never spammed into Leader, then emits only newly completed non-streaming replies.
#[must_use]
pub fn check_direct_reply_forward(
    probe: &BossPageProbe,
    prev: &Option<(String, usize, String)>,
) -> (Option<(String, usize, String)>, Option<String>) {
    if probe.state != BossPageState::Ready || probe.is_streaming {
        return (prev.clone(), None);
    }
    let next_state = Some((probe.url.clone(), probe.msg_count, probe.last_reply.clone()));
    let Some((prev_url, prev_count, prev_reply)) = prev else {
        return (next_state, None);
    };
    if *prev_url != probe.url {
        return (next_state, None);
    }
    let has_new = !probe.last_reply.is_empty()
        && (probe.msg_count > *prev_count || probe.last_reply != *prev_reply);
    if has_new {
        (next_state, Some(probe.last_reply.clone()))
    } else {
        (next_state, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_presets_and_custom_urls_safely() {
        assert_eq!(
            resolve_boss_target("chatgpt"),
            Some(("ChatGPT".to_string(), "https://chatgpt.com".to_string()))
        );
        assert_eq!(
            resolve_boss_target("claude"),
            Some(("Claude".to_string(), "https://claude.ai/new".to_string()))
        );
        assert_eq!(
            resolve_boss_target("gemini"),
            Some((
                "Gemini".to_string(),
                "https://gemini.google.com/app".to_string()
            ))
        );
        assert_eq!(
            resolve_boss_target("chat.deepseek.com"),
            Some((
                "DeepSeek".to_string(),
                "https://chat.deepseek.com".to_string()
            ))
        );
        assert_eq!(resolve_boss_target("javascript:alert(1)"), None);
        assert_eq!(resolve_boss_target("file:///etc/passwd"), None);
        assert_eq!(resolve_boss_target_or_search("javascript:alert(1)"), None);
        assert_eq!(
            resolve_boss_target_or_search("best free ai chat"),
            Some((
                "Search: best free ai cha".to_string(),
                "https://duckduckgo.com/?q=best%20free%20ai%20chat".to_string()
            ))
        );
    }

    #[test]
    fn sha1_and_base64_match_rfc6455_accept_vector() {
        let input = "dGhlIHNhbXBsZSBub25jZQ==258EAFA5-E914-47DA-95CA-C5AB0DC85B11";
        assert_eq!(
            base64_encode(&sha1(input.as_bytes())),
            "s3pPLMBiTxaQ9kYGzzhZRbK+xOo="
        );
    }

    #[test]
    fn builds_compact_boss_context_snapshot() {
        let mut ws = crate::geometry::default_personal_workspace("personal");
        ws.add_worker("Nova", crate::model::WorkerCreator::User);
        let snap = build_boss_context_snapshot(&ws);
        assert!(snap.contains("[PF WORKSPACE CONTEXT]"));
        assert!(snap.contains("ROLE: You are the BOSS"));
        assert!(snap.contains("HARNESS BOUNDARY:"));
        assert!(snap.contains("Nova"));
    }

    #[test]
    fn auto_brief_only_runs_on_ready_empty_chat() {
        let mut p = BossPageProbe {
            state: BossPageState::Ready,
            url: "https://chatgpt.com/".to_string(),
            title: "ChatGPT".to_string(),
            input_found: true,
            is_streaming: false,
            msg_count: 0,
            last_reply: String::new(),
            reason: None,
        };
        assert!(should_auto_brief(&p, false, true, false));
        assert!(!should_auto_brief(&p, true, true, false));
        assert!(!should_auto_brief(&p, false, false, false));
        assert!(!should_auto_brief(&p, false, true, true));
        p.msg_count = 1;
        assert!(!should_auto_brief(&p, false, true, false));
        p.msg_count = 0;
        p.state = BossPageState::NeedsLogin;
        assert!(!should_auto_brief(&p, false, true, false));
    }

    #[test]
    fn direct_reply_forward_skips_initial_history_and_forwards_new_reply() {
        let p1 = BossPageProbe {
            state: BossPageState::Ready,
            url: "https://chatgpt.com/c/1".to_string(),
            title: "ChatGPT".to_string(),
            input_found: true,
            is_streaming: false,
            msg_count: 2,
            last_reply: "Old reply".to_string(),
            reason: None,
        };
        let (b1, fwd1) = check_direct_reply_forward(&p1, &None);
        assert_eq!(fwd1, None);
        let mut p2 = p1.clone();
        p2.msg_count = 4;
        p2.last_reply = "New Boss verdict".to_string();
        let (b2, fwd2) = check_direct_reply_forward(&p2, &b1);
        assert_eq!(fwd2.as_deref(), Some("New Boss verdict"));
        let (_b3, fwd3) = check_direct_reply_forward(&p2, &b2);
        assert_eq!(fwd3, None);
    }

    #[test]
    fn parses_boss_verdict_and_council_agreement() {
        let v1 = parse_boss_verdict(
            "**VERDICT:** APPROVE — clean.\nISSUES: None.\nNEXT: Proceed to packaging.",
        );
        assert_eq!(v1.decision, BossDecision::Approve);
        assert_eq!(v1.issues, "None.");
        assert_eq!(v1.next, "Proceed to packaging.");

        let v2 = parse_boss_verdict("VERDICT: STOP\n- ISSUES: Failing test\n- NEXT: Halt loop");
        assert_eq!(v2.decision, BossDecision::Stop);
        assert!(v2.issues.contains("Failing test"));

        let c_split = summarize_council(vec![
            CouncilEntry {
                tab_id: "boss-1".to_string(),
                label: "ChatGPT".to_string(),
                url: "https://chatgpt.com".to_string(),
                state: BossPageState::Ready,
                verdict: v1.clone(),
                reply: "ok".to_string(),
                elapsed_ms: 100,
                reason: None,
            },
            CouncilEntry {
                tab_id: "boss-2".to_string(),
                label: "Gemini".to_string(),
                url: "https://gemini.google.com/app".to_string(),
                state: BossPageState::Ready,
                verdict: v2,
                reply: "stop".to_string(),
                elapsed_ms: 120,
                reason: None,
            },
        ]);
        assert!(!c_split.agreed);
        assert_eq!(c_split.agreement, "SPLIT");
    }

    #[test]
    fn builds_evidence_packet_with_artifact_and_test_signals() {
        let mut ws = crate::geometry::default_personal_workspace("personal");
        ws.events.push(crate::model::Event {
            event_id: "e1".to_string(),
            request_id: "r1".to_string(),
            from_panel_id: None,
            to_panel_id: None,
            connection_id: None,
            from_label: "Leader".to_string(),
            to_label: "Work log".to_string(),
            kind: crate::model::EventKind::LocalAction,
            summary: "cargo test: 48 passed; 0 failed".to_string(),
            timestamp: "17:00".to_string(),
            source: "local".to_string(),
            artifact_ids: Vec::new(),
            action_used: None,
        });
        let pkt = build_evidence_packet(&ws, None);
        assert!(pkt.contains("[PF EVIDENCE PACKET]"));
        assert!(pkt.contains("48 passed"));
    }
}
