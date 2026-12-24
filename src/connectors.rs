//! Declarative MCP connector registry for Slot 10 (`Connectors`).
//!
//! Wires external service integrations (GitHub, Telegram, Gmail, Google Drive) with strict
//! per-connector permission scopes:
//! - `ReadOnly`: safe local inspection commands execute immediately.
//! - `DraftsOnly`: outbound sends are hard-refused in code (Gmail drafts only).
//! - `ConfirmOutbound`: outbound side effects require explicit human confirmation (`confirmed=true`
//!   or clicking `Approve & Send` in the Connectors card).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorId {
    GitHub,
    Telegram,
    Gmail,
    Drive,
}

impl ConnectorId {
    pub const ALL: [Self; 4] = [Self::GitHub, Self::Telegram, Self::Gmail, Self::Drive];

    #[must_use]
    pub const fn slug(self) -> &'static str {
        match self {
            Self::GitHub => "github",
            Self::Telegram => "telegram",
            Self::Gmail => "gmail",
            Self::Drive => "drive",
        }
    }

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::GitHub => "GitHub",
            Self::Telegram => "Telegram",
            Self::Gmail => "Gmail",
            Self::Drive => "Google Drive",
        }
    }

    #[must_use]
    pub const fn summary(self) -> &'static str {
        match self {
            Self::GitHub => "Repos, PRs & git diff stat",
            Self::Telegram => "Alerts & dump egress (confirm gate)",
            Self::Gmail => "Drafts & threads (drafts-only)",
            Self::Drive => "Shared docs & asset index",
        }
    }

    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "github" | "gh" => Some(Self::GitHub),
            "telegram" | "tg" => Some(Self::Telegram),
            "gmail" | "mail" | "email" => Some(Self::Gmail),
            "drive" | "gdrive" | "google-drive" | "google_drive" => Some(Self::Drive),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConnectorScope {
    ReadOnly,
    DraftsOnly,
    ConfirmOutbound,
}

