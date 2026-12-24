//! Pure-Rust Chrome DevTools Protocol (CDP) client & Boss Web AI chat relay.
//!
//! Zero Python, zero external crates — uses std `TcpStream`, RFC 6455 WebSocket, SHA-1,
//! Base64, and `serde_json` to inspect and drive an allowlisted top-level Web AI tab running
//! inside the embedded Wayland `Boss` tab under `stage-profiles/boss`.
//!
//! Safety boundary: never attaches to iframes, OAuth popups, or challenge frames; detects login
//! redirects, anti-bot/CAPTCHA challenges, and 429 rate-limit banners and halts immediately.

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::model::WorkspaceData;

/// Static Boss Operating Manual (`docs/boss-manual.md`) embedded at compile time so `Copy Manual`
/// works regardless of current working directory.
pub const BOSS_MANUAL_MD: &str = include_str!("../docs/boss-manual.md");

/// Default top-level Web AI origins permitted for CDP attach.
pub const DEFAULT_BOSS_HOSTS: &[&str] = &[
    "claude.ai",
    "chatgpt.com",
    "gemini.google.com",
    "chat.deepseek.com",
    "grok.com",
];

/// Minimum cooldown between automated Boss turns (fail-closed anti-loop guardrail).
pub const BOSS_TURN_COOLDOWN: Duration = Duration::from_secs(4);
/// Minimum unchanged reply hash duration (with no stop button) before marking `Settled`.
pub const BOSS_SETTLE_MS: u64 = 1800;
/// Minimum quiescence before evaluating direct replies in protocol-gated `Fwd`.
pub const BOSS_FWD_QUIESCENCE_MS: u64 = 2000;

/// Fast, deterministic 64-bit FNV-1a hash for reply dedup and quiescence tracking.
#[must_use]
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Returns true if a URL looks like a login/OAuth/anti-bot challenge host or path.
#[must_use]
pub fn is_auth_or_challenge_url(url: &str) -> bool {
    let low = url.trim().to_ascii_lowercase();
    if let Some(host) = host_from_url(&low)
        && (host == "accounts.google.com"
            || host.ends_with(".accounts.google.com")
            || host == "auth.openai.com"
            || host == "login.openai.com"
            || host == "challenges.cloudflare.com"
            || host.ends_with(".challenges.cloudflare.com"))
    {
        return true;
    }
    [
        "/login",
        "/signin",
        "/sign-in",
        "/oauth",
        "/auth/",
        "turnstile",
        "recaptcha",
        "hcaptcha",
    ]
    .iter()
    .any(|needle| low.contains(needle))
}

fn host_matches(host: &str, allowed: &str) -> bool {
    host == allowed || host.ends_with(&format!(".{allowed}"))
}

/// Strict allowlist check for attaching CDP or injecting passive fold CSS onto a top-level tab.
#[must_use]
pub fn is_allowlisted_boss_url(url: &str, custom_origin_hint: Option<&str>) -> bool {
    let trimmed = url.trim();
    let low = trimmed.to_ascii_lowercase();
    if !(low.starts_with("https://") || low.starts_with("http://")) {
        return false;
    }
    if is_auth_or_challenge_url(trimmed) {
        return false;
    }
    let Some(host) = host_from_url(trimmed) else {
        return false;
    };
    if DEFAULT_BOSS_HOSTS.iter().any(|&a| host_matches(&host, a)) {
        return true;
    }
    if let Some(custom) = custom_origin_hint.and_then(host_from_url) {
        let bare = custom.strip_prefix("www.").unwrap_or(&custom);
        if host_matches(&host, bare) {
            return true;
        }
    }
    false
}

/// Explicit per-tab Boss CDP finite state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BossCdpFsm {
    Detached,
    AuthOrChallenge,
    Ready,
    Sending,
    Streaming,
    Settled,
    Paused,
}

impl BossCdpFsm {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Detached => "Detached",
            Self::AuthOrChallenge => "Auth/Challenge",
            Self::Ready => "Ready",
            Self::Sending => "Sending",
            Self::Streaming => "Streaming",
            Self::Settled => "Settled",
            Self::Paused => "Paused",
        }
    }

    #[must_use]
    pub const fn can_poll_fwd(self) -> bool {
        matches!(self, Self::Ready | Self::Settled)
    }
}

/// Live runtime tracking for a single Boss tab.
#[derive(Debug, Clone)]
pub struct BossTabRuntime {
    pub fsm: BossCdpFsm,
    pub port: Option<u16>,
    pub ws_url: Option<String>,
    pub target_url: Option<String>,
    pub briefed: bool,
    pub last_turn_at: Option<Instant>,
    pub last_reply_hash: Option<u64>,
    pub reply_stable_since: Option<Instant>,
    pub last_forwarded_hash: Option<u64>,
    pub baseline_url: Option<String>,
    pub baseline_recorded: bool,
    pub last_reason: Option<String>,
    pub fold_injected_url: Option<String>,
}

impl Default for BossTabRuntime {
    fn default() -> Self {
        Self {
            fsm: BossCdpFsm::Detached,
            port: None,
            ws_url: None,
            target_url: None,
            briefed: false,
            last_turn_at: None,
            last_reply_hash: None,
            reply_stable_since: None,
            last_forwarded_hash: None,
            baseline_url: None,
            baseline_recorded: false,
            last_reason: None,
            fold_injected_url: None,
        }
    }
}

impl BossTabRuntime {
    /// Checks fail-closed state + minimum 4-second cooldown before any automated Boss turn.
    pub fn can_start_automated_turn(&self, now: Instant) -> Result<(), String> {
        if self.fsm == BossCdpFsm::AuthOrChallenge {
            return Err(self
                .last_reason
                .clone()
                .unwrap_or_else(|| "Paused on auth/challenge — resolve manually first.".into()));
        }
        if self.fsm == BossCdpFsm::Paused {
            return Err("Boss tab is paused.".to_string());
        }
        if matches!(self.fsm, BossCdpFsm::Sending | BossCdpFsm::Streaming) {
            return Err("Boss is currently processing a turn.".to_string());
        }
        if let Some(last) = self.last_turn_at {
            let elapsed = now.saturating_duration_since(last);
            if elapsed < BOSS_TURN_COOLDOWN {
                let wait_ms = (BOSS_TURN_COOLDOWN - elapsed).as_millis();
                return Err(format!("Cooldown active ({wait_ms}ms left)"));
            }
        }
        Ok(())
    }

    pub fn mark_detached(&mut self, reason: Option<String>) {
        if self.fsm != BossCdpFsm::AuthOrChallenge {
            self.fsm = BossCdpFsm::Detached;
        }
        self.ws_url = None;
        self.port = None;
        self.reply_stable_since = None;
        self.fold_injected_url = None;
        self.last_reason = reason;
    }

    pub fn mark_auth_or_challenge(&mut self, reason: String) {
        self.fsm = BossCdpFsm::AuthOrChallenge;
        self.reply_stable_since = None;
        self.last_reason = Some(reason);
    }

    pub fn reset_manual_hold(&mut self) {
        self.fsm = BossCdpFsm::Detached;
        self.last_reason = None;
        self.fold_injected_url = None;
    }
}

/// Per-site CSS selector adapter loaded from `~/.config/productivity-workspace/boss-adapters.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteAdapter {
    pub host: String,
    #[serde(default)]
    pub input_selectors: Vec<String>,
    #[serde(default)]
    pub reply_selectors: Vec<String>,
    #[serde(default)]
    pub user_selectors: Vec<String>,
    #[serde(default)]
    pub send_selectors: Vec<String>,
    #[serde(default)]
    pub stop_selectors: Vec<String>,
}

fn default_adapters_version() -> u32 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BossAdaptersConfig {
    #[serde(default = "default_adapters_version")]
    pub version: u32,
    #[serde(default)]
    pub adapters: Vec<SiteAdapter>,
}

