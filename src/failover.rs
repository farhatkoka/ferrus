use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::harness_layer::{CliHarnessKind, shell_escape_single};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FleetTargetKind {
    LocalCli,
    CliProfileDir,
    SshRemote,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailoverProfile {
    pub id: String,
    pub label: String,
    pub kind: FleetTargetKind,
    pub cli: CliHarnessKind,
    #[serde(default)]
    pub model_override: Option<String>,
    #[serde(default)]
    pub effort_override: Option<String>,
    #[serde(default)]
    pub env_overrides: Vec<(String, String)>,
    #[serde(default)]
    pub ssh_host: Option<String>,
    #[serde(default)]
    pub ssh_dir: Option<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default)]
    pub cooldown_until_epoch: u64,
}

const fn default_true() -> bool {
    true
}

impl FailoverProfile {
    #[must_use]
    pub fn is_healthy(&self, now_epoch: u64) -> bool {
        self.enabled && self.cooldown_until_epoch <= now_epoch
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FailoverRegistry {
    #[serde(default = "default_true")]
    pub auto_failover: bool,
    pub profiles: Vec<FailoverProfile>,
    #[serde(default)]
    pub active_by_role: HashMap<String, String>,
}

impl Default for FailoverRegistry {
    fn default() -> Self {
        Self::default_seeded()
    }
}

impl FailoverRegistry {
    #[must_use]
    pub fn default_seeded() -> Self {
        Self {
            auto_failover: true,
            profiles: vec![
                FailoverProfile {
                    id: "agy-hydrogen".to_string(),
                    label: "Agy · Hydrogen (XHigh)".to_string(),
                    kind: FleetTargetKind::LocalCli,
                    cli: CliHarnessKind::Agy,
                    model_override: None,
                    effort_override: Some("xhigh".to_string()),
                    env_overrides: Vec::new(),
                    ssh_host: None,
                    ssh_dir: None,
                    enabled: true,
                    cooldown_until_epoch: 0,
                },
                FailoverProfile {
                    id: "codex-luna".to_string(),
                    label: "Codex · Luna (Fallback)".to_string(),
                    kind: FleetTargetKind::LocalCli,
                    cli: CliHarnessKind::Codex,
                    model_override: Some("gpt-6-luna".to_string()),
                    effort_override: Some("high".to_string()),
                    env_overrides: Vec::new(),
                    ssh_host: None,
                    ssh_dir: None,
                    enabled: true,
                    cooldown_until_epoch: 0,
                },
                FailoverProfile {
                    id: "claude-cc-agy".to_string(),
                    label: "Claude · CC-Agy Gateway".to_string(),
                    kind: FleetTargetKind::LocalCli,
                    cli: CliHarnessKind::Claude,
                    model_override: None,
                    effort_override: None,
                    env_overrides: Vec::new(),
                    ssh_host: None,
                    ssh_dir: None,
                    enabled: true,
                    cooldown_until_epoch: 0,
                },
                FailoverProfile {
                    id: "opencode-local".to_string(),
                    label: "OpenCode · Local".to_string(),
                    kind: FleetTargetKind::LocalCli,
                    cli: CliHarnessKind::Opencode,
                    model_override: None,
                    effort_override: None,
                    env_overrides: Vec::new(),
                    ssh_host: None,
                    ssh_dir: None,
                    enabled: true,
                    cooldown_until_epoch: 0,
                },
            ],
            active_by_role: HashMap::new(),
        }
    }

    #[must_use]
    pub fn file_path(state_root: &Path) -> PathBuf {
        state_root.join("failover.json")
    }

    #[must_use]
    pub fn load_or_default(state_root: &Path) -> Self {
        let p = Self::file_path(state_root);
        let Ok(raw) = fs::read_to_string(p) else {
            return Self::default_seeded();
        };
        serde_json::from_str(&raw).unwrap_or_else(|_| Self::default_seeded())
    }

    pub fn save(&self, state_root: &Path) -> std::io::Result<()> {
        fs::create_dir_all(state_root)?;
        let p = Self::file_path(state_root);
        let tmp = state_root.join("failover.json.tmp");
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        fs::write(&tmp, json)?;
        fs::rename(tmp, p)
    }

    pub fn upsert_profile(&mut self, profile: FailoverProfile) {
        if let Some(existing) = self.profiles.iter_mut().find(|p| p.id == profile.id) {
            *existing = profile;
        } else {
            self.profiles.push(profile);
        }
    }

    pub fn mark_rate_limited(&mut self, profile_id: &str, cooldown_secs: u64, now_epoch: u64) {
        if let Some(p) = self.profiles.iter_mut().find(|p| p.id == profile_id) {
            p.cooldown_until_epoch = now_epoch.saturating_add(cooldown_secs);
        }
    }

    pub fn mark_cli_rate_limited(
        &mut self,
        role_slug: &str,
        cli: CliHarnessKind,
        cooldown_secs: u64,
        now_epoch: u64,
    ) -> Option<String> {
        if let Some(active_id) = self.active_by_role.get(role_slug).cloned() {
            self.mark_rate_limited(&active_id, cooldown_secs, now_epoch);
            return Some(active_id);
        }
        if let Some(p) = self.profiles.iter_mut().find(|p| p.cli == cli) {
            p.cooldown_until_epoch = now_epoch.saturating_add(cooldown_secs);
            return Some(p.id.clone());
        }
        None
    }

    #[must_use]
    pub fn select_next_healthy(
        &self,
        exclude_id: Option<&str>,
        exclude_cli: Option<CliHarnessKind>,
        now_epoch: u64,
    ) -> Option<&FailoverProfile> {
        // First prefer another healthy profile with a distinct ID (can be an alt account dir for same CLI or different CLI).
        if let Some(p) = self
            .profiles
            .iter()
            .find(|p| p.is_healthy(now_epoch) && exclude_id != Some(p.id.as_str()))
        {
            return Some(p);
        }
        // Fallback: any healthy profile of a different CLI.
        self.profiles
            .iter()
            .find(|p| p.is_healthy(now_epoch) && exclude_cli != Some(p.cli))
    }

    #[must_use]
    pub fn profile(&self, id: &str) -> Option<&FailoverProfile> {
        self.profiles.iter().find(|p| p.id == id)
    }
}

#[must_use]
pub fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[must_use]
pub fn build_pty_launch_command(profile: &FailoverProfile) -> String {
    let mut cli_parts = vec![profile.cli.cmd_name().to_string()];
    if let Some(m) = profile
        .model_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match profile.cli {
            CliHarnessKind::Codex | CliHarnessKind::Opencode => {
                cli_parts.push("-m".to_string());
                cli_parts.push(shell_escape_single(m));
            }
            CliHarnessKind::Agy | CliHarnessKind::Claude => {
                cli_parts.push("--model".to_string());
                cli_parts.push(shell_escape_single(m));
            }
        }
    }
    if let Some(eff) = profile
        .effort_override
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        match profile.cli {
            CliHarnessKind::Agy | CliHarnessKind::Claude => {
                cli_parts.push("--effort".to_string());
                cli_parts.push(shell_escape_single(eff));
            }
            CliHarnessKind::Codex => {
                cli_parts.push("-c".to_string());
                cli_parts.push(shell_escape_single(&format!(
                    "model_reasoning_effort=\"{eff}\""
                )));
            }
            CliHarnessKind::Opencode => {}
        }
    }

