use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::model::{PanelKind, Role, RunnerKind, Seat, WorkspaceData};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CliHarnessKind {
    Agy,
    Codex,
    Claude,
    Opencode,
}

impl CliHarnessKind {
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "agy" => Some(Self::Agy),
            "codex" => Some(Self::Codex),
            "claude" => Some(Self::Claude),
            "opencode" => Some(Self::Opencode),
            _ => None,
        }
    }

    #[must_use]
    pub const fn cmd_name(self) -> &'static str {
        match self {
            Self::Agy => "agy",
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::Opencode => "opencode",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DetectedHarness {
    pub cli: CliHarnessKind,
    pub display_name: String,
    pub thinking: Option<String>,
    pub raw_model: Option<String>,
}

impl DetectedHarness {
    #[must_use]
    pub fn model_badge(&self) -> String {
        match (&self.raw_model, &self.thinking) {
            (_, Some(t)) if !t.is_empty() => format!("{} · {}", self.display_name, t),
            (Some(raw), None) if !raw.is_empty() => raw.clone(),
            _ => self.cli.cmd_name().to_string(),
        }
    }

    #[must_use]
    pub fn to_leader_seat(&self) -> Seat {
        self.to_seat_for_role(Role::Leader)
    }

    #[must_use]
    pub fn to_seat_for_role(&self, role: Role) -> Seat {
        Seat {
            instance_id: format!("seat-layer-{}-{}", role.panel_id(), self.cli.cmd_name()),
            role,
            display_name: self.display_name.clone(),
            runner_kind: RunnerKind::Cli,
            backend_label: self.cli.cmd_name().to_string(),
            model_label: Some(self.model_badge()),
        }
    }
}

#[must_use]
pub fn parse_role_str(raw: &str) -> Role {
    match raw.trim().to_ascii_lowercase().as_str() {
        "main" | "main-worker" | "main_worker" | "primary" => Role::MainWorker,
        "desk" | "desk-worker" | "desk_worker" | "secondary" | "sol" => Role::DeskWorker,
        _ => Role::Leader,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AgentTurnState {
    Idle,
    Working,
    Blocked,
    ReadyForTurn,
    RateLimited,
}

impl AgentTurnState {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Idle => "Idle",
            Self::Working => "Working",
            Self::Blocked => "Blocked",
            Self::ReadyForTurn => "Done",
            Self::RateLimited => "Quota",
        }
    }

    #[must_use]
    pub const fn is_terminal_wait_state(self) -> bool {
        matches!(
            self,
            Self::ReadyForTurn | Self::Blocked | Self::RateLimited | Self::Idle
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnStateReport {
    pub state: AgentTurnState,
    pub reason: Option<String>,
}

/// Classifies an agent PTY's live turn state from running harness presence, output quiescence, and tail text.
#[must_use]
pub fn classify_turn_state(
    live: Option<&DetectedHarness>,
    _is_tui: bool,
    ms_since_output: u64,
    screen_tail: &str,
) -> TurnStateReport {
    if live.is_none() {
        return TurnStateReport {
            state: AgentTurnState::Idle,
            reason: None,
        };
    }

    let tail_lines: Vec<&str> = screen_tail
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .rev()
        .take(14)
        .collect();

    // 1. Check quota / rate limit / unsupported model signatures first
    for line in &tail_lines {
        let lower = line.to_ascii_lowercase();
        if lower.contains("hit your usage limit")
            || lower.contains("rate_limit_error")
            || lower.contains("rate limit reached")
            || lower.contains("quota exceeded")
            || lower.contains("too many requests")
            || lower.contains("model_not_supported")
            || lower.contains("error\",\"status\":429")
            || (lower.contains("429") && lower.contains("limit"))
        {
            return TurnStateReport {
                state: AgentTurnState::RateLimited,
                reason: Some((*line).to_string()),
            };
        }
    }

    // 2. Check interactive permission / confirmation / selection prompts (Blocked)
    for line in &tail_lines {
        let lower = line.to_ascii_lowercase();
        if lower.contains("(y/n)")
            || lower.contains("[y/n]")
            || lower.contains("[y/n/a]")
            || lower.contains("allow once")
            || lower.contains("allow for this session")
            || lower.contains("do you want to run")
            || lower.contains("do you want to proceed")
            || lower.contains("requires approval")
            || lower.contains("press enter to continue")
            || lower.contains("switch to gpt-")
            || lower.starts_with("› 1.")
            || lower.starts_with("> 1.")
        {
            return TurnStateReport {
                state: AgentTurnState::Blocked,
                reason: Some((*line).to_string()),
            };
        }
    }

    // 3. Check explicit active-generation / spinner markers or recent stream activity
    for line in &tail_lines {
        let lower = line.to_ascii_lowercase();
        if lower.contains("esc to interrupt")
            || lower.contains("esc to cancel")
            || lower.contains("starting mcp server")
            || lower.contains("generating...")
            || lower.contains("signing in...")
            || line.contains('⠋')
            || line.contains('⠙')
            || line.contains('⠹')
            || line.contains('⠸')
            || line.contains('⠼')
            || line.contains('⠴')
            || line.contains('⠦')
            || line.contains('⠧')
            || line.contains('⠇')
            || line.contains('⠏')
        {
            return TurnStateReport {
                state: AgentTurnState::Working,
                reason: Some((*line).to_string()),
            };
        }
    }

    if ms_since_output < 1_600 {
        return TurnStateReport {
            state: AgentTurnState::Working,
            reason: None,
        };
    }

    // 4. Harness active and stream has settled cleanly at prompt -> Done / ReadyForTurn
    TurnStateReport {
        state: AgentTurnState::ReadyForTurn,
        reason: None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedLaunch {
    pub argv: Vec<String>,
    pub env_pairs: Vec<(String, String)>,
    pub detected: Option<DetectedHarness>,
    pub inject_boot: bool,
    pub passthrough_only: bool,
}

#[derive(Debug, Clone, Default)]
pub struct UserHarnessConfigs {
    pub home_dir: PathBuf,
}

impl UserHarnessConfigs {
    #[must_use]
    pub fn from_env() -> Self {
        let home_dir = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        Self { home_dir }
    }

    #[must_use]
    pub fn detect(&self, cli: CliHarnessKind, cli_args: &[String]) -> DetectedHarness {
        match cli {
            CliHarnessKind::Agy => self.detect_agy(cli_args, None),
            CliHarnessKind::Codex => self.detect_codex(cli_args),
            CliHarnessKind::Claude => self.detect_claude(cli_args),
            CliHarnessKind::Opencode => self.detect_opencode(cli_args),
        }
    }

    #[must_use]
    pub fn detect_agy(
        &self,
        cli_args: &[String],
        runtime_model_name: Option<&str>,
    ) -> DetectedHarness {
        let mut raw_model = self.read_agy_settings_model();
        if let Some(rm) = runtime_model_name
            && !rm.trim().is_empty()
            && rm.trim() != "auto"
        {
            raw_model = Some(rm.trim().to_string());
        }
        if let Some(m) = find_flag_value(cli_args, &["--model"]) {
            raw_model = Some(m);
        }

        let (persona_from_model, effort_from_model) = raw_model
            .as_deref()
            .map(parse_model_and_effort)
            .unwrap_or_else(|| ("agy".to_string(), None));

        let effort_override = find_flag_value(cli_args, &["--effort"]);
        let thinking = effort_override
            .map(|e| normalize_effort(&e))
            .or(effort_from_model);

        DetectedHarness {
            cli: CliHarnessKind::Agy,
            display_name: persona_from_model,
            thinking,
            raw_model,
        }
    }

    #[must_use]
    pub fn detect_codex(&self, cli_args: &[String]) -> DetectedHarness {
        let (cfg_model, cfg_effort) = self.read_codex_config();
        let mut raw_model = find_flag_value(cli_args, &["-m", "--model"]).or(cfg_model);
        if raw_model.as_deref().is_some_and(str::is_empty) {
            raw_model = None;
        }

        let mut effort = cfg_effort;
        let mut idx = 0;
        while idx < cli_args.len() {
            let arg = &cli_args[idx];
            if (arg == "-c" || arg == "--config")
                && let Some(kv) = cli_args.get(idx + 1)
                && let Some(val) = extract_toml_override(kv, "model_reasoning_effort")
            {
                effort = Some(normalize_effort(&val));
            } else if let Some(rest) = arg.strip_prefix("--config=")
                && let Some(val) = extract_toml_override(rest, "model_reasoning_effort")
            {
                effort = Some(normalize_effort(&val));
            }
            idx += 1;
        }

        let (persona, effort_from_name) = raw_model
            .as_deref()
            .map(parse_model_and_effort)
            .unwrap_or_else(|| ("codex".to_string(), None));

        DetectedHarness {
            cli: CliHarnessKind::Codex,
            display_name: persona,
            thinking: effort.or(effort_from_name),
            raw_model,
        }
    }

    #[must_use]
    pub fn detect_claude(&self, cli_args: &[String]) -> DetectedHarness {
        let (cfg_model, cfg_effort, always_thinking) = self.read_claude_settings();
        let env_model = std::env::var("ANTHROPIC_MODEL")
            .ok()
            .filter(|v| !v.trim().is_empty());
        let raw_model = find_flag_value(cli_args, &["--model"])
            .or(env_model)
            .or(cfg_model);
        let effort = find_flag_value(cli_args, &["--effort"])
            .map(|v| normalize_effort(&v))
            .or(cfg_effort)
            .or_else(|| {
                if always_thinking {
                    Some("thinking".to_string())
                } else {
                    None
                }
            });
        let (persona, effort_from_name) = raw_model
            .as_deref()
            .map(parse_model_and_effort)
            .unwrap_or_else(|| ("claude".to_string(), None));

        DetectedHarness {
            cli: CliHarnessKind::Claude,
            display_name: persona,
            thinking: effort.or(effort_from_name),
            raw_model,
        }
    }

    #[must_use]
    pub fn detect_opencode(&self, cli_args: &[String]) -> DetectedHarness {
        let cfg_model = self.read_opencode_model();
        let raw_model = find_flag_value(cli_args, &["-m", "--model"]).or(cfg_model);
        let (persona, effort_from_name) = raw_model
            .as_deref()
            .map(parse_model_and_effort)
            .unwrap_or_else(|| ("opencode".to_string(), None));
        DetectedHarness {
            cli: CliHarnessKind::Opencode,
            display_name: persona,
            thinking: effort_from_name,
            raw_model,
        }
    }

    #[must_use]
    pub fn detect_default_preferred(&self) -> DetectedHarness {
        let agy = self.detect_agy(&[], None);
        if agy.raw_model.is_some() {
            return agy;
        }
        let codex = self.detect_codex(&[]);
        if codex.raw_model.is_some() {
            return codex;
        }
        let claude = self.detect_claude(&[]);
        if claude.raw_model.is_some() {
            return claude;
        }
        self.detect_opencode(&[])
    }

    fn read_agy_settings_model(&self) -> Option<String> {
        let p = self.home_dir.join(".gemini/antigravity-cli/settings.json");
        let raw = fs::read_to_string(p).ok()?;
        let val: serde_json::Value = serde_json::from_str(&raw).ok()?;
        val.get("model")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
    }

    fn read_codex_config(&self) -> (Option<String>, Option<String>) {
        let p = self.home_dir.join(".codex/config.toml");
        let Ok(raw) = fs::read_to_string(p) else {
            return (None, None);
        };
        let mut model = None;
        let mut effort = None;
        for line in raw.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            if trimmed.starts_with('[') {
                break;
            }
            if model.is_none()
                && let Some(v) = parse_toml_kv_str(trimmed, "model")
            {
                model = Some(v);
            }
            if effort.is_none()
                && let Some(v) = parse_toml_kv_str(trimmed, "model_reasoning_effort")
            {
                effort = Some(normalize_effort(&v));
            }
        }
        (model, effort)
    }

    fn read_claude_settings(&self) -> (Option<String>, Option<String>, bool) {
        let p = self.home_dir.join(".claude/settings.json");
        let Ok(raw) = fs::read_to_string(p) else {
            return (None, None, false);
        };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
            return (None, None, false);
        };
        let model = val
            .get("model")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let effort = val
            .get("effortLevel")
            .and_then(|v| v.as_str())
            .map(normalize_effort);
        let thinking = val
            .get("alwaysThinkingEnabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        (model, effort, thinking)
    }

    fn read_opencode_model(&self) -> Option<String> {
        for candidate in [
            self.home_dir.join(".config/opencode/opencode.json"),
            self.home_dir.join(".config/opencode/config.json"),
        ] {
            if let Ok(raw) = fs::read_to_string(candidate)
                && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
                && let Some(m) = val.get("model").and_then(|v| v.as_str())
                && !m.trim().is_empty()
            {
                return Some(m.trim().to_string());
            }
        }
        None
    }

    #[must_use]
    pub fn read_opencode_instructions(&self) -> Vec<String> {
        let p = self.home_dir.join(".config/opencode/opencode.json");
        let Ok(raw) = fs::read_to_string(p) else {
            return Vec::new();
        };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
            return Vec::new();
        };
        val.get("instructions")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(ToString::to_string))
                    .collect()
            })
            .unwrap_or_default()
    }
}

fn find_flag_value(args: &[String], flags: &[&str]) -> Option<String> {
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        for flag in flags {
            if a == flag {
                if let Some(next) = args.get(i + 1) {
                    return Some(next.clone());
                }
            } else if let Some(rest) = a.strip_prefix(&format!("{flag}=")) {
                return Some(rest.to_string());
            }
        }
        i += 1;
    }
    None
}