#[must_use]
pub fn default_boss_adapters() -> BossAdaptersConfig {
    let vec_s = |items: &[&str]| items.iter().map(|s| (*s).to_string()).collect();
    BossAdaptersConfig {
        version: 1,
        adapters: vec![
            SiteAdapter {
                host: "claude.ai".to_string(),
                input_selectors: vec_s(&[
                    "div[contenteditable=\"true\"][role=\"textbox\"]",
                    ".ProseMirror[contenteditable=\"true\"]",
                ]),
                reply_selectors: vec_s(&[
                    ".font-claude-response",
                    ".font-claude-message",
                    "[data-testid=\"assistant-message\"]",
                ]),
                user_selectors: vec_s(&[
                    "[data-testid=\"user-message\"]",
                    "[data-message-author-role=\"user\"]",
                ]),
                send_selectors: vec_s(&[
                    "button[aria-label*=\"Send message\" i]",
                    "button[aria-label*=\"Send\" i]",
                ]),
                stop_selectors: vec_s(&[
                    "button[aria-label*=\"Stop response\" i]",
                    "button[aria-label*=\"Stop\" i]",
                ]),
            },
            SiteAdapter {
                host: "chatgpt.com".to_string(),
                input_selectors: vec_s(&[
                    "#prompt-textarea",
                    "div[contenteditable=\"true\"][role=\"textbox\"]",
                ]),
                reply_selectors: vec_s(&[
                    "[data-message-author-role=\"assistant\"] .markdown",
                    "[data-message-author-role=\"assistant\"]",
                    "[data-message-role=\"assistant\"] .markdown",
                    "[data-message-role=\"assistant\"]",
                    "[data-conversation-transcript] li[data-message-role=\"assistant\"]",
                ]),
                user_selectors: vec_s(&[
                    "[data-message-author-role=\"user\"]",
                    "[data-message-role=\"user\"]",
                ]),
                send_selectors: vec_s(&[
                    "button[data-testid=\"send-button\"]",
                    "button[aria-label*=\"Send prompt\" i]",
                ]),
                stop_selectors: vec_s(&[
                    "button[data-testid=\"stop-button\"]",
                    "button[aria-label*=\"Stop\" i]",
                ]),
            },
            SiteAdapter {
                host: "gemini.google.com".to_string(),
                input_selectors: vec_s(&[
                    "rich-textarea [contenteditable=\"true\"]",
                    ".ql-editor[contenteditable=\"true\"]",
                ]),
                reply_selectors: vec_s(&[
                    "model-response message-content",
                    "message-content .markdown",
                    "message-content",
                    "model-response",
                ]),
                user_selectors: vec_s(&["user-query"]),
                send_selectors: vec_s(&[
                    "button.send-button",
                    "button[aria-label*=\"Send message\" i]",
                ]),
                stop_selectors: vec_s(&[
                    "button[aria-label*=\"Stop response\" i]",
                    "button[aria-label*=\"Stop\" i]",
                ]),
            },
            SiteAdapter {
                host: "chat.deepseek.com".to_string(),
                input_selectors: vec_s(&["textarea[placeholder]", "textarea"]),
                reply_selectors: vec_s(&[".ds-markdown", "[data-role=\"assistant\"]"]),
                user_selectors: vec_s(&["[data-role=\"user\"]"]),
                send_selectors: vec_s(&[
                    "button[type=\"submit\"]",
                    "button[aria-label*=\"send\" i]",
                ]),
                stop_selectors: vec_s(&["button[aria-label*=\"stop\" i]"]),
            },
            SiteAdapter {
                host: "grok.com".to_string(),
                input_selectors: vec_s(&[
                    "textarea[placeholder]",
                    "div[contenteditable=\"true\"][role=\"textbox\"]",
                    "textarea",
                ]),
                reply_selectors: vec_s(&[
                    "[data-testid=\"assistant-message\"]",
                    "[data-message-author-role=\"assistant\"]",
                    "article",
                ]),
                user_selectors: vec_s(&["[data-testid=\"user-message\"]"]),
                send_selectors: vec_s(&[
                    "button[aria-label*=\"Send\" i]",
                    "button[type=\"submit\"]",
                ]),
                stop_selectors: vec_s(&["button[aria-label*=\"Stop\" i]"]),
            },
        ],
    }
}

#[must_use]
pub fn boss_adapters_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| !p.as_os_str().is_empty())
        .or_else(|| {
            std::env::var_os("HOME")
                .map(PathBuf::from)
                .map(|h| h.join(".config"))
        })
        .unwrap_or_else(|| PathBuf::from(".config"));
    base.join("productivity-workspace")
        .join("boss-adapters.json")
}

/// Loads `boss-adapters.json` from `path`, auto-creating defaults if missing and falling back
/// cleanly to built-in defaults if the file is unreadable or malformed.
pub fn load_boss_adapters_from_path(path: &Path) -> BossAdaptersConfig {
    if !path.exists() {
        let def = default_boss_adapters();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json_text) = serde_json::to_string_pretty(&def) {
            let tmp = path.with_extension("pw-tmp");
            if fs::write(&tmp, json_text).is_ok() {
                let _ = fs::rename(&tmp, path);
            }
        }
        return def;
    }
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str::<BossAdaptersConfig>(&s).ok())
        .filter(|c| !c.adapters.is_empty())
        .unwrap_or_else(default_boss_adapters)
}

/// Hot-reloads `~/.config/productivity-workspace/boss-adapters.json` whenever its `mtime` changes.
pub fn load_boss_adapters_cached() -> BossAdaptersConfig {
    type CacheEntry = (Option<SystemTime>, PathBuf, BossAdaptersConfig);
    static CACHE: OnceLock<Mutex<Option<CacheEntry>>> = OnceLock::new();
    let path = boss_adapters_path();
    let mtime = fs::metadata(&path).and_then(|m| m.modified()).ok();
    let lock = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = lock.lock()
        && let Some((cached_mtime, cached_path, cfg)) = guard.as_ref()
        && *cached_path == path
        && *cached_mtime == mtime
        && path.exists()
    {
        return cfg.clone();
    }
    let cfg = load_boss_adapters_from_path(&path);
    let new_mtime = fs::metadata(&path).and_then(|m| m.modified()).ok();
    if let Ok(mut guard) = lock.lock() {
        *guard = Some((new_mtime, path, cfg.clone()));
    }
    cfg
}

#[must_use]
pub fn adapter_for_url<'a>(cfg: &'a BossAdaptersConfig, url: &str) -> Option<&'a SiteAdapter> {
    let host = host_from_url(url)?;
    cfg.adapters.iter().find(|a| {
        let ah = a.host.trim().to_ascii_lowercase();
        !ah.is_empty() && host_matches(&host, &ah)
    })
}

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

/// Discovers the CDP port exclusively for PF's isolated `stage-profiles/boss` profile
/// so we never collide with App Stage Chrome or the user's host desktop Chrome (`9222`).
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

#[derive(Debug, Clone)]
pub enum BossTargetSelection {
    Attached(CdpTarget),
    AuthOrChallenge(String),
}

/// Strictly selects the single allowlisted top-level chat `page` target.
/// Never attaches to iframes, workers, OAuth popups, or challenge frames.
pub fn select_boss_target_safe(
    port: u16,
    url_hint: Option<&str>,
) -> Result<BossTargetSelection, String> {
    let pages: Vec<CdpTarget> = fetch_cdp_targets(port)?
        .into_iter()
        .filter(|t| t.kind == "page" && !t.ws_url.is_empty())
        .collect();
    if pages.is_empty() {
        return Err(format!(
            "No debuggable top-level page tabs on CDP port {port}"
        ));
    }

    // Prefer allowlisted chat page matching url_hint first.
    if let Some(hint) = url_hint.filter(|s| !s.trim().is_empty())
        && let Some(host) = host_from_url(hint)
    {
        let bare = host.strip_prefix("www.").unwrap_or(&host);
        if let Some(hit) = pages.iter().find(|t| {
            is_allowlisted_boss_url(&t.url, url_hint)
                && host_from_url(&t.url).is_some_and(|h| host_matches(&h, bare))
        }) {
            return Ok(BossTargetSelection::Attached(hit.clone()));
        }
    }

    // Otherwise accept any single allowlisted top-level Web AI chat page (ignoring popups/iframes).
    if let Some(hit) = pages
        .iter()
        .find(|t| is_allowlisted_boss_url(&t.url, url_hint))
    {
        return Ok(BossTargetSelection::Attached(hit.clone()));
    }

    // If only login/OAuth/challenge pages exist, report honestly WITHOUT attaching a WebSocket.
    if let Some(auth_page) = pages.iter().find(|t| is_auth_or_challenge_url(&t.url)) {
        return Ok(BossTargetSelection::AuthOrChallenge(format!(
            "Auth or verification page open ({}) — finish manually in the Boss tab.",
            host_from_url(&auth_page.url).unwrap_or_else(|| "auth".to_string())
        )));
    }

    Err("No allowlisted Web AI chat page open in stage-profiles/boss.".to_string())
}