    let mut env_prefix = String::new();
    for (k, v) in &profile.env_overrides {
        let clean_k: String = k
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        if !clean_k.is_empty() {
            env_prefix.push_str(&format!("{clean_k}={} ", shell_escape_single(v)));
        }
    }

    let inner_cmd = format!("{env_prefix}{}", cli_parts.join(" "));
    if let Some(host) = profile
        .ssh_host
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let remote_cmd = if let Some(dir) = profile
            .ssh_dir
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            format!("cd {} && {}", shell_escape_single(dir), inner_cmd)
        } else {
            inner_cmd
        };
        format!(
            "ssh -t {} {}",
            shell_escape_single(host),
            shell_escape_single(&remote_cmd)
        )
    } else {
        inner_cmd
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failover_rotates_around_cooldowns_and_builds_ssh_or_profile_commands() {
        let mut reg = FailoverRegistry::default_seeded();
        reg.upsert_profile(FailoverProfile {
            id: "codex-alt".to_string(),
            label: "Codex Account #2".to_string(),
            kind: FleetTargetKind::CliProfileDir,
            cli: CliHarnessKind::Codex,
            model_override: Some("gpt-6-luna".to_string()),
            effort_override: Some("medium".to_string()),
            env_overrides: vec![(
                "CODEX_HOME".to_string(),
                "/home/farhat/.codex-alt".to_string(),
            )],
            ssh_host: None,
            ssh_dir: None,
            enabled: true,
            cooldown_until_epoch: 0,
        });
        reg.upsert_profile(FailoverProfile {
            id: "vps-node".to_string(),
            label: "Fleet VPS Agy".to_string(),
            kind: FleetTargetKind::SshRemote,
            cli: CliHarnessKind::Agy,
            model_override: None,
            effort_override: None,
            env_overrides: Vec::new(),
            ssh_host: Some("farhat@vps.local".to_string()),
            ssh_dir: Some("/srv/work".to_string()),
            enabled: true,
            cooldown_until_epoch: 0,
        });

        let now = 1_700_000_000;
        reg.mark_rate_limited("agy-hydrogen", 300, now);
        let next = reg
            .select_next_healthy(Some("agy-hydrogen"), Some(CliHarnessKind::Agy), now)
            .expect("next healthy");
        assert_eq!(next.id, "codex-luna");

        let alt_cmd = build_pty_launch_command(reg.profile("codex-alt").expect("alt"));
        assert!(alt_cmd.contains("CODEX_HOME='/home/farhat/.codex-alt'"));
        assert!(alt_cmd.contains("codex -m 'gpt-6-luna'"));

        let ssh_cmd = build_pty_launch_command(reg.profile("vps-node").expect("vps"));
        assert!(ssh_cmd.starts_with("ssh -t 'farhat@vps.local'"));
        assert!(ssh_cmd.contains("/srv/work") && ssh_cmd.contains("&& agy"));
    }
}
