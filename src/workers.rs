//! Pure-Rust headless worker runner & Leader-onboarding prompt builders.
//!
//! Each dynamically added worker gets its own background `PtyTerminal` (zero GTK terminal
//! widget on the card). The user only enters a name (or Leader creates one in Auto mode);
//! PF pings Leader to ask for CLI + model/effort + rules, then Leader configures & launches
//! the worker via `worker-setup`.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::harness_layer::{CliHarnessKind, UserHarnessConfigs, scan_proc_active_harness};
use crate::model::{WorkerLifecycle, WorkerRecord, WorkspaceData};
use crate::pty_term::{PtyLaunchConfig, PtyTerminal};
use crate::ui::terminal_view::pf_bashrc_script;

/// Wraps a background headless PTY for a single dynamic worker.
pub struct HeadlessWorkerSession {
    pub worker_id: String,
    pub worker_name: String,
    pub pty: Option<PtyTerminal>,
    sock_path: PathBuf,
    ctx_dir: PathBuf,
    pub last_dispatched_at: Option<std::time::Instant>,
}

impl std::fmt::Debug for HeadlessWorkerSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeadlessWorkerSession")
            .field("worker_id", &self.worker_id)
            .field("worker_name", &self.worker_name)
            .field("running", &self.pty.is_some())
            .finish()
    }
}

impl HeadlessWorkerSession {
    #[must_use]
    pub fn new(
        worker_id: impl Into<String>,
        worker_name: impl Into<String>,
        sock_path: PathBuf,
        ctx_dir: PathBuf,
    ) -> Self {
        Self {
            worker_id: worker_id.into(),
            worker_name: worker_name.into(),
            pty: None,
            sock_path,
            ctx_dir,
            last_dispatched_at: None,
        }
    }

    pub fn ensure_shell(&mut self) -> Result<(), String> {
        if self.pty.is_some() {
            return Ok(());
        }
        let _ = fs::create_dir_all(&self.ctx_dir);
        let rc_path = self.ctx_dir.join("pf-bashrc");
        let _ = fs::write(&rc_path, pf_bashrc_script());
        let cwd = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let mut env_vars = vec![
            ("PF_ROLE".to_string(), self.worker_id.clone()),
            ("PF_WORKER_ID".to_string(), self.worker_id.clone()),
            ("PF_WORKER_NAME".to_string(), self.worker_name.clone()),
            (
                "PF_IPC_SOCK".to_string(),
                self.sock_path.to_string_lossy().into_owned(),
            ),
            (
                "PF_CONTEXT_DIR".to_string(),
                self.ctx_dir.to_string_lossy().into_owned(),
            ),
        ];
        if let Ok(exe) = std::env::current_exe() {
            env_vars.push(("PF_BIN".to_string(), exe.to_string_lossy().into_owned()));
        }
        let cfg = PtyLaunchConfig {
            cwd: Some(cwd.to_string_lossy().into_owned()),
            rcfile_path: Some(rc_path.to_string_lossy().into_owned()),
            env_vars,
        };
        let pty = PtyTerminal::spawn_shell_with_config(100, 32, cfg, || {})
            .map_err(|e| format!("Failed to spawn worker PTY: {e}"))?;
        self.pty = Some(pty);
        Ok(())
    }

    #[must_use]
    pub fn child_pid(&self) -> Option<i32> {
        self.pty.as_ref().map(PtyTerminal::child_pid)
    }

    #[must_use]
    pub fn is_cli_alive(&self, cfg: &UserHarnessConfigs) -> bool {
        self.child_pid()
            .and_then(|pid| scan_proc_active_harness(pid, cfg))
            .is_some()
    }

    #[must_use]
    pub fn has_foreground_child(&self) -> bool {
        let Some(pid) = self.child_pid() else {
            return false;
        };
        let Ok(out) = Command::new("ps")
            .args(["-o", "pid=", "--ppid", &pid.to_string()])
            .output()
        else {
            return false;
        };
        !String::from_utf8_lossy(&out.stdout).trim().is_empty()
    }

    #[must_use]
    pub fn read_screen_text(&self, tail_lines: usize) -> String {
        self.pty
            .as_ref()
            .map(|p| p.read_screen_text(tail_lines.clamp(1, 500)))
            .unwrap_or_default()
    }

    pub fn send_input(&mut self, text: &str, press_enter: bool) {
        if let Some(pty) = self.pty.as_ref() {
            if !text.is_empty() {
                pty.write_bytes(text.as_bytes());
            }
            if press_enter {
                pty.write_bytes(b"\r");
                self.last_dispatched_at = Some(std::time::Instant::now());
            }
        }
    }