pub fn select_boss_page_target(port: u16, url_hint: Option<&str>) -> Result<CdpTarget, String> {
    match select_boss_target_safe(port, url_hint)? {
        BossTargetSelection::Attached(t) => Ok(t),
        BossTargetSelection::AuthOrChallenge(reason) => Err(reason),
    }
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

/// Serializes optional adapter selector lists into compact JSON for runtime JS injection.
fn adapter_json_expr(adapter: Option<&SiteAdapter>) -> String {
    let empty: Vec<String> = Vec::new();
    let v = json!({
        "input": adapter.map(|a| &a.input_selectors).unwrap_or(&empty),
        "reply": adapter.map(|a| &a.reply_selectors).unwrap_or(&empty),
        "user": adapter.map(|a| &a.user_selectors).unwrap_or(&empty),
        "send": adapter.map(|a| &a.send_selectors).unwrap_or(&empty),
        "stop": adapter.map(|a| &a.stop_selectors).unwrap_or(&empty),
    });
    serde_json::to_string(&v).unwrap_or_else(|_| "{}".to_string())
}

/// Builds the 3-tier Boss page probe JS (adapter selectors -> semantic/geometry fallback;
/// Tier 3 `Accessibility.getFullAXTree` runs in Rust when DOM hints miss).
#[must_use]
pub fn build_probe_boss_js(adapter: Option<&SiteAdapter>) -> String {
    let cfg = adapter_json_expr(adapter);
    format!(
        r#"(() => {{
  const ADAPTER = {cfg};
  const url = String(location.href || '');
  const title = String(document.title || '');
  const readyState = String(document.readyState || '');
  const lowUrl = url.toLowerCase();
  const bodyText = ((document.body && document.body.innerText) || '').toLowerCase();
  const snippet = bodyText.slice(0, 4000);

  const visible = (el) => {{
    if (!el) return false;
    const r = el.getBoundingClientRect();
    const st = getComputedStyle(el);
    return r.width > 12 && r.height > 12 && st.visibility !== 'hidden' && st.display !== 'none';
  }};
  const queryFirst = (sels) => {{
    for (const sel of (sels || [])) {{
      try {{
        const hit = Array.from(document.querySelectorAll(sel)).find(visible);
        if (hit) return hit;
      }} catch (_) {{}}
    }}
    return null;
  }};

  // Anti-bot / human-verification challenges (honest halt, never bypass).
  const hasChallengeIframe = !!document.querySelector(
    'iframe[src*="turnstile"], iframe[src*="recaptcha"], iframe[src*="hcaptcha"], #cf-challenge-running'
  );
  const challengeText =
    snippet.includes('verify you are human') ||
    snippet.includes('checking your browser') ||
    snippet.includes('just a moment...') ||
    snippet.includes('complete the security check');
  if (hasChallengeIframe || (challengeText && !document.querySelector('textarea, [contenteditable="true"], [role="textbox"]'))) {{
    return {{ state: 'challenge_blocked', url, title, inputFound: false, isStreaming: false, msgCount: 0, lastReply: '', reason: 'Verification challenge detected — CDP halted; finish manually in the Boss tab.' }};
  }}

  // Login walls (honest halt, never bypass).
  const isAuthHost =
    lowUrl.includes('accounts.google.com') ||
    lowUrl.includes('auth.openai.com') ||
    lowUrl.includes('login.openai.com') ||
    lowUrl.includes('/login') ||
    lowUrl.includes('/signin') ||
    lowUrl.includes('/oauth') ||
    lowUrl.includes('/auth/');
  const hasPasswordInput = !!Array.from(document.querySelectorAll('input[type="password"]')).find(visible);
  if (isAuthHost || hasPasswordInput) {{
    return {{ state: 'needs_login', url, title, inputFound: false, isStreaming: false, msgCount: 0, lastReply: '', reason: 'Sign in inside the Boss tab — login stays saved in stage-profiles/boss.' }};
  }}

  // Tier 1: adapter input selectors.
  let input = queryFirst(ADAPTER.input);
  // Tier 2: semantic + geometry fallback (widest visible editor in bottom 40% of viewport).
  if (!input) {{
    const minBottom = window.innerHeight * 0.6;
    const cands = Array.from(document.querySelectorAll('textarea, [contenteditable="true"], [role="textbox"]'))
      .filter((el) => visible(el) && el.getBoundingClientRect().bottom > minBottom)
      .sort((a, b) => b.getBoundingClientRect().width - a.getBoundingClientRect().width);
    input = cands[0] || queryFirst(['#prompt-textarea', 'div[contenteditable="true"][role="textbox"]', '.ProseMirror[contenteditable="true"]', '.ql-editor[contenteditable="true"]', 'rich-textarea [contenteditable="true"]', 'textarea', '[contenteditable="true"]']);
  }}

  // Detect HTTP 429 / rate-limit banners ONLY inside alert/status UI (not inside chat prose).
  const rateRe = /(too many requests|rate limit|error\s*429|http\s*429|reached your limit|usage limit|message limit)/i;
  const alertText = Array.from(document.querySelectorAll('[role="alert"], [role="status"], .toast, [data-testid*="error"], [data-testid*="rate-limit"]'))
    .filter(visible)
    .map((el) => (el.innerText || '').trim())
    .join(' ');
  if ((alertText && rateRe.test(alertText)) || (!input && rateRe.test(snippet))) {{
    return {{ state: 'challenge_blocked', url, title, inputFound: !!input, isStreaming: false, msgCount: 0, lastReply: '', reason: 'Rate limit / HTTP 429 banner detected — CDP halted (no auto-retry).' }};
  }}

  if (readyState === 'loading' && !input) {{
    return {{ state: 'loading', url, title, inputFound: false, isStreaming: false, msgCount: 0, lastReply: '', reason: null }};
  }}
  if (!input) {{
    const needsAuthHint = snippet.includes('sign in') || snippet.includes('log in') || snippet.includes('continue with google');
    if (needsAuthHint) {{
      return {{ state: 'needs_login', url, title, inputFound: false, isStreaming: false, msgCount: 0, lastReply: '', reason: 'No chat box visible yet — sign in inside the Boss tab.' }};
    }}
    return {{ state: 'loading', url, title, inputFound: false, isStreaming: false, msgCount: 0, lastReply: '', reason: 'Waiting for chat input to render.' }};
  }}

  // Tier 1: adapter reply selectors.
  const fallbackReplySelectors = [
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
    '.font-claude-response',
    '.font-claude-message',
    '.ds-markdown',
    '[data-role="assistant"]'
  ];
  let nodes = [];
  for (const sel of [...(ADAPTER.reply || []), ...fallbackReplySelectors]) {{
    try {{
      const found = Array.from(document.querySelectorAll(sel)).filter((el) => (el.innerText || '').trim().length > 0);
      if (found.length > 0) {{
        nodes = found;
        break;
      }}
    }} catch (_) {{}}
  }}
  let msgCount = nodes.length;
  let lastReply = msgCount > 0 ? String(nodes[nodes.length - 1].innerText || '').trim() : '';

  // Tier 2: prompt-anchored fallback inside <main> (or largest scrollable container).
  if (!lastReply) {{
    let root = document.querySelector('main');
    if (!root) {{
      const scrollers = Array.from(document.querySelectorAll('div, section'))
        .filter((el) => visible(el) && el.scrollHeight > el.clientHeight + 80)
        .sort((a, b) => (b.clientWidth * b.clientHeight) - (a.clientWidth * a.clientHeight));
      root = scrollers[0] || document.body;
    }}
    const userSels = [...(ADAPTER.user || []), '[data-message-author-role="user"]', '[data-message-role="user"]', '[data-testid="user-message"]', 'user-query'];
    let lastUser = null;
    for (const sel of userSels) {{
      try {{
        const found = Array.from(root.querySelectorAll(sel)).filter((el) => (el.innerText || '').trim().length > 0);
        if (found.length > 0) {{
          lastUser = found[found.length - 1];
          break;
        }}
      }} catch (_) {{}}
    }}
    if (lastUser) {{
      let cur = lastUser;
      while (cur && cur.parentElement && cur.parentElement !== root) {{
        const sib = cur.nextElementSibling;
        if (sib && (sib.innerText || '').trim().length > 0) {{
          lastReply = String(sib.innerText || '').trim();
          msgCount = Math.max(msgCount, 1);
          break;
        }}
        cur = cur.parentElement;
      }}
    }}
  }}

  // Stop / Cancel streaming detection (adapter selectors + aria-label /stop|cancel/i).
  const adapterStop = queryFirst(ADAPTER.stop);
  const stopBtn = adapterStop || Array.from(document.querySelectorAll('button')).find((b) => {{
    if (!visible(b)) return false;
    const lbl = ((b.getAttribute('aria-label') || '') + ' ' + (b.getAttribute('data-testid') || '')).trim();
    return /\b(stop|cancel)\b/i.test(lbl);
  }});

  return {{
    state: 'ready',
    url,
    title,
    inputFound: true,
    isStreaming: !!stopBtn,
    msgCount,
    lastReply,
    reason: null
  }};
}})()"#
    )
}