impl ConnectorScope {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::ReadOnly => "Read-only",
            Self::DraftsOnly => "Drafts-only",
            Self::ConfirmOutbound => "Confirm gate",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectorEntry {
    pub id: ConnectorId,
    pub enabled: bool,
    pub scope: ConnectorScope,
    #[serde(default)]
    pub root_path: Option<String>,
    #[serde(default)]
    pub last_status: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingConnectorAction {
    pub connector: ConnectorId,
    pub tool: String,
    pub args_json: String,
    pub preview: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectorRegistry {
    pub entries: Vec<ConnectorEntry>,
    #[serde(skip)]
    pub pending_confirmation: Option<PendingConnectorAction>,
}

impl Default for ConnectorRegistry {
    fn default() -> Self {
        Self {
            entries: vec![
                ConnectorEntry {
                    id: ConnectorId::GitHub,
                    enabled: true,
                    scope: ConnectorScope::ReadOnly,
                    root_path: None,
                    last_status: None,
                },
                ConnectorEntry {
                    id: ConnectorId::Telegram,
                    enabled: true,
                    scope: ConnectorScope::ConfirmOutbound,
                    root_path: None,
                    last_status: None,
                },
                ConnectorEntry {
                    id: ConnectorId::Gmail,
                    enabled: true,
                    scope: ConnectorScope::DraftsOnly,
                    root_path: None,
                    last_status: None,
                },
                ConnectorEntry {
                    id: ConnectorId::Drive,
                    enabled: false,
                    scope: ConnectorScope::ReadOnly,
                    root_path: None,
                    last_status: None,
                },
            ],
            pending_confirmation: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ConnectorCallOutcome {
    Executed(Value),
    NeedsConfirmation(PendingConnectorAction),
    Blocked(String),
    Error(String),
}

impl ConnectorRegistry {
    #[must_use]
    pub fn file_path(state_root: &Path) -> PathBuf {
        state_root.join("connectors.json")
    }

    #[must_use]
    pub fn load(state_root: &Path) -> Self {
        let path = Self::file_path(state_root);
        let Ok(raw) = fs::read_to_string(&path) else {
            return Self::default();
        };
        let mut reg: Self = serde_json::from_str(&raw).unwrap_or_default();
        // Guarantee all 4 known connectors stay present even after upgrades.
        for def in Self::default().entries {
            if !reg.entries.iter().any(|e| e.id == def.id) {
                reg.entries.push(def);
            }
        }
        reg
    }

    pub fn save(&self, state_root: &Path) -> Result<(), String> {
        let _ = fs::create_dir_all(state_root);
        let path = Self::file_path(state_root);
        let tmp = path.with_extension("pw-tmp");
        let data = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(&tmp, data).map_err(|e| e.to_string())?;
        fs::rename(&tmp, &path).map_err(|e| e.to_string())
    }

    #[must_use]
    pub fn entry(&self, id: ConnectorId) -> Option<&ConnectorEntry> {
        self.entries.iter().find(|e| e.id == id)
    }

    pub fn entry_mut(&mut self, id: ConnectorId) -> Option<&mut ConnectorEntry> {
        self.entries.iter_mut().find(|e| e.id == id)
    }

    #[must_use]
    pub fn is_configured(&self, id: ConnectorId) -> bool {
        match id {
            ConnectorId::GitHub => command_exists("gh") || command_exists("git"),
            ConnectorId::Telegram => telegram_config_exists(),
            ConnectorId::Gmail => {
                // Local draft folders work out of the box with zero send credentials.
                home_dir().is_some_and(|h| h.join("SecondBrain").join("Inbox").exists())
                    || self
                        .entry(id)
                        .and_then(|e| e.root_path.as_deref())
                        .is_some_and(|p| Path::new(p).exists())
            }
            ConnectorId::Drive => self
                .entry(id)
                .and_then(|e| e.root_path.as_deref())
                .is_some_and(|p| Path::new(p).exists()),
        }
    }

    #[must_use]
    pub fn enabled_count(&self) -> usize {
        self.entries.iter().filter(|e| e.enabled).count()
    }

    #[must_use]
    pub fn describe_json(&self) -> Value {
        let list: Vec<Value> = self
            .entries
            .iter()
            .map(|e| {
                json!({
                    "id": e.id.slug(),
                    "label": e.id.label(),
                    "summary": e.id.summary(),
                    "enabled": e.enabled,
                    "configured": self.is_configured(e.id),
                    "scope": e.scope.label(),
                    "root_path": e.root_path,
                    "last_status": e.last_status,
                    "tools": declared_tools(e.id),
                })
            })
            .collect();
        json!({
            "connectors": list,
            "pending_confirmation": self.pending_confirmation,
        })
    }

    /// Evaluates policy gates and executes a connector tool call safely.
    pub fn invoke(
        &mut self,
        id: ConnectorId,
        tool: &str,
        args: &Value,
        confirmed: bool,
        workspace_hint: Option<&Path>,
    ) -> ConnectorCallOutcome {
        let Some(entry) = self.entry(id).cloned() else {
            return ConnectorCallOutcome::Error(format!("Unknown connector: {}", id.slug()));
        };
        if !entry.enabled {
            return ConnectorCallOutcome::Blocked(format!(
                "{} connector is disabled in the Connectors card.",
                id.label()
            ));
        }
        let tool_norm = tool.trim().to_ascii_lowercase();

        // Hard safety gate: Gmail is strictly drafts-only; sending mail is refused in code.
        if id == ConnectorId::Gmail && (tool_norm.contains("send") || tool_norm == "gmail_dispatch")
        {
            return ConnectorCallOutcome::Blocked(
                "Drafts-only safety gate: Gmail connector never sends emails automatically. Review and send drafts manually.".to_string(),
            );
        }

        // Outbound confirmation gate for Telegram.
        if id == ConnectorId::Telegram
            && entry.scope == ConnectorScope::ConfirmOutbound
            && tool_norm == "telegram_send"
            && !confirmed
        {
            let text = args
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let file = args.get("file").and_then(Value::as_str).unwrap_or("");
            let preview = if !file.is_empty() {
                format!("Send file '{file}' to Telegram dump")
            } else {
                let short: String = text.chars().take(120).collect();
                format!("Send to Telegram dump: \"{short}\"")
            };
            let action = PendingConnectorAction {
                connector: id,
                tool: tool_norm,
                args_json: serde_json::to_string(args).unwrap_or_else(|_| "{}".to_string()),
                preview,
            };
            self.pending_confirmation = Some(action.clone());
            return ConnectorCallOutcome::NeedsConfirmation(action);
        }

        let outcome = match (id, tool_norm.as_str()) {
            (ConnectorId::GitHub, "github_status") => run_github_status(workspace_hint),
            (ConnectorId::GitHub, "github_diff_stat") => run_github_diff_stat(workspace_hint),
            (ConnectorId::GitHub, "github_list_prs") => run_github_list_prs(workspace_hint),
            (ConnectorId::Telegram, "telegram_status") => run_telegram_status(),
            (ConnectorId::Telegram, "telegram_send") => run_telegram_send(args),
            (ConnectorId::Gmail, "gmail_list_drafts") => {
                run_gmail_list_drafts(entry.root_path.as_deref())
            }
            (ConnectorId::Gmail, "gmail_create_draft") => {
                run_gmail_create_draft(entry.root_path.as_deref(), args)
            }
            (ConnectorId::Drive, "drive_list_shared") => {
                run_drive_list_shared(entry.root_path.as_deref())
            }
            _ => ConnectorCallOutcome::Error(format!(
                "Unsupported tool '{}' for connector '{}'. Declared tools: {:?}",
                tool,
                id.slug(),
                declared_tools(id)
            )),
        };

        if let Some(e) = self.entry_mut(id) {
            e.last_status = Some(match &outcome {
                ConnectorCallOutcome::Executed(_) => format!("OK · {tool_norm}"),
                ConnectorCallOutcome::NeedsConfirmation(_) => "Awaiting confirm".to_string(),
                ConnectorCallOutcome::Blocked(_) => "Blocked by gate".to_string(),
                ConnectorCallOutcome::Error(m) => m.chars().take(48).collect(),
            });
        }
        if confirmed && matches!(outcome, ConnectorCallOutcome::Executed(_)) {
            self.pending_confirmation = None;
        }
        outcome
    }
}

#[must_use]
pub fn declared_tools(id: ConnectorId) -> Vec<&'static str> {
    match id {
        ConnectorId::GitHub => vec!["github_status", "github_diff_stat", "github_list_prs"],
        ConnectorId::Telegram => vec!["telegram_status", "telegram_send"],
        ConnectorId::Gmail => vec!["gmail_list_drafts", "gmail_create_draft"],
        ConnectorId::Drive => vec!["drive_list_shared"],
    }
}

fn home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

fn command_exists(name: &str) -> bool {
    let Some(path_var) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path_var).any(|d| d.join(name).is_file())
}

fn telegram_config_exists() -> bool {
    let Some(home) = home_dir() else {
        return false;
    };
    home.join(".local/share/telegram-agent/config.json")
        .is_file()
        || home.join(".config/telegram-agent/config.json").is_file()
}

fn run_github_status(cwd: Option<&Path>) -> ConnectorCallOutcome {
    let dir = cwd.filter(|p| p.exists()).unwrap_or_else(|| Path::new("."));
    let out = Command::new("git")
        .args(["status", "--short", "--branch"])
        .current_dir(dir)
        .output();
    match out {
        Ok(o) if o.status.success() => ConnectorCallOutcome::Executed(json!({
            "cwd": dir.display().to_string(),
            "status": String::from_utf8_lossy(&o.stdout).trim(),
        })),
        Ok(o) => ConnectorCallOutcome::Error(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        Err(e) => ConnectorCallOutcome::Error(format!("git unavailable: {e}")),
    }
}

fn run_github_diff_stat(cwd: Option<&Path>) -> ConnectorCallOutcome {
    let dir = cwd.filter(|p| p.exists()).unwrap_or_else(|| Path::new("."));
    let out = Command::new("git")
        .args(["diff", "--stat"])
        .current_dir(dir)
        .output();
    match out {
        Ok(o) if o.status.success() => ConnectorCallOutcome::Executed(json!({
            "cwd": dir.display().to_string(),
            "diff_stat": String::from_utf8_lossy(&o.stdout).trim(),
        })),
        Ok(o) => ConnectorCallOutcome::Error(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        Err(e) => ConnectorCallOutcome::Error(format!("git unavailable: {e}")),
    }
}

fn run_github_list_prs(cwd: Option<&Path>) -> ConnectorCallOutcome {
    if !command_exists("gh") {
        return ConnectorCallOutcome::Error("gh CLI not installed on PATH".to_string());
    }
    let dir = cwd.filter(|p| p.exists()).unwrap_or_else(|| Path::new("."));
    let out = Command::new("gh")
        .args([
            "pr",
            "list",
            "--limit",
            "10",
            "--json",
            "number,title,state,url",
        ])
        .current_dir(dir)
        .output();
    match out {
        Ok(o) if o.status.success() => {
            let parsed: Value = serde_json::from_slice(&o.stdout).unwrap_or_else(|_| json!([]));
            ConnectorCallOutcome::Executed(json!({ "prs": parsed }))
        }
        Ok(o) => ConnectorCallOutcome::Error(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        Err(e) => ConnectorCallOutcome::Error(e.to_string()),
    }
}

fn run_telegram_status() -> ConnectorCallOutcome {
    let configured = telegram_config_exists();
    let tg_bin = home_dir().map(|h| h.join(".local/bin/tg-send"));
    let has_bin = tg_bin.as_ref().is_some_and(|p| p.is_file());
    ConnectorCallOutcome::Executed(json!({
        "configured": configured,
        "tg_send_present": has_bin,
        "scope": "ConfirmOutbound",
    }))
}

fn run_telegram_send(args: &Value) -> ConnectorCallOutcome {
    let Some(home) = home_dir() else {
        return ConnectorCallOutcome::Error("HOME not set".to_string());
    };
    let bin = home.join(".local/bin/tg-send");
    if !bin.is_file() {
        return ConnectorCallOutcome::Error(
            "tg-send binary not found at ~/.local/bin/tg-send".to_string(),
        );
    }
    let mut cmd = Command::new(&bin);
    if let Some(file) = args
        .get("file")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        cmd.arg("-f").arg(file);
        if let Some(cap) = args.get("caption").and_then(Value::as_str) {
            cmd.arg("-c").arg(cap);
        }
    } else if let Some(text) = args
        .get("text")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        cmd.arg(text);
    } else {
        return ConnectorCallOutcome::Error(
            "Provide 'text' or 'file' for telegram_send".to_string(),
        );
    }
    match cmd.output() {
        Ok(o) if o.status.success() => ConnectorCallOutcome::Executed(json!({
            "sent": true,
            "stdout": String::from_utf8_lossy(&o.stdout).trim(),
        })),
        Ok(o) => ConnectorCallOutcome::Error(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        Err(e) => ConnectorCallOutcome::Error(e.to_string()),
    }
}

fn default_drafts_dir(custom: Option<&str>) -> Option<PathBuf> {
    if let Some(c) = custom.filter(|s| !s.trim().is_empty()) {
        return Some(PathBuf::from(c));
    }
    home_dir().map(|h| h.join("SecondBrain").join("Inbox"))
}

fn run_gmail_list_drafts(root_override: Option<&str>) -> ConnectorCallOutcome {
    let Some(root) = default_drafts_dir(root_override) else {
        return ConnectorCallOutcome::Error("Draft directory unavailable".to_string());
    };
    let mut drafts = Vec::new();
    collect_eml_files(&root, 0, &mut drafts);
    drafts.truncate(40);
    ConnectorCallOutcome::Executed(json!({
        "root": root.display().to_string(),
        "drafts_only": true,
        "count": drafts.len(),
        "files": drafts,
    }))
}

fn collect_eml_files(dir: &Path, depth: u8, out: &mut Vec<String>) {
    if depth > 4 || !dir.exists() {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for ent in rd.flatten() {
        let p = ent.path();
        if p.is_dir() {
            collect_eml_files(&p, depth + 1, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("eml") {
            out.push(p.display().to_string());
        }
    }
}

fn run_gmail_create_draft(root_override: Option<&str>, args: &Value) -> ConnectorCallOutcome {
    let Some(root) = default_drafts_dir(root_override) else {
        return ConnectorCallOutcome::Error("Draft directory unavailable".to_string());
    };
    let to = args.get("to").and_then(Value::as_str).unwrap_or("").trim();
    let subj = args
        .get("subject")
        .and_then(Value::as_str)
        .unwrap_or("Draft")
        .trim();
    let body = args.get("body").and_then(Value::as_str).unwrap_or("");
    if to.is_empty() || subj.is_empty() {
        return ConnectorCallOutcome::Error(
            "Provide 'to' and 'subject' for gmail_create_draft".to_string(),
        );
    }
    let out_dir = root.join("drafts");
    let _ = fs::create_dir_all(&out_dir);
    let slug: String = subj
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(36)
        .collect();
    let path = out_dir.join(format!("{slug}.eml"));
    let eml = format!(
        "To: {to}\r\nSubject: {subj}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{body}\r\n"
    );
    match fs::write(&path, eml) {
        Ok(()) => ConnectorCallOutcome::Executed(json!({
            "draft_saved": true,
            "drafts_only": true,
            "path": path.display().to_string(),
        })),
        Err(e) => ConnectorCallOutcome::Error(e.to_string()),
    }
}

fn run_drive_list_shared(root_override: Option<&str>) -> ConnectorCallOutcome {
    let Some(root) = root_override
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
    else {
        return ConnectorCallOutcome::Error(
            "Drive local sync path not configured yet.".to_string(),
        );
    };
    let Ok(rd) = fs::read_dir(&root) else {
        return ConnectorCallOutcome::Error(format!("Cannot read Drive path: {}", root.display()));
    };
    let files: Vec<String> = rd
        .flatten()
        .take(30)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    ConnectorCallOutcome::Executed(json!({
        "root": root.display().to_string(),
        "files": files,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gmail_send_is_hard_blocked_under_drafts_only_gate() {
        let mut reg = ConnectorRegistry::default();
        let out = reg.invoke(
            ConnectorId::Gmail,
            "gmail_send_email",
            &json!({"to": "a@b.com"}),
            true,
            None,
        );
        assert!(matches!(out, ConnectorCallOutcome::Blocked(_)));
    }

    #[test]
    fn telegram_send_requires_explicit_confirmation() {
        let mut reg = ConnectorRegistry::default();
        let out = reg.invoke(
            ConnectorId::Telegram,
            "telegram_send",
            &json!({"text": "hello"}),
            false,
            None,
        );
        assert!(matches!(out, ConnectorCallOutcome::NeedsConfirmation(_)));
        assert!(reg.pending_confirmation.is_some());
    }

    #[test]
    fn gmail_create_draft_writes_eml_file_safely() {
        let dir = std::env::temp_dir().join(format!("pw-conn-test-{}", std::process::id()));
        let mut reg = ConnectorRegistry::default();
        if let Some(e) = reg.entry_mut(ConnectorId::Gmail) {
            e.root_path = Some(dir.display().to_string());
        }
        let out = reg.invoke(
            ConnectorId::Gmail,
            "gmail_create_draft",
            &json!({"to": "test@example.com", "subject": "Hello World", "body": "Draft body"}),
            false,
            None,
        );
        assert!(matches!(out, ConnectorCallOutcome::Executed(_)));
        assert!(dir.join("drafts").join("hello-world.eml").is_file());
        let _ = fs::remove_dir_all(&dir);
    }
}