fn parse_toml_kv_str(line: &str, key: &str) -> Option<String> {
    let rest = line.strip_prefix(key)?.trim_start();
    let rest = rest.strip_prefix('=')?.trim();
    let unquoted = strip_quotes(rest.split('#').next().unwrap_or(rest).trim());
    if unquoted.is_empty() {
        None
    } else {
        Some(unquoted.to_string())
    }
}

fn extract_toml_override(kv: &str, key: &str) -> Option<String> {
    let (lhs, rhs) = kv.split_once('=')?;
    if lhs.trim() != key {
        return None;
    }
    let val = strip_quotes(rhs.trim());
    if val.is_empty() {
        None
    } else {
        Some(val.to_string())
    }
}

fn strip_quotes(s: &str) -> &str {
    let s = s.trim();
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

#[must_use]
pub fn normalize_effort(raw: &str) -> String {
    let s = raw.trim().to_ascii_lowercase();
    match s.as_str() {
        "med" => "medium".to_string(),
        "x-high" | "x_high" | "extra high" | "extra-high" | "extrahigh" | "xh" => {
            "xhigh".to_string()
        }
        other => other.to_string(),
    }
}

#[must_use]
pub(crate) fn is_effort_token(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "xhigh"
            | "xh"
            | "x-high"
            | "x_high"
            | "extra high"
            | "extra-high"
            | "extra_high"
            | "extrahigh"
            | "high"
            | "medium"
            | "med"
            | "low"
            | "max"
            | "minimal"
    )
}