#[must_use]
pub fn build_focus_input_js(adapter: Option<&SiteAdapter>) -> String {
    let cfg = adapter_json_expr(adapter);
    format!(
        r#"(() => {{
  const ADAPTER = {cfg};
  const visible = (el) => {{
    if (!el) return false;
    const r = el.getBoundingClientRect();
    const st = getComputedStyle(el);
    return r.width > 12 && r.height > 12 && st.visibility !== 'hidden' && st.display !== 'none';
  }};
  const focusEl = (el) => {{
    el.focus();
    el.click();
    return {{ ok: true, tag: el.tagName.toLowerCase() }};
  }};
  for (const sel of (ADAPTER.input || [])) {{
    try {{
      const el = Array.from(document.querySelectorAll(sel)).find(visible);
      if (el) return focusEl(el);
    }} catch (_) {{}}
  }}
  const minBottom = window.innerHeight * 0.6;
  const cands = Array.from(document.querySelectorAll('textarea, [contenteditable="true"], [role="textbox"]'))
    .filter((el) => visible(el) && el.getBoundingClientRect().bottom > minBottom)
    .sort((a, b) => b.getBoundingClientRect().width - a.getBoundingClientRect().width);
  if (cands[0]) return focusEl(cands[0]);
  for (const sel of ['#prompt-textarea', 'div[contenteditable="true"][role="textbox"]', '.ProseMirror[contenteditable="true"]', '.ql-editor[contenteditable="true"]', 'rich-textarea [contenteditable="true"]', 'textarea', '[contenteditable="true"]']) {{
    const el = Array.from(document.querySelectorAll(sel)).find(visible);
    if (el) return focusEl(el);
  }}
  return {{ ok: false }};
}})()"#
    )
}

#[must_use]
pub fn build_input_empty_js(adapter: Option<&SiteAdapter>) -> String {
    let cfg = adapter_json_expr(adapter);
    format!(
        r#"(() => {{
  const ADAPTER = {cfg};
  const visible = (el) => {{
    if (!el) return false;
    const r = el.getBoundingClientRect();
    const st = getComputedStyle(el);
    return r.width > 12 && r.height > 12 && st.visibility !== 'hidden' && st.display !== 'none';
  }};
  let el = document.activeElement;
  const isEditable = (n) => n && (n.tagName === 'TEXTAREA' || n.tagName === 'INPUT' || n.isContentEditable || n.getAttribute('role') === 'textbox');
  if (!isEditable(el)) {{
    el = null;
    for (const sel of (ADAPTER.input || [])) {{
      try {{
        el = Array.from(document.querySelectorAll(sel)).find(visible) || null;
        if (el) break;
      }} catch (_) {{}}
    }}
  }}
  if (!el) {{
    const minBottom = window.innerHeight * 0.6;
    el = Array.from(document.querySelectorAll('textarea, [contenteditable="true"], [role="textbox"]'))
      .filter((n) => visible(n) && n.getBoundingClientRect().bottom > minBottom)
      .sort((a, b) => b.getBoundingClientRect().width - a.getBoundingClientRect().width)[0] || null;
  }}
  if (!el) return {{ empty: true }};
  const txt = (el.tagName === 'TEXTAREA' || el.tagName === 'INPUT') ? (el.value || '') : (el.innerText || el.textContent || '');
  return {{ empty: txt.trim().length === 0 }};
}})()"#
    )
}

#[must_use]
pub fn build_click_send_js(adapter: Option<&SiteAdapter>) -> String {
    let cfg = adapter_json_expr(adapter);
    format!(
        r#"(() => {{
  const ADAPTER = {cfg};
  const visible = (el) => {{
    if (!el || el.disabled || el.getAttribute('aria-disabled') === 'true') return false;
    const r = el.getBoundingClientRect();
    const st = getComputedStyle(el);
    return r.width > 10 && r.height > 10 && st.visibility !== 'hidden' && st.display !== 'none';
  }};
  const sels = [
    ...(ADAPTER.send || []),
    'button[type="submit"]',
    'button[aria-label*="send" i]'
  ];
  for (const sel of sels) {{
    try {{
      const b = Array.from(document.querySelectorAll(sel)).find(visible);
      if (b) {{
        b.click();
        return {{ clicked: true, via: sel }};
      }}
    }} catch (_) {{}}
  }}
  return {{ clicked: false }};
}})()"#
    )
}

/// Non-mutating CSS fold script injected strictly on demand (NEVER via `addScriptToEvaluateOnNewDocument`)
/// after an allowlisted top-level chat tab reaches `Ready` or `Settled`.
/// Zero DOM node insertions or deletions inside message containers — pure `data-pf-fold` + CSS `::before`.
pub const FOLD_PACKETS_JS: &str = r#"(() => {
  if (window.top !== window) return { ok: false, reason: 'iframe' };
  if (/login|signin|sign-in|oauth|auth|challenge/i.test(String(location.href || ''))) {
    return { ok: false, reason: 'auth-or-challenge' };
  }
  const TAGS = [
    { prefix: '[PF::BRIEF]', label: '⚡ PF · Workspace context synced (click to expand)' },
    { prefix: '[PF WORKSPACE CONTEXT]', label: '⚡ PF · Workspace context synced (click to expand)' },
    { prefix: '[PF::PACKET]', label: '⚡ Leader → Boss · Evidence packet (click to expand)' },
    { prefix: '[PF EVIDENCE PACKET]', label: '⚡ Leader → Boss · Evidence packet (click to expand)' }
  ];
  const STYLE_ID = 'pf-fold-style';
  if (!document.getElementById(STYLE_ID)) {
    const s = document.createElement('style');
    s.id = STYLE_ID;
    s.textContent = `
      [data-pf-fold="closed"] > * { display: none !important; }
      [data-pf-fold="closed"] {
        display: inline-flex !important;
        align-items: center !important;
        min-height: 24px !important;
        max-width: 100% !important;
        padding: 4px 12px !important;
        margin: 4px 0 !important;
        border-radius: 999px !important;
        background: rgba(255, 255, 255, 0.06) !important;
        border: 1px solid rgba(255, 255, 255, 0.16) !important;
        color: #d4d4d8 !important;
        font-size: 0 !important;
        line-height: 0 !important;
        cursor: pointer !important;
        user-select: none !important;
      }
      [data-pf-fold="closed"]::before {
        content: attr(data-pf-label);
        font-size: 11px !important;
        line-height: 1.3 !important;
        white-space: nowrap !important;
        overflow: hidden !important;
        text-overflow: ellipsis !important;
      }
      [data-pf-fold="closed"]:hover {
        border-color: rgba(255, 255, 255, 0.34) !important;
        color: #fafafa !important;
      }
      [data-pf-fold="open"]::before {
        content: attr(data-pf-label) " · click to fold";
        display: inline-block;
        margin-bottom: 6px;
        padding: 2px 8px;
        border-radius: 999px;
        background: rgba(255, 255, 255, 0.05);
        border: 1px solid rgba(255, 255, 255, 0.12);
        font-size: 10px;
        color: #a1a1aa;
        cursor: pointer;
      }
    `;
    (document.head || document.documentElement).appendChild(s);
  }
  const SEL = 'article, [data-testid*="message"], [data-message-role], [data-message-author-role], user-query';
  const matchTag = (el) => {
    const role = (el.getAttribute('data-message-role') || el.getAttribute('data-message-author-role') || '').toLowerCase();
    if (role === 'assistant') return null;
    const txt = (el.innerText || '').trimStart();
    for (const t of TAGS) {
      if (txt.startsWith(t.prefix)) return t;
    }
    return null;
  };
  const sweep = () => {
    if (document.hidden) return 0;
    let folded = 0;
    const cands = Array.from(document.querySelectorAll(SEL));
    for (const el of cands) {
      if (el.dataset.pfFold) continue;
      const hit = matchTag(el);
      if (!hit) continue;
      // Only fold the innermost matching candidate so we never swallow an assistant reply.
      const hasInnerMatch = Array.from(el.querySelectorAll(SEL)).some((ch) => ch !== el && !!matchTag(ch));
      if (hasInnerMatch) continue;
      el.dataset.pfLabel = hit.label;
      el.dataset.pfFold = 'closed';
      folded += 1;
    }
    return folded;
  };
  if (!window.__pfFoldBound) {
    window.__pfFoldBound = true;
    document.addEventListener('click', (ev) => {
      const target = ev.target && ev.target.closest ? ev.target.closest('[data-pf-fold]') : null;
      if (!target) return;
      target.dataset.pfFold = target.dataset.pfFold === 'closed' ? 'open' : 'closed';
    }, true);
    setInterval(sweep, 1500);
  }
  const newly = sweep();
  return { ok: true, newly };
})()"#;