    pub fn send_ctrl_c(&self) {
        if let Some(pty) = self.pty.as_ref() {
            pty.write_bytes(b"\x03");
        }
    }

    pub fn restart_shell(&mut self) -> Result<(), String> {
        self.pty = None;
        self.ensure_shell()
    }

    pub fn shutdown(&mut self) {
        self.pty = None;
    }

    pub fn launch_configured(
        &mut self,
        worker: &WorkerRecord,
        ws: &WorkspaceData,
        bin_path: &Path,
        cli_flags: &BTreeMap<String, Vec<String>>,
    ) -> Result<String, String> {
        let cli = worker
            .cli
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| format!("Worker '{}' has no CLI configured yet.", worker.name))?;
        self.ensure_shell()?;

        // Write a dedicated system prompt file for this worker so Leader rules stay attached.
        let _ = fs::create_dir_all(&self.ctx_dir);
        let prompt_path = self.ctx_dir.join(format!("worker-{}-prompt.md", worker.id));
        let prompt_body = build_worker_system_prompt(worker, ws, bin_path);
        let _ = fs::write(&prompt_path, &prompt_body);

        let cmd = build_worker_launch_command(
            cli,
            worker.model.as_deref(),
            worker.effort.as_deref(),
            cli_flags,
            Some(&prompt_path),
        )?;
        self.send_input(&cmd, true);
        Ok(cmd)
    }
}

/// Builds the shell command line used to launch a headless worker CLI with configured
/// full-access flags, optional model, and optional thinking/effort level.
pub fn build_worker_launch_command(
    cli_raw: &str,
    model: Option<&str>,
    effort: Option<&str>,
    cli_flags: &BTreeMap<String, Vec<String>>,
    system_prompt_file: Option<&Path>,
) -> Result<String, String> {
    let Some(kind) = CliHarnessKind::parse(cli_raw) else {
        return Err(format!(
            "Unsupported worker CLI '{cli_raw}'. Use agy, codex, or claude."
        ));
    };
    let mut parts: Vec<String> = vec![kind.cmd_name().to_string()];

    // Apply user-configured full-access flags (or sensible defaults when omitted).
    let flags = cli_flags
        .get(kind.cmd_name())
        .cloned()
        .unwrap_or_else(|| match kind {
            CliHarnessKind::Agy | CliHarnessKind::Claude => {
                vec!["--dangerously-skip-permissions".to_string()]
            }
            CliHarnessKind::Codex => vec!["--full-auto".to_string()],
            CliHarnessKind::Opencode => Vec::new(),
        });
    for f in flags {
        let t = f.trim();
        if !t.is_empty() {
            parts.push(shell_quote(t));
        }
    }

    let model_clean = model.map(str::trim).filter(|s| !s.is_empty());
    let effort_clean = effort.map(str::trim).filter(|s| !s.is_empty());

    match kind {
        CliHarnessKind::Agy => {
            if let Some(m) = model_clean {
                let spec = match effort_clean {
                    Some(e) if !m.contains('(') && !m.contains('-') => format!("{m}-{e}"),
                    _ => m.to_string(),
                };
                parts.push("--model".to_string());
                parts.push(shell_quote(&spec));
            }
        }
        CliHarnessKind::Codex => {
            if let Some(m) = model_clean {
                parts.push("-m".to_string());
                parts.push(shell_quote(m));
            }
            if let Some(e) = effort_clean {
                parts.push("-c".to_string());
                parts.push(shell_quote(&format!("model_reasoning_effort=\"{e}\"")));
            }
        }
        CliHarnessKind::Claude => {
            if let Some(m) = model_clean {
                parts.push("--model".to_string());
                parts.push(shell_quote(m));
            }
            if let Some(prompt_path) = system_prompt_file {
                parts.push("--append-system-prompt-file".to_string());
                parts.push(shell_quote(&prompt_path.to_string_lossy()));
            }
        }
        CliHarnessKind::Opencode => {
            if let Some(m) = model_clean {
                parts.push("-m".to_string());
                parts.push(shell_quote(m));
            }
        }
    }

    Ok(parts.join(" "))
}

#[must_use]
pub fn shell_quote(raw: &str) -> String {
    if raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-_./:=@+,".contains(&b))
    {
        return raw.to_string();
    }
    format!("'{}'", raw.replace('\'', "'\"'\"'"))
}