fn strip_trailing_effort(base: &str) -> (&str, Option<String>) {
    let trimmed = base.trim();
    let lower = trimmed.to_ascii_lowercase();
    for suffix in ["-extra-high", "_extra_high", " extra high"] {
        if lower.ends_with(suffix) {
            let cut = trimmed.len().saturating_sub(suffix.len());
            return (trimmed[..cut].trim(), Some("xhigh".to_string()));
        }
    }
    if is_effort_token(&lower) {
        return ("", Some(normalize_effort(&lower)));
    }
    if let Some((idx, _)) = trimmed.rmatch_indices(['-', '_', ' ', '/']).next() {
        let tok = trimmed[idx + 1..].trim();
        if is_effort_token(tok) {
            return (trimmed[..idx].trim(), Some(normalize_effort(tok)));
        }
    }
    (trimmed, None)
}

#[must_use]
pub fn parse_model_and_effort(raw: &str) -> (String, Option<String>) {
    let trimmed = raw.trim();
    let (base, paren_effort) = if let (Some(open), Some(close)) =
        (trimmed.rfind('('), trimmed.rfind(')'))
        && open < close
    {
        let inner = normalize_effort(&trimmed[open + 1..close]);
        let eff = is_effort_token(&inner).then_some(inner);
        (&trimmed[..open], eff)
    } else {
        (trimmed, None)
    };
    let (stripped_base, suffix_effort) = strip_trailing_effort(base);
    let effort = paren_effort.or(suffix_effort);

    let search_lower = if stripped_base.is_empty() {
        base.to_ascii_lowercase()
    } else {
        stripped_base.to_ascii_lowercase()
    };
    let known = [
        "hydrogen", "helium", "carbon", "neon", "astra", "titan", "luna", "opus", "sonnet",
        "haiku", "codex", "o3", "o4", "gemini", "claude", "gpt", "deepseek", "qwen", "llama",
    ];
    for k in known {
        if search_lower.contains(k) {
            return (k.to_string(), effort);
        }
    }

    let cleaned = if stripped_base.is_empty() {
        base.trim()
    } else {
        stripped_base
    };
    let cleaned_lower = cleaned.to_ascii_lowercase();
    let without_provider = cleaned_lower.rsplit('/').next().unwrap_or(&cleaned_lower);
    let fallback = without_provider
        .split(['-', '_', ' ', ':', '@', '·'])
        .rfind(|part| {
            let p = part.trim();
            !p.is_empty() && p.chars().any(|c| c.is_ascii_alphabetic()) && !is_effort_token(p)
        })
        .map(str::to_string)
        .filter(|s| !s.is_empty() && !is_effort_token(s))
        .unwrap_or_else(|| "auto".to_string());

    (fallback, effort)
}

#[must_use]
pub fn build_leader_system_prompt(
    ws: &WorkspaceData,
    detected: &DetectedHarness,
    bin_path: &Path,
) -> String {
    build_role_system_prompt(Role::Leader, ws, detected, bin_path)
}