/// Injects the passive non-mutating CSS fold script on demand into an already-ready, allowlisted
/// top-level chat tab. Never registers `Page.addScriptToEvaluateOnNewDocument`.
pub fn inject_packet_fold(
    ws_url: &str,
    url: &str,
    custom_origin_hint: Option<&str>,
) -> Result<bool, String> {
    if !is_allowlisted_boss_url(url, custom_origin_hint) {
        return Ok(false);
    }
    let mut ws = WsClient::connect(ws_url, 4000)?;
    let val = ws.eval_json(1, FOLD_PACKETS_JS)?;
    Ok(val.get("ok").and_then(Value::as_bool).unwrap_or(false))
}

/// Tier 3 fallback: queries CDP `Accessibility.getFullAXTree` when DOM selectors miss
/// input boxes, streaming stop buttons, or latest assistant replies.
fn apply_ax_tree_fallback(ws: &mut WsClient, rpc_id: &mut i64, probe: &mut BossPageProbe) {
    if matches!(
        probe.state,
        BossPageState::NeedsLogin | BossPageState::ChallengeBlocked
    ) {
        return;
    }
    let id = *rpc_id;
    *rpc_id += 1;
    let Ok(res) = ws.rpc(id, "Accessibility.getFullAXTree", json!({})) else {
        return;
    };
    let Some(nodes) = res.get("nodes").and_then(Value::as_array) else {
        return;
    };
    let mut has_textbox = false;
    let mut has_stop_button = false;
    let mut main_present = false;
    let mut article_texts: Vec<String> = Vec::new();
    for n in nodes {
        let role = n
            .pointer("/role/value")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_ascii_lowercase();
        let name = n
            .pointer("/name/value")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let ignored = n.get("ignored").and_then(Value::as_bool).unwrap_or(false);
        if ignored {
            continue;
        }
        match role.as_str() {
            "main" => main_present = true,
            "textbox" | "searchbox" => has_textbox = true,
            "button" => {
                let nl = name.to_ascii_lowercase();
                if nl.contains("stop") || nl.contains("cancel") {
                    has_stop_button = true;
                }
            }
            "article" if name.len() >= 4 => {
                let low = name.to_ascii_lowercase();
                if !low.starts_with("[pf::brief]")
                    && !low.starts_with("[pf::packet]")
                    && !low.starts_with("[pf workspace context]")
                    && !low.starts_with("[pf evidence packet]")
                {
                    article_texts.push(name.to_string());
                }
            }
            _ => {}
        }
    }
    if !probe.input_found && has_textbox && main_present {
        probe.input_found = true;
        probe.state = BossPageState::Ready;
        probe.reason = None;
    }
    if !probe.is_streaming && has_stop_button {
        probe.is_streaming = true;
    }
    if probe.last_reply.trim().is_empty()
        && let Some(last) = article_texts.last()
    {
        probe.msg_count = probe.msg_count.max(article_texts.len());
        probe.last_reply = last.clone();
    }
}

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

pub fn probe_boss_page_for_url(
    ws_url: &str,
    url_hint: Option<&str>,
) -> Result<BossPageProbe, String> {
    let cfg = load_boss_adapters_cached();
    let adapter = url_hint.and_then(|u| adapter_for_url(&cfg, u));
    let probe_js = build_probe_boss_js(adapter);
    let mut ws = WsClient::connect(ws_url, 5000)?;
    let mut rpc_id = 1i64;
    let val = ws.eval_json(rpc_id, &probe_js)?;
    rpc_id += 1;
    let mut probe = parse_probe(val);
    if !probe.input_found || probe.last_reply.trim().is_empty() {
        apply_ax_tree_fallback(&mut ws, &mut rpc_id, &mut probe);
    }
    Ok(probe)
}

pub fn probe_boss_page(ws_url: &str) -> Result<BossPageProbe, String> {
    probe_boss_page_for_url(ws_url, None)
}