/// Prompt injected into Leader's chat immediately after a worker is added by the user
/// (or created by Leader in Auto mode).
#[must_use]
pub fn build_worker_onboarding_prompt(worker: &WorkerRecord, bin_path: &Path) -> String {
    let ctl = bin_path.display();
    format!(
        "[PF] New worker '{}' (id: {}) was added to the Workers board and has no CLI/model yet. \
         Ask the user concisely: (1) which CLI to use (agy, codex, or claude), \
         (2) which model and thinking/effort level, and (3) any rules for {}. \
         Never guess a CLI or model the user has not explicitly picked. \
         Once they reply, configure and launch {} headless in full-access mode via: \
         \"{ctl}\" ctl worker-setup {} <cli> --model <model> --effort <effort> --rule \"<rule>\"",
        worker.name, worker.id, worker.name, worker.name, worker.id
    )
}

/// Alert sent straight to Leader whenever a headless worker hits login, quota, error, or block.
#[must_use]
pub fn build_worker_alert_prompt(
    worker: &WorkerRecord,
    state: WorkerLifecycle,
    reason: Option<&str>,
    bin_path: &Path,
) -> String {
    let ctl = bin_path.display();
    let why = reason.unwrap_or("needs attention");
    format!(
        "[PF ALERT] Worker '{}' (id: {}) hit {} ({why}). \
         Inspect its live output via \"{ctl}\" ctl worker-peek {} 40 and report clearly to the user.",
        worker.name,
        worker.id,
        state.label(),
        worker.id
    )
}

#[must_use]
pub fn build_worker_system_prompt(
    worker: &WorkerRecord,
    ws: &WorkspaceData,
    bin_path: &Path,
) -> String {
    let ctl = bin_path.display();
    let mut rules_txt = String::new();
    for r in &worker.rules {
        if !r.trim().is_empty() {
            rules_txt.push_str(&format!("- {}\n", r.trim()));
        }
    }
    for r in &ws.rules {
        if r.enabled {
            let scope = r.recipient_scope.to_ascii_lowercase();
            if scope.contains("all")
                || scope.contains(&worker.name.to_ascii_lowercase())
                || scope.contains(&worker.id.to_ascii_lowercase())
            {
                rules_txt.push_str(&format!("- [Workspace] {}\n", r.text.trim()));
            }
        }
    }
    if rules_txt.is_empty() {
        rules_txt.push_str("- (none set)\n");
    }
    format!(
        "# PF Headless Worker: {} ({})\n\n\
         You are a background worker managed by the PF Leader inside Productivity Workspace.\n\
         Complete assigned tasks directly and thoroughly.\n\
         When you finish a task, ALWAYS report back to the Leader with:\n\
         `\"{ctl}\" ctl report \"<concise summary>\" [optional_artifact_path]`\n\n\
         ## Rules\n{rules_txt}",
        worker.name, worker.id
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::default_personal_workspace;
    use crate::model::{WorkerCreator, default_worker_cli_flags};

    #[test]
    fn builds_full_access_launch_commands_for_all_clis() {
        let flags = default_worker_cli_flags();
        let agy = build_worker_launch_command("agy", Some("hydrogen"), Some("high"), &flags, None)
            .expect("agy cmd");
        assert!(agy.contains("agy"));
        assert!(agy.contains("--dangerously-skip-permissions"));
        assert!(agy.contains("--model hydrogen-high"));

        let codex = build_worker_launch_command("codex", Some("gpt-5"), Some("high"), &flags, None)
            .expect("codex cmd");
        assert!(codex.contains("--full-auto"));
        assert!(codex.contains("-m gpt-5"));
        assert!(codex.contains("model_reasoning_effort"));

        let claude = build_worker_launch_command("claude", Some("sonnet"), None, &flags, None)
            .expect("claude");
        assert!(claude.contains("--dangerously-skip-permissions"));
        assert!(claude.contains("--model sonnet"));
    }

    #[test]
    fn creates_and_resolves_dynamic_workers_by_id_or_name() {
        let mut ws = default_personal_workspace("personal");
        let w1 = ws.add_worker("Nova", WorkerCreator::User);
        let w2 = ws.add_worker("Scout", WorkerCreator::Leader);
        assert_eq!(w1.id, "w-1");
        assert_eq!(w2.id, "w-2");
        assert_eq!(ws.find_worker("nova").map(|w| w.id.as_str()), Some("w-1"));
        assert_eq!(
            ws.find_worker("w-2").map(|w| w.name.as_str()),
            Some("Scout")
        );

        let prompt = build_worker_onboarding_prompt(&w1, Path::new("/usr/bin/pf"));
        assert!(prompt.contains("Nova"));
        assert!(prompt.contains("worker-setup w-1"));
        assert!(prompt.contains("Never guess"));
    }
}