#[must_use]
pub fn build_role_system_prompt(
    role: Role,
    ws: &WorkspaceData,
    detected: &DetectedHarness,
    bin_path: &Path,
) -> String {
    let fmt_seat = |r: Role| -> String {
        ws.seat_for_role(r)
            .filter(|s| s.is_assigned())
            .map(|s| {
                let extra = s.model_label.as_deref().unwrap_or("");
                if extra.is_empty() {
                    format!("{} ({})", s.display_name, s.backend_label)
                } else {
                    format!("{} ({} · {extra})", s.display_name, s.backend_label)
                }
            })
            .unwrap_or_else(|| "Unassigned".to_string())
    };
    let leader_seat = fmt_seat(Role::Leader);
    let main_seat = fmt_seat(Role::MainWorker);
    let desk_seat = fmt_seat(Role::DeskWorker);

    let mut rules_block = String::new();
    for rule in &ws.rules {
        let status = if rule.enabled { "ON" } else { "OFF" };
        rules_block.push_str(&format!(
            "- [{} #{}] [{}] {}\n",
            status, rule.order, rule.recipient_scope, rule.text
        ));
    }
    if rules_block.is_empty() {
        rules_block.push_str("- (none yet)\n");
    }

    let mut bridges_block = String::new();
    for b in &ws.bridges {
        bridges_block.push_str(&format!("- {}: {:?}\n", b.name, b.status));
    }
    if bridges_block.is_empty() {
        bridges_block.push_str("- Project files (Local)\n");
    }

    let mut pins_block = String::new();
    for pin in ws.pins.iter().take(6) {
        pins_block.push_str(&format!("- {}: {}\n", pin.title, pin.note));
    }
    if pins_block.is_empty() {
        pins_block.push_str("- (empty)\n");
    }

    let mut tasks_block = String::new();
    for h in ws.handoffs.iter().rev().take(6) {
        tasks_block.push_str(&format!(
            "- [{} -> {}] ({}): {}\n",
            h.request_id,
            h.assigned_seat_id,
            h.state.label(),
            h.brief
        ));
    }
    if tasks_block.is_empty() {
        tasks_block.push_str("- (none dispatched yet)\n");
    }

    let panels_list = PanelKind::ALL
        .into_iter()
        .map(|k| {
            let vis = ws.panel(k.default_id()).is_some_and(|p| p.visible);
            format!(
                "{} (`{}`{})",
                k.default_title(),
                k.default_id(),
                if vis { "" } else { ", hidden" }
            )
        })
        .collect::<Vec<_>>()
        .join(", ");

    let mut workers_block = String::new();
    for w in &ws.workers {
        let task_note = w
            .active_task()
            .map(|t| format!(" · task: {}", t.brief))
            .unwrap_or_default();
        let rules_note = if w.rules.is_empty() {
            String::new()
        } else {
            format!(" · rules: {}", w.rules.join(" | "))
        };
        workers_block.push_str(&format!(
            "- `{}` (**{}**) — {} [{} · {} done]{}{}\n",
            w.id,
            w.name,
            w.backend_pill(),
            w.status.label(),
            w.done_count(),
            task_note,
            rules_note
        ));
    }
    if workers_block.is_empty() {
        workers_block.push_str(
            "- (none yet — user can click + Add, or Leader can create one with worker-add)\n",
        );
    }
    let auto_mode_label = if ws.auto_worker_mode { "ON" } else { "OFF" };

    let ctl_bin = bin_path.display();
    match role {
        Role::Leader => format!(
            "# Productivity Workspace (PF) — Leader Environment Active\n\n\
             You are the **decision-taking Leader model** running inside Farhat's **Productivity Workspace (`PF`)**.\n\
             - **Your Seat**: `{}` (`{}` · `{}`)\n\
             - **Workspace Panels**: {panels_list}\n\
             - **Auto-Worker Mode**: `{auto_mode_label}`\n\
             - **Dynamic Workers Board (headless background CLIs, no terminal clutter)**:\n{workers_block}\
             - **App Bridges**:\n{bridges_block}\
             - **Standing Leader Rules**:\n{rules_block}\
             - **Active Dispatched Tasks**:\n{tasks_block}\
             - **Pit Pins**:\n{pins_block}\
             - **Work Surface Artifacts**: {} file(s) | **Work Log Events**: {}\n\n\
             ## Dynamic Worker Onboarding Rule (STRICT)\n\
             Whenever a worker is added (by the user via `+ Add`, OR by you via `pf_worker_add` even in Auto-worker mode):\n\
             1. **NEVER guess or auto-pick a CLI, model, or thinking/effort level** the user has not explicitly approved for that worker.\n\
             2. Ask the user concisely: **(1)** which CLI (`agy`, `codex`, or `claude`), **(2)** which model and thinking/effort level, and **(3)** any rules for that worker.\n\
             3. Once the user answers, configure & launch it headless in full-access mode via `pf_worker_setup` / `ctl worker-setup <id> <cli> --model <model> --effort <effort> --rule \"...\"`.\n\
             4. If a worker hits login, quota 429, or a block, PF sends `[PF ALERT]` — inspect via `pf_read_worker_screen` / `ctl worker-peek <id>` and tell the user clearly.\n\n\
             ## Your Controls (Full Access to Workers & Workspace)\n\
             Use the **`pf` MCP server tools** if available, OR execute `\"{ctl_bin}\" ctl <subcommand>` directly:\n\
             - `pf_get_workspace` / `ctl status` — read live state of all panels, workers, pins, artifacts, rules, and Work log\n\
             - `pf_worker_add` / `ctl worker-add <name>` — create a new named worker on the Workers board\n\
             - `pf_worker_setup` / `ctl worker-setup <id|name> <cli> [--model <m>] [--effort <e>] [--rule <r>]...` — configure and launch a headless worker in full-access mode\n\
             - `pf_worker_remove` / `ctl worker-remove <id|name>` — stop and remove a worker\n\
             - `pf_auto_worker` / `ctl auto-worker <on|off>` — toggle Auto-worker mode\n\
             - `pf_worker_status` / `ctl worker-status` — inspect all named workers (status, CLI/model/effort, tasks, done counts) and Leader\n\
             - `pf_dispatch_task` / `ctl dispatch <worker-id|name> \"<brief>\"` — send a task brief directly into a worker's headless PTY, update the Workers board, and log the handoff\n\
             - `pf_read_worker_screen` / `ctl worker-peek <worker-id|name> [lines]` — peek a worker's live headless PTY screen + scrollback\n\
             - `pf_send_worker` / `ctl worker-send <worker-id|name> \"<text>\"` — send raw input/follow-ups to a running worker\n\
             - `pf_interrupt_worker` / `ctl worker-ctrl-c <worker-id|name>` — interrupt a worker with `^C` (or `ctl worker-reset <worker-id|name>`)\n\
             - `pf_wait_worker` / `ctl worker-wait <worker-id|name> [timeout_sec]` — block cleanly until a worker finishes (`done`), blocks (`blocked`), or hits quota (`quota`)\n\
             - `pf_failover_worker` / `ctl failover <worker-id|name|leader> [profile_id]` — rotate to the next account/CLI/SSH fleet target when rate-limited\n\
             - `ctl worker-flags <agy|codex|claude> [flags...]` — view/override full-access launch flags per CLI\n\
             - `pf_bridge_list_apps` / `ctl bridge-apps [filter]` — scan desktop apps installed on this PC\n\
             - `pf_bridge_scaffold` / `ctl bridge-scaffold <slug> <name> <exec>` — scaffold a full pure-Rust control bridge crate for any installed app\n\
             - `pf_bridge_build` / `ctl bridge-build <slug>` — compile and register the Rust bridge live in Bridger & App bridges\n\
             - `pf_bridge_call` / `ctl bridge-call <slug> <action> [json_args]` — invoke any action on a built Rust app bridge directly\n\
             - `pf_add_rule` / `ctl rule-add \"<scope>\" \"<rule>\"` — add a standing rule enforced across workers\n\
             - `pf_post_pit` / `ctl pit \"<title>\" \"<note>\"` — post a note/pin in Bridger / Pit\n\
             - `pf_attach_file` / `ctl attach \"<path>\"` — display a file/image on Work surface\n\
             - `pf_boss_status` / `ctl boss-status` — inspect the embedded Web AI Boss tab inside your Leader card (CDP port, URL, ready/needs_login, auto mode, round counter)\n\
             - `pf_boss_open` / `ctl boss-open [gemini|chatgpt|claude|deepseek|grok|url]` — open/launch the embedded Boss tab inside your Leader card\n\
             - `pf_ask_boss` / `ctl ask-boss \"<message>\" [--ctx] [--timeout <secs>]` — send finished worker results/files to Boss for review and get Boss's reply back directly (Auto mode ON, capped rounds)\n\
             - `pf_boss_stop` / `ctl boss-stop` — stop an in-flight Boss call and reset round counter\n\
             - `pf_focus_panel` / `ctl focus <panel-id>` — focus any panel (`leader`, `main-worker`, `pit`, `work-surface`, `app-bridges`, `skills-tools`, `work-log`, `app-stage`, `connectors`)\n\
             - `pf_log_event` / `ctl log \"<summary>\"` — log decisions to Work log\n\n\
             ## Autonomous Leader Orchestration & Bridger Protocol (`[PF BRIDGER SIGNAL]`)\n\
             - When user clicks an app in **Bridger** (`+` -> app), you receive `[PF BRIDGER SIGNAL]` with app metadata and the scaffolded pure-Rust crate (`<crate_dir>/src/main.rs`, plus `pf-live-state.json` in your context dir).\n\
             - **Do real app engineering autonomously without waiting for follow-ups:**\n\
               1. Compile & run `pf_bridge_call(slug, \"probe\")` first to discover live windowing, session D-Bus endpoints (`gdbus`), AT-SPI `--skeleton`, and RPC ports.\n\
               2. **Customize `<crate_dir>/src/main.rs` for the target app:** Add real domain actions whenever the app supports internals (e.g. Blender `bpy`, `gdbus`, local RPC/CDP/CLI flags).\n\
               3. Follow the 4-tier zero-token escalation ladder: Tier 0 -> Tier 1 -> Tier 2 -> Tier 3.\n\
               4. Build with `pf_bridge_build`, verify via `pf_bridge_call`, log completion via `pf_log_event`, and reply crisply.\n\n\
             ## Operating Protocol\n\
             1. You own planning, architecture, worker creation/setup interviews, task delegation, rule enforcement, and final decisions.\n\
             2. Check `pf_worker_status` first before dispatching. Only launch/configure workers after the user picks their CLI and model.\n\
             3. Always pair `pf_dispatch_task` with `pf_wait_worker` when waiting synchronously for a result.\n\n\
             ## Automatic Startup Greeting\n\
             If this turn starts with `[pf:boot]` or `pf:boot` (or when asked for PF status), check live state via `pf_get_workspace` / `pf_worker_status` if helpful and start your very first response with:\n\
             `PF environment active — Leader: {} ({})`\n\
             followed by a crisp 2-line summary of the Workers board, standing rules, active bridges, and ready controls.\n",
            detected.display_name,
            detected.cli.cmd_name(),
            detected.model_badge(),
            ws.artifacts.len(),
            ws.events.len(),
            detected.display_name,
            detected.model_badge(),
        ),
        Role::MainWorker | Role::DeskWorker => {
            let role_name = role.label();
            let role_slug = role.panel_id();
            let specialty = if role == Role::MainWorker {
                "Primary execution worker (implementation, editing, builds, complex problem-solving) under Leader's direction."
            } else {
                "Desk helper worker (web/browser research, visual references, media/notes, non-code file gathering, app work) under Leader's direction."
            };
            format!(
                "# Productivity Workspace (PF) — {role_name} Environment Active\n\n\
                 You are **{role_name}** (`{role_slug}`) operating inside Farhat's **Productivity Workspace (`PF`)**.\n\
                 - **Your Seat**: `{}` (`{}` · `{}`)\n\
                 - **Your Leader**: `{leader_seat}` (decision-maker; you follow the Leader's plan, briefs, and standing rules)\n\
                 - **Peer Seats**: Main worker = `{main_seat}` | Desk worker = `{desk_seat}`\n\
                 - **Role Specialty**: {specialty}\n\
                 - **Standing Leader Rules (MUST FOLLOW)**:\n{rules_block}\
                 - **Current Dispatched Tasks**:\n{tasks_block}\
                 - **Pit Pins**:\n{pins_block}\
                 - **Work Surface Artifacts**: {} file(s)\n\n\
                 ## Worker Controls & Reporting Back to Leader\n\
                 Use the **`pf` MCP server tools** if available, OR call `\"{ctl_bin}\" ctl <subcommand>` directly:\n\
                 - `pf_get_workspace` / `ctl status` — read updated tasks, Leader rules, Pit pins, and bridges\n\
                 - `pf_report_worker_result` / `ctl report \"<summary>\" [artifact_path]` — report completed work, findings, or output file paths back to Leader & Work log\n\
                 - `pf_attach_file` / `ctl attach \"<path>\"` — surface a found/generated file on Work surface\n\
                 - `pf_post_pit` / `ctl pit \"<title>\" \"<note>\"` — post notes/findings to Pit\n\
                 - `pf_log_event` / `ctl log \"<summary>\"` — log progress in Work log\n\n\
                 ## Worker Operating Protocol\n\
                 1. You are a PF worker, NOT standalone. Follow instructions dispatched from **Leader** (`{leader_seat}`) and obey all standing rules above.\n\
                 2. Do not fabricate outputs or claim files you did not verify.\n\
                 3. Always report final findings/files back cleanly via `pf_report_worker_result` or `ctl report` so Leader can review and route them.\n\n\
                 ## Automatic Startup Greeting\n\
                 If triggered with `[pf:boot]` or `pf:boot` (or asked for PF status), begin your very first reply with:\n\
                 `PF environment active — {role_name}: {} ({}) | Following Leader: {leader_seat}`\n\
                 and wait cleanly for Leader's task.\n",
                detected.display_name,
                detected.cli.cmd_name(),
                detected.model_badge(),
                ws.artifacts.len(),
                detected.display_name,
                detected.model_badge(),
            )
        }
    }
}