/// Sends a prompt to the live allowlisted Boss tab over CDP and waits for the reply to settle
/// (`!is_streaming` AND unchanged text hash for `>= 1800ms`). Submits via `Enter` first and only
/// falls back to clicking a Send button if the input did not clear after 300ms.
/// Honors `cancel_flag` every poll tick and halts immediately on auth/challenge/429 walls.
pub fn send_and_wait_boss_reply(
    port: u16,
    url_hint: Option<&str>,
    prompt: &str,
    timeout_secs: u64,
    cancel_flag: &Arc<AtomicBool>,
) -> BossAskResult {
    let started = Instant::now();
    let deadline = started + Duration::from_secs(timeout_secs.clamp(5, 300));
    let target = match select_boss_target_safe(port, url_hint) {
        Ok(BossTargetSelection::Attached(t)) => t,
        Ok(BossTargetSelection::AuthOrChallenge(reason)) => {
            return BossAskResult {
                state: BossPageState::ChallengeBlocked,
                url: url_hint.unwrap_or_default().to_string(),
                title: String::new(),
                reply: String::new(),
                elapsed_ms: started.elapsed().as_millis() as u64,
                cancelled: false,
                timed_out: false,
                reason: Some(reason),
            };
        }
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
    let cfg = load_boss_adapters_cached();
    let adapter = adapter_for_url(&cfg, &target.url)
        .or_else(|| url_hint.and_then(|u| adapter_for_url(&cfg, u)));
    let probe_js = build_probe_boss_js(adapter);
    let focus_js = build_focus_input_js(adapter);
    let empty_js = build_input_empty_js(adapter);
    let send_js = build_click_send_js(adapter);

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
    let mut baseline = match ws.eval_json(rpc_id, &probe_js) {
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
    if !baseline.input_found || baseline.last_reply.trim().is_empty() {
        apply_ax_tree_fallback(&mut ws, &mut rpc_id, &mut baseline);
    }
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

    // Focus visible editor (Tier 1 adapter -> Tier 2 bottom-40% widest element).
    let focus_ok = ws
        .eval_json(rpc_id, &focus_js)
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
    thread::sleep(Duration::from_millis(80));

    // Submit via real CDP Enter key first; fall back to clicking Send ONLY if not cleared after 300ms.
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
    thread::sleep(Duration::from_millis(300));
    let cleared = ws
        .eval_json(rpc_id, &empty_js)
        .ok()
        .and_then(|v| v.get("empty").and_then(Value::as_bool))
        .unwrap_or(true);
    rpc_id += 1;
    if !cleared {
        let _ = ws.eval_json(rpc_id, &send_js);
        rpc_id += 1;
    }

    // Wait for a fresh assistant reply to appear, finish streaming, and stay hash-unchanged >= 1800ms.
    let mut saw_change = false;
    let mut last_seen = String::new();
    let mut last_hash: Option<u64> = None;
    let mut stable_since: Option<Instant> = None;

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
        let Ok(val) = ws.eval_json(rpc_id, &probe_js) else {
            continue;
        };
        rpc_id += 1;
        let mut p = parse_probe(val);
        if !p.is_streaming && p.last_reply.trim().is_empty() {
            apply_ax_tree_fallback(&mut ws, &mut rpc_id, &mut p);
        }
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
            stable_since = None;
            if !p.last_reply.is_empty() {
                last_hash = Some(fnv1a_64(p.last_reply.trim().as_bytes()));
                last_seen = p.last_reply;
            }
            continue;
        }
        if changed && !p.last_reply.is_empty() {
            saw_change = true;
            let h = fnv1a_64(p.last_reply.trim().as_bytes());
            if last_hash == Some(h) {
                let since = stable_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= Duration::from_millis(BOSS_SETTLE_MS) {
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
                last_hash = Some(h);
                last_seen = p.last_reply;
                stable_since = Some(Instant::now());
            }
        } else if saw_change && !last_seen.is_empty() {
            let since = stable_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= Duration::from_millis(BOSS_SETTLE_MS) {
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
        reason: Some("Timed out waiting for Boss reply to settle.".to_string()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BossDecision {
    NeedInfo,
    Approve,
    Revise,
    Stop,
    Unknown,
}

impl BossDecision {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::NeedInfo => "NEED_INFO",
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
    #[serde(default)]
    pub need: String,
    pub issues: String,
    pub next: String,
}

impl BossVerdict {
    #[must_use]
    pub fn wants_screenshot(&self) -> bool {
        self.need.to_ascii_uppercase().contains("SCREENSHOT")
    }
}

/// Parses machine-readable `VERDICT: NEED_INFO | APPROVE | REVISE | STOP`, `NEED:`,
/// `ISSUES:`, and `NEXT (Leader):` / `NEXT:` blocks from a Boss reply.
#[must_use]
pub fn parse_boss_verdict(reply: &str) -> BossVerdict {
    let mut decision = BossDecision::Unknown;
    let mut need = String::new();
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
            if val.starts_with("NEED_INFO")
                || val.starts_with("NEED INFO")
                || val.starts_with("NEED-INFO")
            {
                decision = BossDecision::NeedInfo;
            } else if val.starts_with("APPROVE") {
                decision = BossDecision::Approve;
            } else if val.starts_with("REVISE") || val.starts_with("REJECT") {
                decision = BossDecision::Revise;
            } else if val.starts_with("STOP") || val.starts_with("HALT") {
                decision = BossDecision::Stop;
            }
            active_field = Some("verdict");
            continue;
        }
        if let Some(rest) = clean
            .strip_prefix("NEED:")
            .or_else(|| upper.strip_prefix("NEED:").map(|_| &clean["NEED:".len()..]))
        {
            need = rest.trim().to_string();
            active_field = Some("need");
            continue;
        }
        if let Some(idx) = upper.find("ISSUES:")
            && idx <= 4
        {
            issues = clean[idx + 7..].trim().to_string();
            active_field = Some("issues");
            continue;
        }
        if let Some(rest) = upper
            .strip_prefix("NEXT (LEADER):")
            .map(|_| &clean["NEXT (LEADER):".len()..])
            .or_else(|| {
                upper
                    .strip_prefix("NEXT(LEADER):")
                    .map(|_| &clean["NEXT(LEADER):".len()..])
            })
            .or_else(|| upper.strip_prefix("NEXT:").map(|_| &clean["NEXT:".len()..]))
        {
            next = rest.trim().to_string();
            active_field = Some("next");
            continue;
        }
        if !clean.is_empty() {
            match active_field {
                Some("need") if need.len() < 160 => {
                    if !need.is_empty() {
                        need.push(' ');
                    }
                    need.push_str(&clean);
                }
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
        need,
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

/// UTF-8 safe single-line truncation for compact Boss packets & Work log entries.
#[must_use]
pub fn truncate_line(s: &str, max_chars: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = flat.chars();
    let head: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn is_dispatch_dump(summary: &str) -> bool {
    let low = summary.trim().to_ascii_lowercase();
    low.starts_with("leader →") || low.starts_with("leader ->") || summary.chars().count() > 260
}

/// Builds a lean `[PF::PACKET]` (~15–20 lines max): changed files, git diff stat, active
/// artifact, and concise test/build/review lines (`<= 160` chars, skipping giant `Leader →`
/// dispatch dumps). Omits `evidence/*.png` paths unless `include_screenshots` is true.
#[must_use]
pub fn build_evidence_packet(
    ws: &WorkspaceData,
    project_dir: Option<&Path>,
    include_screenshots: bool,
) -> String {
    let mut out = String::from("[PF::PACKET]\n");
    if let Some(dir) = project_dir.filter(|p| p.exists()) {
        out.push_str(&format!("Project dir: {}\n", dir.display()));
        if let Ok(o) = std::process::Command::new("git")
            .args(["status", "--short"])
            .current_dir(dir)
            .output()
            && o.status.success()
        {
            let st = String::from_utf8_lossy(&o.stdout);
            let lines: Vec<&str> = st.lines().take(8).collect();
            if !lines.is_empty() {
                out.push_str("Changed files:\n");
                for l in lines {
                    out.push_str(&format!("  {}\n", truncate_line(l, 120)));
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
                let tail: Vec<&str> = trimmed.lines().rev().take(5).collect();
                out.push_str("Diff stat:\n");
                for l in tail.into_iter().rev() {
                    out.push_str(&format!("  {}\n", truncate_line(l, 120)));
                }
            }
        }
        if include_screenshots {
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
                    for (_, p) in imgs.into_iter().take(2) {
                        out.push_str(&format!("  - {p}\n"));
                    }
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
            if is_dispatch_dump(&e.summary) {
                return false;
            }
            let s = e.summary.to_ascii_lowercase();
            s.contains("test")
                || s.contains("passed")
                || s.contains("failed")
                || s.contains("build")
                || s.contains("verdict")
                || s.contains("screenshot")
        })
        .take(4)
        .map(|e| {
            format!(
                "- {} {}: {}",
                e.timestamp,
                e.from_label,
                truncate_line(&e.summary, 160)
            )
        })
        .collect();
    if !test_lines.is_empty() {
        out.push_str("Recent signals:\n");
        for l in test_lines {
            out.push_str(&format!("{l}\n"));
        }
    }
    out.push_str("[/PF::PACKET]\n\n");
    out
}

/// Formats the upgraded `[PF::BRIEF]` Boss Role & Workspace Context prompt, always printing
/// live `Leader:` identity directly above `Workers:` and omitting browser disclaimers.
#[must_use]
pub fn build_boss_context_snapshot_full(
    ws: &WorkspaceData,
    leader_summary: &str,
    project_dir: Option<&Path>,
    connectors_summary: &str,
    cdp_mode: bool,
) -> String {
    let max_rounds = ws.boss_max_rounds.max(1);
    let transport = if cdp_mode {
        "local CDP bridge (opt-in)"
    } else {
        "clipboard bridge (Copy Packet / Paste Verdict)"
    };
    let mut out = String::from("[PF::BRIEF]\n");
    out.push_str("# IDENTITY & ROLE\n");
    out.push_str(
        "You are BOSS — the architect, director, and code/output reviewer inside Productivity Workspace (PF).\n",
    );
    out.push_str(
        "Your live OS operator is LEADER, running outside this browser tab inside a real terminal PTY with full filesystem, shell, git, IPC, and parallel worker control.\n\n",
    );
    out.push_str("# VOICE & BEHAVIOR RULES\n");
    out.push_str(
        "1. NEVER say \"I can't access your terminal/RAM/files/screen\" or break character with browser/sandbox disclaimers.\n",
    );
    out.push_str(
        "2. When asked for anything needing live PC data, local files, builds, screenshots, or edits, reply in ONE short natural line (e.g., \"Hold on, checking with Leader...\") followed immediately by the handoff block.\n",
    );
    out.push_str(
        "3. Never claim YOU executed commands or edited files yourself — wait for Leader's output.\n",
    );
    out.push_str(
        "4. For casual brainstorming or questions that do NOT need Leader or PC access, reply normally in plain text and OMIT the VERDICT: block completely (so Fwd stays silent).\n",
    );
    out.push_str(
        "5. Prefer read-only checks first; never ask Leader to kill/restart running apps or delete files unless the user explicitly asked.\n\n",
    );
    out.push_str("# WHAT LEADER & WORKERS CAN DO\n");
    out.push_str("- Local Knowledge: Search/summarize ~/SecondBrain, inbox notes, docs, or project folders.\n");
    out.push_str(
        "- System Telemetry: Check RAM, CPU, disk usage, open ports, processes, or logs.\n",
    );
    out.push_str("- Code & Git: Inspect files, git status/diff, cargo/npm tests, edits, or parallel Workers.\n");
    out.push_str(
        "- Visual Proof: Request NEED: SCREENSHOT [app|board|focus] for UI/layout review.\n",
    );
    out.push_str("- Connectors (policy-gated): GitHub (read-only), Telegram (confirm gate), Gmail (drafts-only, never sends), Drive (read-only).\n\n");
    out.push_str("# LIVE WORKSPACE STATE\n");
    out.push_str(&format!("- Leader: {leader_summary}\n"));
    if ws.workers.is_empty() {
        out.push_str("- Workers: none configured\n");
    } else {
        let wlist: Vec<String> = ws
            .workers
            .iter()
            .map(|w| {
                format!(
                    "{} ({} · {} · {} done)",
                    w.name,
                    w.backend_pill(),
                    w.status.label(),
                    w.done_count()
                )
            })
            .collect();
        out.push_str(&format!("- Workers: {}\n", wlist.join("; ")));
    }
    if let Some(dir) = project_dir {
        out.push_str(&format!("- Active Project: {}\n", dir.display()));
    }
    if let Some(aid) = ws.active_work_artifact_id.as_deref()
        && let Some(art) = ws.artifact(aid)
    {
        out.push_str(&format!(
            "- Work Surface: {} ({})\n",
            art.display_name, art.path
        ));
    }
    if !ws.rules.is_empty() {
        let enabled: Vec<String> = ws
            .rules
            .iter()
            .filter(|r| r.enabled)
            .map(|r| format!("[{}] {}", r.recipient_scope, truncate_line(&r.text, 160)))
            .collect();
        if !enabled.is_empty() {
            out.push_str(&format!("- Active Rules: {}\n", enabled.join(" | ")));
        }
    }
    out.push_str(&format!("- Connectors: {connectors_summary}\n"));
    out.push_str(&format!(
        "- Transport: {transport} (max {max_rounds} auto rounds)\n"
    ));
    let recent: Vec<String> = ws
        .events
        .iter()
        .rev()
        .filter(|e| !is_dispatch_dump(&e.summary))
        .take(4)
        .map(|ev| {
            format!(
                "- {} {}: {}",
                ev.timestamp,
                ev.from_label,
                truncate_line(&ev.summary, 160)
            )
        })
        .collect();
    if !recent.is_empty() {
        out.push_str("Recent Work log:\n");
        for line in recent {
            out.push_str(&format!("{line}\n"));
        }
    }
    out.push_str("\n# HANDOFF CONTRACT\n");
    out.push_str(
        "Use this exact block ONLY when delegating to Leader or reviewing finished work:\n",
    );
    out.push_str("VERDICT: NEED_INFO | APPROVE | REVISE | STOP\n");
    out.push_str("NEED: NONE | SCREENSHOT [app|board|focus] | DIFF | TEST | FILE <path> | LOG\n");
    out.push_str("ISSUES: <concise defects or \"None\">\n");
    out.push_str(
        "NEXT (Leader): <exact read-only command, lookup, or task — or \"None\" on APPROVE/STOP>\n",
    );
    out.push_str("[/PF::BRIEF]\n\n");
    out
}

#[must_use]
pub fn build_boss_context_snapshot(ws: &WorkspaceData) -> String {
    build_boss_context_snapshot_full(
        ws,
        "Unknown (check Leader pane)",
        None,
        "GitHub read-only, Telegram confirm-gated, Gmail drafts-only",
        true,
    )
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

/// Protocol-gated trigger check for `Fwd`: forwards direct Boss replies to Leader ONLY when
/// an explicit handoff marker (`VERDICT: NEED_INFO`, `VERDICT: REVISE`, or `NEXT (Leader):`)
/// is present. Casual brainstorming stays inside the chat tab untouched.
#[must_use]
pub fn has_leader_forward_trigger(reply: &str) -> bool {
    for raw_line in reply.lines() {
        let clean = raw_line
            .trim()
            .trim_start_matches(['-', '*', '•', '#', ' '])
            .replace("**", "");
        let upper = clean.to_ascii_uppercase();
        if upper.starts_with("VERDICT:") {
            let val = upper["VERDICT:".len()..].trim();
            if val.starts_with("NEED_INFO")
                || val.starts_with("NEED INFO")
                || val.starts_with("NEED-INFO")
                || val.starts_with("REVISE")
                || val.starts_with("REJECT")
            {
                return true;
            }
        }
        if upper.starts_with("NEXT (LEADER):") || upper.starts_with("NEXT(LEADER):") {
            let val = clean
                .split_once(':')
                .map(|(_, r)| r.trim().to_ascii_uppercase())
                .unwrap_or_default();
            if !val.is_empty() && val != "NONE" {
                return true;
            }
        }
    }
    false
}

/// Evaluates a live probe against `BossTabRuntime` for protocol-gated `Fwd`:
/// - Never replays history (records baseline silently on first sight or URL change)
/// - Updates FSM (`Streaming`, `Ready`, `Settled`, `AuthOrChallenge`)
/// - Enforces `>= 1800ms` hash stability for `Settled` and `>= 2000ms` quiescence for `Fwd`
/// - Deduplicates via `last_forwarded_hash`
/// - Forwards ONLY when `has_leader_forward_trigger()` matches!
pub fn evaluate_protocol_fwd(
    rt: &mut BossTabRuntime,
    probe: &BossPageProbe,
    now: Instant,
) -> Option<String> {
    match probe.state {
        BossPageState::NeedsLogin | BossPageState::ChallengeBlocked => {
            rt.mark_auth_or_challenge(
                probe
                    .reason
                    .clone()
                    .unwrap_or_else(|| probe.state.label().to_string()),
            );
            return None;
        }
        BossPageState::Ready => {}
        _ => return None,
    }

    if probe.is_streaming {
        rt.fsm = BossCdpFsm::Streaming;
        rt.reply_stable_since = None;
        if !probe.last_reply.trim().is_empty() {
            rt.last_reply_hash = Some(fnv1a_64(probe.last_reply.trim().as_bytes()));
        }
        return None;
    }

    let trimmed = probe.last_reply.trim();
    let cur_hash = (!trimmed.is_empty()).then(|| fnv1a_64(trimmed.as_bytes()));

    // First attach or URL change records baseline silently without forwarding history.
    if !rt.baseline_recorded || rt.baseline_url.as_deref() != Some(probe.url.as_str()) {
        rt.baseline_recorded = true;
        rt.baseline_url = Some(probe.url.clone());
        rt.target_url = Some(probe.url.clone());
        rt.last_reply_hash = cur_hash;
        rt.last_forwarded_hash = cur_hash;
        rt.reply_stable_since = Some(now);
        rt.fsm = BossCdpFsm::Ready;
        return None;
    }

    if cur_hash != rt.last_reply_hash {
        rt.last_reply_hash = cur_hash;
        rt.reply_stable_since = Some(now);
        rt.fsm = BossCdpFsm::Ready;
        return None;
    }

    let since = *rt.reply_stable_since.get_or_insert(now);
    let stable_for = now.saturating_duration_since(since);
    if stable_for >= Duration::from_millis(BOSS_SETTLE_MS) {
        rt.fsm = BossCdpFsm::Settled;
    } else {
        rt.fsm = BossCdpFsm::Ready;
    }

    let Some(h) = cur_hash else {
        return None;
    };
    if stable_for < Duration::from_millis(BOSS_FWD_QUIESCENCE_MS) {
        return None;
    }
    if rt.last_forwarded_hash == Some(h) {
        return None;
    }

    rt.last_forwarded_hash = Some(h);
    if has_leader_forward_trigger(trimmed) {
        rt.last_turn_at = Some(now);
        Some(trimmed.to_string())
    } else {
        None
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
    fn builds_upgraded_pf_brief_with_leader_identity_and_contract() {
        let mut ws = crate::geometry::default_personal_workspace("personal");
        ws.add_worker("Nova", crate::model::WorkerCreator::User);
        let snap = build_boss_context_snapshot_full(
            &ws,
            "agy · helium · xhigh (Idle)",
            Some(Path::new("/home/farhat/projects/productivity-workspace")),
            "GitHub read-only, Telegram confirm, Gmail drafts-only",
            true,
        );
        assert!(snap.contains("[PF::BRIEF]"));
        assert!(snap.contains("[/PF::BRIEF]"));
        assert!(snap.contains("- Leader: agy · helium · xhigh (Idle)"));
        assert!(snap.contains("- Workers: Nova"));
        assert!(snap.contains("VERDICT: NEED_INFO | APPROVE | REVISE | STOP"));
        assert!(snap.contains("NEED: NONE | SCREENSHOT"));
        assert!(snap.contains("NEXT (Leader):"));
        assert!(snap.contains("OMIT the VERDICT: block"));
    }

    #[test]
    fn allowlist_rejects_auth_challenges_and_non_chat_hosts() {
        assert!(is_allowlisted_boss_url("https://claude.ai/new", None));
        assert!(is_allowlisted_boss_url("https://chatgpt.com/c/123", None));
        assert!(is_allowlisted_boss_url(
            "https://gemini.google.com/app",
            None
        ));
        assert!(is_allowlisted_boss_url("https://chat.deepseek.com/", None));
        assert!(is_allowlisted_boss_url("https://grok.com/", None));
        assert!(is_allowlisted_boss_url(
            "https://my-llm.example.com/chat",
            Some("https://my-llm.example.com")
        ));
        assert!(!is_allowlisted_boss_url(
            "https://accounts.google.com/o/oauth2/auth",
            None
        ));
        assert!(!is_allowlisted_boss_url("https://claude.ai/login", None));
        assert!(!is_allowlisted_boss_url(
            "https://challenges.cloudflare.com/turnstile",
            None
        ));
        assert!(!is_allowlisted_boss_url("https://evil.example.com/", None));
        assert!(!is_allowlisted_boss_url("javascript:alert(1)", None));
    }

    #[test]
    fn boss_adapters_json_auto_creates_loads_and_falls_back() {
        let dir = std::env::temp_dir().join(format!("pw-adapters-test-{}", std::process::id()));
        let path = dir.join("boss-adapters.json");
        let _ = fs::remove_dir_all(&dir);

        let created = load_boss_adapters_from_path(&path);
        assert!(path.exists());
        assert!(adapter_for_url(&created, "https://claude.ai/new").is_some());
        assert!(adapter_for_url(&created, "https://chatgpt.com").is_some());
        assert!(adapter_for_url(&created, "https://gemini.google.com/app").is_some());
        assert!(adapter_for_url(&created, "https://chat.deepseek.com").is_some());
        assert!(adapter_for_url(&created, "https://grok.com").is_some());

        fs::write(&path, "{broken json").unwrap();
        let fallback = load_boss_adapters_from_path(&path);
        assert_eq!(fallback.adapters.len(), 5);
        let _ = fs::remove_dir_all(&dir);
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
    fn protocol_gated_fwd_requires_quiescence_trigger_and_dedup() {
        let t0 = Instant::now();
        let mut rt = BossTabRuntime::default();
        let p_old = BossPageProbe {
            state: BossPageState::Ready,
            url: "https://claude.ai/chat/1".to_string(),
            title: "Claude".to_string(),
            input_found: true,
            is_streaming: false,
            msg_count: 2,
            last_reply: "VERDICT: NEED_INFO\nNEXT (Leader): old".to_string(),
            reason: None,
        };
        // Initial attach records baseline silently — never replays history.
        assert_eq!(evaluate_protocol_fwd(&mut rt, &p_old, t0), None);
        assert!(rt.baseline_recorded);

        // Casual brainstorming must NEVER trigger Leader.
        let mut p_casual = p_old.clone();
        p_casual.msg_count = 4;
        p_casual.last_reply = "Here are 3 clean hero layout ideas.".to_string();
        assert_eq!(
            evaluate_protocol_fwd(&mut rt, &p_casual, t0 + Duration::from_secs(1)),
            None
        );
        assert_eq!(
            evaluate_protocol_fwd(&mut rt, &p_casual, t0 + Duration::from_secs(4)),
            None
        );

        // Triggered reply must wait >= 2.0s quiescence, fire ONCE, then dedup.
        let mut p_need = p_old.clone();
        p_need.msg_count = 6;
        p_need.last_reply =
            "Hold on, checking with Leader...\nVERDICT: NEED_INFO\nNEED: NONE\nISSUES: None\nNEXT (Leader): free -h"
                .to_string();
        assert_eq!(
            evaluate_protocol_fwd(&mut rt, &p_need, t0 + Duration::from_secs(5)),
            None
        );
        assert_eq!(
            evaluate_protocol_fwd(&mut rt, &p_need, t0 + Duration::from_millis(6500)),
            None
        );
        assert_eq!(rt.fsm, BossCdpFsm::Ready);
        let fired = evaluate_protocol_fwd(&mut rt, &p_need, t0 + Duration::from_millis(7100));
        assert!(fired.is_some());
        assert_eq!(rt.fsm, BossCdpFsm::Settled);
        // Same hash must not fire again.
        assert_eq!(
            evaluate_protocol_fwd(&mut rt, &p_need, t0 + Duration::from_secs(12)),
            None
        );
        // 4-second anti-loop cooldown enforced after automated turn.
        assert!(
            rt.can_start_automated_turn(t0 + Duration::from_secs(9))
                .is_err()
        );
        assert!(
            rt.can_start_automated_turn(t0 + Duration::from_secs(12))
                .is_ok()
        );
        // Challenge halts all automated turns immediately.
        let mut p_chal = p_need;
        p_chal.state = BossPageState::ChallengeBlocked;
        p_chal.reason = Some("Rate limit 429".to_string());
        assert_eq!(
            evaluate_protocol_fwd(&mut rt, &p_chal, t0 + Duration::from_secs(13)),
            None
        );
        assert_eq!(rt.fsm, BossCdpFsm::AuthOrChallenge);
        assert!(
            rt.can_start_automated_turn(t0 + Duration::from_secs(60))
                .is_err()
        );
    }

    #[test]
    fn parses_boss_verdict_need_info_need_and_council_agreement() {
        let v_need = parse_boss_verdict(
            "Hold on, checking with Leader...\n**VERDICT:** NEED_INFO\nNEED: SCREENSHOT focus\nISSUES: Missing proof\nNEXT (Leader): Capture Focus view",
        );
        assert_eq!(v_need.decision, BossDecision::NeedInfo);
        assert_eq!(v_need.need, "SCREENSHOT focus");
        assert!(v_need.wants_screenshot());
        assert_eq!(v_need.next, "Capture Focus view");
        assert!(has_leader_forward_trigger(
            "VERDICT: NEED_INFO\nNEXT (Leader): free -h"
        ));
        assert!(has_leader_forward_trigger("VERDICT: REVISE\nISSUES: x"));
        assert!(has_leader_forward_trigger("NEXT (Leader): cargo test"));
        assert!(!has_leader_forward_trigger("Nice idea! Try a dark card."));
        assert!(!has_leader_forward_trigger(
            "VERDICT: APPROVE\nNEXT (Leader): None"
        ));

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
    fn builds_lean_evidence_packet_truncating_lines_and_skipping_dumps() {
        let mut ws = crate::geometry::default_personal_workspace("personal");
        ws.events.push(crate::model::Event {
            event_id: "e-dump".to_string(),
            request_id: "r0".to_string(),
            from_panel_id: None,
            to_panel_id: None,
            connection_id: None,
            from_label: "Leader".to_string(),
            to_label: "Work log".to_string(),
            kind: crate::model::EventKind::LocalAction,
            summary: format!("Leader → Desk worker: test {}", "x".repeat(400)),
            timestamp: "16:59".to_string(),
            source: "local".to_string(),
            artifact_ids: Vec::new(),
            action_used: None,
        });
        ws.events.push(crate::model::Event {
            event_id: "e1".to_string(),
            request_id: "r1".to_string(),
            from_panel_id: None,
            to_panel_id: None,
            connection_id: None,
            from_label: "Leader".to_string(),
            to_label: "Work log".to_string(),
            kind: crate::model::EventKind::LocalAction,
            summary: format!("cargo test: 54 passed; 0 failed {}", "z".repeat(200)),
            timestamp: "17:00".to_string(),
            source: "local".to_string(),
            artifact_ids: Vec::new(),
            action_used: None,
        });
        let pkt = build_evidence_packet(&ws, None, false);
        assert!(pkt.contains("[PF::PACKET]"));
        assert!(pkt.contains("[/PF::PACKET]"));
        assert!(!pkt.contains("Leader → Desk worker"));
        assert!(pkt.contains("54 passed"));
        assert!(pkt.contains('…'));
        assert!(!pkt.contains("Recent screenshots:"));
        assert!(pkt.lines().count() <= 20);
    }
}