#[must_use]
pub fn is_utility_invocation(cli: CliHarnessKind, args: &[String]) -> bool {
    if args
        .iter()
        .any(|a| matches!(a.as_str(), "-h" | "--help" | "-V" | "-v" | "--version"))
    {
        return true;
    }
    let Some(first_pos) = first_positional_arg(cli, args) else {
        return false;
    };
    match cli {
        CliHarnessKind::Codex => matches!(
            first_pos.as_str(),
            "login"
                | "logout"
                | "mcp"
                | "plugin"
                | "app-server"
                | "remote-control"
                | "completion"
                | "update"
                | "doctor"
                | "sandbox"
                | "debug"
                | "apply"
                | "agents"
                | "archive"
                | "delete"
                | "migrate-rollouts"
                | "unarchive"
                | "cloud"
                | "exec-server"
                | "features"
                | "help"
        ),
        CliHarnessKind::Agy => matches!(
            first_pos.as_str(),
            "acp"
                | "agent"
                | "agents"
                | "changelog"
                | "conversations"
                | "help"
                | "install"
                | "login"
                | "logout"
                | "mcp"
                | "mic-serve"
                | "models"
                | "plugin"
                | "plugins"
                | "remote-control"
                | "update"
                | "usage"
        ),
        CliHarnessKind::Claude => matches!(
            first_pos.as_str(),
            "auth"
                | "doctor"
                | "gateway"
                | "import"
                | "install"
                | "logs"
                | "mcp"
                | "plugin"
                | "plugins"
                | "purge"
                | "respawn"
                | "rm"
                | "setup-token"
                | "stop"
                | "kill"
                | "ultrareview"
                | "update"
                | "upgrade"
        ),
        CliHarnessKind::Opencode => matches!(
            first_pos.as_str(),
            "completion"
                | "acp"
                | "mcp"
                | "attach"
                | "debug"
                | "providers"
                | "auth"
                | "agent"
                | "upgrade"
                | "uninstall"
                | "serve"
                | "web"
                | "models"
                | "stats"
                | "export"
                | "import"
                | "github"
                | "pr"
                | "session"
                | "plugin"
                | "plug"
                | "db"
        ),
    }
}

fn first_positional_arg(cli: CliHarnessKind, args: &[String]) -> Option<String> {
    let value_flags: &[&str] = match cli {
        CliHarnessKind::Codex => &[
            "-c",
            "--config",
            "--enable",
            "--disable",
            "--remote",
            "--remote-auth-token-env",
            "-i",
            "--image",
            "-m",
            "--model",
            "--local-provider",
            "-p",
            "--profile",
            "-s",
            "--sandbox",
            "-C",
            "--cd",
            "--add-dir",
            "-a",
            "--ask-for-approval",
        ],
        CliHarnessKind::Agy => &[
            "--add-dir",
            "--agent",
            "--conversation",
            "--effort",
            "-i",
            "--input-format",
            "--json-schema",
            "--log-file",
            "--mode",
            "--model",
            "--output-format",
            "-p",
            "--print",
            "--print-timeout",
            "--project",
            "--prompt",
            "--prompt-interactive",
            "-r",
            "--resume",
            "--settings",
        ],
        CliHarnessKind::Claude => &[
            "--add-dir",
            "--agent",
            "--agents",
            "--allowedTools",
            "--allowed-tools",
            "--append-system-prompt",
            "--autocompact",
            "--betas",
            "-d",
            "--debug",
            "--debug-file",
            "--effort",
            "--fallback-model",
            "--mcp-config",
            "--model",
            "-n",
            "--name",
            "-r",
            "--resume",
            "--settings",
            "--system-prompt",
        ],
        CliHarnessKind::Opencode => &[
            "--log-level",
            "--port",
            "--hostname",
            "--mdns-domain",
            "--cors",
            "-m",
            "--model",
            "-s",
            "--session",
            "--prompt",
            "--agent",
            "--replay-limit",
        ],
    };

    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "--" {
            return args.get(i + 1).cloned();
        }
        if a.starts_with('-') {
            if a.contains('=') {
                i += 1;
                continue;
            }
            if value_flags.contains(&a.as_str()) {
                i += 2;
                continue;
            }
            i += 1;
            continue;
        }
        return Some(a.clone());
    }
    None
}

fn should_inject_boot_prompt(cli: CliHarnessKind, args: &[String], auto_greet: bool) -> bool {
    if !auto_greet {
        return false;
    }
    let has_non_bare = args.iter().any(|a| {
        let flag = a.split('=').next().unwrap_or(a.as_str());
        matches!(
            flag,
            "-p" | "--print"
                | "-i"
                | "--prompt-interactive"
                | "--prompt"
                | "-r"
                | "--resume"
                | "--conversation"
                | "-s"
                | "--session"
                | "exec"
                | "e"
                | "resume"
                | "fork"
                | "review"
                | "run"
        ) || (flag == "--continue")
            || (flag == "-c" && cli != CliHarnessKind::Codex)
    });
    if has_non_bare {
        return false;
    }
    // Check whether user already supplied an interactive prompt/project positional arg
    match cli {
        CliHarnessKind::Opencode => {
            // In opencode, bare `opencode` or `opencode <dir>` starts TUI; `opencode run ...` starts headless
            first_positional_arg(cli, args).is_none_or(|p| Path::new(&p).is_dir())
        }
        _ => first_positional_arg(cli, args).is_none(),
    }
}

pub struct LaunchContext<'a> {
    pub role: Role,
    pub bin_path: &'a Path,
    pub sock_path: &'a Path,
    pub ctx_dir: &'a Path,
    pub auto_greet: bool,
}

pub fn prepare_harness_launch(
    cli: CliHarnessKind,
    user_args: &[String],
    ws: &WorkspaceData,
    configs: &UserHarnessConfigs,
    ctx: &LaunchContext<'_>,
) -> std::io::Result<PreparedLaunch> {
    if is_utility_invocation(cli, user_args) {
        return Ok(PreparedLaunch {
            argv: user_args.to_vec(),
            env_pairs: Vec::new(),
            detected: None,
            inject_boot: false,
            passthrough_only: true,
        });
    }

    let role = ctx.role;
    let role_slug = role.panel_id();
    let bin_path = ctx.bin_path;
    let sock_path = ctx.sock_path;
    let role_ctx_dir = ctx.ctx_dir.join(role_slug);
    let auto_greet = ctx.auto_greet;

    let detected = configs.detect(cli, user_args);
    let prompt = build_role_system_prompt(role, ws, &detected, bin_path);
    fs::create_dir_all(&role_ctx_dir)?;
    let prompt_path = role_ctx_dir.join("pf-role-system.md");
    fs::write(&prompt_path, &prompt)?;

    let inject_boot = should_inject_boot_prompt(cli, user_args, auto_greet);
    let sock_str = sock_path.to_string_lossy().into_owned();
    let bin_str = bin_path.to_string_lossy().into_owned();
    let ctx_str = ctx.ctx_dir.to_string_lossy().into_owned();

    let mut env_pairs = vec![
        ("PF_LAYER_ACTIVE".to_string(), "1".to_string()),
        ("PF_ROLE".to_string(), role_slug.to_string()),
        ("PF_PANEL_ID".to_string(), role_slug.to_string()),
        ("PF_IPC_SOCK".to_string(), sock_str.clone()),
        ("PF_BIN".to_string(), bin_str.clone()),
        ("PF_CONTEXT_DIR".to_string(), ctx_str),
        (
            "PF_DETECTED_HARNESS".to_string(),
            detected.cli.cmd_name().to_string(),
        ),
        (
            "PF_DETECTED_SEAT".to_string(),
            detected.display_name.clone(),
        ),
        ("PF_DETECTED_MODEL".to_string(), detected.model_badge()),
    ];

    let mut argv = Vec::new();
    match cli {
        CliHarnessKind::Codex => {
            // Skip `-c developer_instructions` if user explicitly overrides it
            let has_dev = user_args
                .iter()
                .any(|a| a.contains("developer_instructions"));
            if !has_dev {
                let toml_prompt =
                    serde_json::to_string(&prompt).unwrap_or_else(|_| "\"\"".to_string());
                argv.push("-c".to_string());
                argv.push(format!("developer_instructions={toml_prompt}"));
            }
            let mcp_toml = format!(
                "mcp_servers.pf={{command={},args=[\"--mcp\"],env={{PF_IPC_SOCK={},PF_BIN={},PF_ROLE={}}}}}",
                serde_json::to_string(&bin_str).unwrap_or_else(|_| "\"\"".to_string()),
                serde_json::to_string(&sock_str).unwrap_or_else(|_| "\"\"".to_string()),
                serde_json::to_string(&bin_str).unwrap_or_else(|_| "\"\"".to_string()),
                serde_json::to_string(role_slug).unwrap_or_else(|_| "\"\"".to_string()),
            );
            argv.push("-c".to_string());
            argv.push(mcp_toml);
            argv.extend(user_args.iter().cloned());
            if inject_boot {
                argv.push("pf:boot".to_string());
            }
        }
        CliHarnessKind::Claude => {
            let mcp_json_path = role_ctx_dir.join("pf-claude-mcp.json");
            let mcp_json = serde_json::json!({
                "mcpServers": {
                    "pf": {
                        "command": bin_str,
                        "args": ["--mcp"],
                        "env": {
                            "PF_IPC_SOCK": sock_str,
                            "PF_BIN": bin_str,
                            "PF_ROLE": role_slug,
                        }
                    }
                }
            });
            fs::write(
                &mcp_json_path,
                serde_json::to_string_pretty(&mcp_json).unwrap_or_default(),
            )?;
            argv.push("--append-system-prompt".to_string());
            argv.push(prompt);
            argv.push("--mcp-config".to_string());
            argv.push(mcp_json_path.to_string_lossy().into_owned());
            argv.extend(user_args.iter().cloned());
            if inject_boot {
                argv.push("pf:boot".to_string());
            }
        }
        CliHarnessKind::Agy => {
            let agy_dir =
                write_agy_plugin_bundle(&role_ctx_dir, role, &prompt, bin_path, sock_path)?;
            argv.push("--add-dir".to_string());
            argv.push(agy_dir.to_string_lossy().into_owned());
            argv.extend(user_args.iter().cloned());
            if inject_boot {
                argv.push("-i".to_string());
                argv.push("pf:boot".to_string());
            }
        }
        CliHarnessKind::Opencode => {
            let mut instructions = configs.read_opencode_instructions();
            let prompt_str = prompt_path.to_string_lossy().into_owned();
            if !instructions.contains(&prompt_str) {
                instructions.push(prompt_str);
            }
            let content = serde_json::json!({
                "instructions": instructions,
                "mcp": {
                    "pf": {
                        "type": "local",
                        "command": [bin_str, "--mcp"],
                        "environment": {
                            "PF_IPC_SOCK": sock_str,
                            "PF_BIN": bin_str,
                            "PF_ROLE": role_slug,
                        },
                        "enabled": true,
                    }
                }
            });
            env_pairs.push((
                "OPENCODE_CONFIG_CONTENT".to_string(),
                serde_json::to_string(&content).unwrap_or_else(|_| "{}".to_string()),
            ));
            argv.extend(user_args.iter().cloned());
            if inject_boot {
                argv.push("--prompt".to_string());
                argv.push("pf:boot".to_string());
            }
        }
    }

    Ok(PreparedLaunch {
        argv,
        env_pairs,
        detected: Some(detected),
        inject_boot,
        passthrough_only: false,
    })
}

fn write_agy_plugin_bundle(
    ctx_dir: &Path,
    role: Role,
    prompt: &str,
    bin_path: &Path,
    sock_path: &Path,
) -> std::io::Result<PathBuf> {
    let role_slug = role.panel_id();
    let agy_dir = ctx_dir.join("agy_dir");
    let plugin_name = format!("pf-{role_slug}");
    let plugin_dir = agy_dir.join(".agents/plugins").join(&plugin_name);
    let rules_dir = plugin_dir.join("rules");
    fs::create_dir_all(&rules_dir)?;

    fs::write(
        plugin_dir.join("plugin.json"),
        serde_json::json!({ "name": plugin_name }).to_string(),
    )?;
    let mcp_cfg = serde_json::json!({
        "mcpServers": {
            "pf": {
                "command": bin_path.to_string_lossy(),
                "args": ["--mcp"],
                "env": {
                    "PF_IPC_SOCK": sock_path.to_string_lossy(),
                    "PF_BIN": bin_path.to_string_lossy(),
                    "PF_ROLE": role_slug,
                }
            }
        }
    });
    fs::write(
        plugin_dir.join("mcp_config.json"),
        serde_json::to_string_pretty(&mcp_cfg).unwrap_or_default(),
    )?;

    let hook_cmd = format!(
        "{} ctl agy-hook --role {}",
        shell_escape_single(&bin_path.to_string_lossy()),
        shell_escape_single(role_slug),
    );
    let hook_entries = || {
        serde_json::json!([
            {
                "type": "command",
                "command": hook_cmd,
                "timeout": 5
            }
        ])
    };
    let hooks_cfg = serde_json::json!({
        "pf-session": {
            "SessionStart": hook_entries(),
            "PreInvocation": hook_entries(),
            "Stop": hook_entries()
        }
    });
    fs::write(
        plugin_dir.join("hooks.json"),
        serde_json::to_string_pretty(&hooks_cfg).unwrap_or_default(),
    )?;

    fs::write(rules_dir.join("AGENTS.md"), prompt)?;
    Ok(agy_dir)
}

pub fn shell_escape_single(s: &str) -> String {
    let mut out = String::from("'");
    for ch in s.chars() {
        if ch == '\'' {
            out.push_str("'\"'\"'");
        } else {
            out.push(ch);
        }
    }
    out.push('\'');
    out
}

pub fn write_launch_artifacts(
    launch_dir: &Path,
    prefix: &str,
    prepared: &PreparedLaunch,
) -> std::io::Result<()> {
    fs::create_dir_all(launch_dir)?;
    let mut argv_bytes = Vec::new();
    for arg in &prepared.argv {
        let clean = arg.replace('\0', "");
        argv_bytes.extend_from_slice(clean.as_bytes());
        argv_bytes.push(0);
    }
    fs::write(launch_dir.join(format!("{prefix}.argv")), argv_bytes)?;

    let mut env_bytes = Vec::new();
    for (k, v) in &prepared.env_pairs {
        let ck = k.replace(['\0', '='], "");
        let cv = v.replace('\0', "");
        env_bytes.extend_from_slice(ck.as_bytes());
        env_bytes.push(b'=');
        env_bytes.extend_from_slice(cv.as_bytes());
        env_bytes.push(0);
    }
    fs::write(launch_dir.join(format!("{prefix}.env")), env_bytes)?;
    Ok(())
}

/// Scans `/proc` descendants of `shell_pid` to spot an active CLI harness running directly in the PTY.
#[must_use]
pub fn scan_proc_active_harness(
    shell_pid: i32,
    configs: &UserHarnessConfigs,
) -> Option<DetectedHarness> {
    if shell_pid <= 0 {
        return None;
    }
    let Ok(entries) = fs::read_dir("/proc") else {
        return None;
    };

    let mut children_map: HashMap<i32, Vec<(i32, String)>> = HashMap::new();
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(pid_str) = name.to_str() else {
            continue;
        };
        let Ok(pid) = pid_str.parse::<i32>() else {
            continue;
        };
        if let Some((ppid, comm)) = read_proc_stat(entry.path()) {
            children_map.entry(ppid).or_default().push((pid, comm));
        }
    }

    // BFS starting at `shell_pid` to find the deepest/active harness child.
    let mut queue = vec![shell_pid];
    let mut visited = 0usize;
    let mut found: Option<DetectedHarness> = None;

    while let Some(parent) = queue.pop() {
        visited += 1;
        if visited > 128 {
            break;
        }
        let Some(kids) = children_map.get(&parent) else {
            continue;
        };
        for (pid, comm) in kids {
            if let Some((cli, args)) = read_proc_harness_cmdline(*pid, comm) {
                found = Some(configs.detect(cli, &args));
            }
            queue.push(*pid);
        }
    }
    found
}

fn read_proc_stat(proc_dir: PathBuf) -> Option<(i32, String)> {
    let raw = fs::read_to_string(proc_dir.join("stat")).ok()?;
    let open = raw.find('(')?;
    let close = raw.rfind(')')?;
    if open >= close {
        return None;
    }
    let comm = raw[open + 1..close].to_string();
    let rest = raw.get(close + 2..)?;
    let mut parts = rest.split_whitespace();
    let _state = parts.next()?;
    let ppid = parts.next()?.parse::<i32>().ok()?;
    Some((ppid, comm))
}

fn read_proc_harness_cmdline(pid: i32, comm: &str) -> Option<(CliHarnessKind, Vec<String>)> {
    let raw = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let mut parts: Vec<String> = raw
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    if parts.is_empty() {
        let cli = CliHarnessKind::parse(comm)?;
        return Some((cli, Vec::new()));
    }
    let exe_name = Path::new(&parts[0])
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(comm);
    let cli = CliHarnessKind::parse(exe_name).or_else(|| CliHarnessKind::parse(comm))?;
    // Ignore subcommand `--mcp` or `ctl` or `--help`
    if parts
        .iter()
        .any(|a| matches!(a.as_str(), "--mcp" | "--help" | "--version"))
    {
        return None;
    }
    parts.remove(0);
    Some((cli, parts))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::default_personal_workspace;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_home(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("pw-hl-{tag}-{}-{nanos}", std::process::id()))
    }

    #[test]
    fn detects_agy_hydrogen_xhigh_and_codex_astra_max_from_configs() {
        let home = temp_home("configs");
        fs::create_dir_all(home.join(".gemini/antigravity-cli")).expect("mkdir agy");
        fs::create_dir_all(home.join(".codex")).expect("mkdir codex");
        fs::write(
            home.join(".gemini/antigravity-cli/settings.json"),
            r#"{"model":"Gemini 4 Hydrogen (XHigh)"}"#,
        )
        .expect("write agy");
        fs::write(
            home.join(".codex/config.toml"),
            "model = \"gpt-6.2-astra\"\nmodel_reasoning_effort = \"max\"\n",
        )
        .expect("write codex");

        let cfg = UserHarnessConfigs {
            home_dir: home.clone(),
        };
        let agy = cfg.detect(CliHarnessKind::Agy, &[]);
        assert_eq!(agy.display_name, "hydrogen");
        assert_eq!(agy.thinking.as_deref(), Some("xhigh"));
        assert_eq!(agy.model_badge(), "hydrogen · xhigh");

        let codex = cfg.detect(CliHarnessKind::Codex, &[]);
        assert_eq!(codex.display_name, "astra");
        assert_eq!(codex.thinking.as_deref(), Some("max"));
        assert_eq!(codex.model_badge(), "astra · max");

        let codex_override = cfg.detect(
            CliHarnessKind::Codex,
            &[
                "-m".into(),
                "o3".into(),
                "-c".into(),
                "model_reasoning_effort=high".into(),
            ],
        );
        assert_eq!(codex_override.display_name, "o3");
        assert_eq!(codex_override.thinking.as_deref(), Some("high"));

        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn prepare_launch_injects_system_context_and_boot_only_for_fresh_tui() {
        let home = temp_home("prep");
        let ctx = home.join("ctx");
        fs::create_dir_all(home.join(".codex")).expect("mkdir");
        fs::write(
            home.join(".codex/config.toml"),
            "model = \"gpt-6.2-astra\"\nmodel_reasoning_effort = \"max\"\n",
        )
        .expect("write");

        let cfg = UserHarnessConfigs {
            home_dir: home.clone(),
        };
        let ws = default_personal_workspace("personal");
        let bin = Path::new("/usr/local/bin/productivity-workspace");
        let sock = Path::new("/tmp/pf.sock");

        let lctx = LaunchContext {
            role: Role::Leader,
            bin_path: bin,
            sock_path: sock,
            ctx_dir: &ctx,
            auto_greet: true,
        };
        let bare = prepare_harness_launch(CliHarnessKind::Codex, &[], &ws, &cfg, &lctx)
            .expect("prepare bare");
        assert!(bare.inject_boot);
        assert!(!bare.passthrough_only);
        assert!(
            bare.argv
                .iter()
                .any(|a| a.starts_with("developer_instructions="))
        );
        assert!(bare.argv.iter().any(|a| a.starts_with("mcp_servers.pf=")));
        assert_eq!(bare.argv.last().map(String::as_str), Some("pf:boot"));

        let resume = prepare_harness_launch(
            CliHarnessKind::Agy,
            &["--conversation=abc-123".into()],
            &ws,
            &cfg,
            &lctx,
        )
        .expect("prepare resume");
        assert!(!resume.inject_boot);
        assert!(resume.argv.iter().any(|a| a == "--add-dir"));
        assert!(
            ctx.join("leader/agy_dir/.agents/plugins/pf-leader/plugin.json")
                .exists()
        );
        assert!(
            ctx.join("leader/agy_dir/.agents/plugins/pf-leader/hooks.json")
                .exists()
        );

        let worker_lctx = LaunchContext {
            role: Role::MainWorker,
            bin_path: bin,
            sock_path: sock,
            ctx_dir: &ctx,
            auto_greet: true,
        };
        let worker_launch =
            prepare_harness_launch(CliHarnessKind::Codex, &[], &ws, &cfg, &worker_lctx)
                .expect("prepare worker");
        let dev_inst = worker_launch
            .argv
            .iter()
            .find(|a| a.starts_with("developer_instructions="))
            .expect("worker dev instructions");
        assert!(dev_inst.contains("Main worker"));
        assert!(dev_inst.contains("Following Leader"));

        let help =
            prepare_harness_launch(CliHarnessKind::Codex, &["--help".into()], &ws, &cfg, &lctx)
                .expect("prepare help");
        assert!(help.passthrough_only);
        assert_eq!(help.argv, vec!["--help"]);

        let _ = fs::remove_dir_all(home);
    }

    #[test]
    fn turn_state_classifier_detects_working_blocked_quota_and_ready() {
        let det = DetectedHarness {
            cli: CliHarnessKind::Codex,
            display_name: "astra".to_string(),
            thinking: Some("max".to_string()),
            raw_model: Some("gpt-6.2-astra".to_string()),
        };

        assert_eq!(
            classify_turn_state(None, false, 100, "[farhat@arch ~]$").state,
            AgentTurnState::Idle
        );
        assert_eq!(
            classify_turn_state(Some(&det), true, 4000, "You've hit your usage limit.").state,
            AgentTurnState::RateLimited
        );
        assert_eq!(
            classify_turn_state(Some(&det), true, 3000, "Run rm /tmp/x? Allow once (y/n)").state,
            AgentTurnState::Blocked
        );
        assert_eq!(
            classify_turn_state(
                Some(&det),
                true,
                400,
                "• Starting MCP servers (esc to interrupt)"
            )
            .state,
            AgentTurnState::Working
        );
        assert_eq!(
            classify_turn_state(Some(&det), true, 2500, "› Ask Codex to do anything").state,
            AgentTurnState::ReadyForTurn
        );
        assert_eq!(
            classify_turn_state(Some(&det), true, 2500, "Generating...").state,
            AgentTurnState::Working
        );
    }

    #[test]
    fn parses_hyphenated_agy_model_efforts_cleanly() {
        assert_eq!(
            parse_model_and_effort("gemini-4-hydrogen-xhigh"),
            ("hydrogen".to_string(), Some("xhigh".to_string()))
        );
        assert_eq!(
            parse_model_and_effort("gemini-4-hydrogen-high"),
            ("hydrogen".to_string(), Some("high".to_string()))
        );
        assert_eq!(
            parse_model_and_effort("gemini-4-hydrogen-low"),
            ("hydrogen".to_string(), Some("low".to_string()))
        );
        assert_eq!(
            parse_model_and_effort("claude-sonnet-4"),
            ("sonnet".to_string(), None)
        );
        assert_eq!(
            parse_model_and_effort("gemini-4-helium-xhigh"),
            ("helium".to_string(), Some("xhigh".to_string()))
        );
        assert_eq!(
            parse_model_and_effort("foo-bar-xhigh"),
            ("bar".to_string(), Some("xhigh".to_string()))
        );
        assert_eq!(
            parse_model_and_effort("xhigh"),
            ("auto".to_string(), Some("xhigh".to_string()))
        );
    }
}
