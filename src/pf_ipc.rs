use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::harness_layer::{
    CliHarnessKind, DetectedHarness, LaunchContext, UserHarnessConfigs, build_role_system_prompt,
    normalize_effort, parse_model_and_effort, parse_role_str, prepare_harness_launch,
    write_launch_artifacts,
};
use crate::persistence::StateStore;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum PfRequest {
    GetWorkspace,
    SetSeat {
        role: String,
        display_name: String,
        backend_label: String,
        model_label: Option<String>,
        log_event: bool,
    },
    SetHarnessStandby {
        role: String,
        cli: String,
        exit_code: i32,
    },
    PrepareHarness {
        role: String,
        cli: String,
        cwd: String,
        args: Vec<String>,
        launch_id: String,
    },
    AgyHook {
        role: String,
        model_name: Option<String>,
        #[serde(default)]
        hook_event: Option<String>,
        #[serde(default)]
        fully_idle: Option<bool>,
        #[serde(default)]
        error: Option<String>,
    },
    DispatchTask {
        worker: String,
        brief: String,
        #[serde(default = "default_true")]
        submit_to_terminal: bool,
    },
    WorkerStatus {
        worker: Option<String>,
    },
    ReadWorkerScreen {
        worker: String,
        tail_lines: usize,
    },
    SendWorkerInput {
        worker: String,
        text: String,
        press_enter: bool,
    },
    LaunchWorkerHarness {
        worker: String,
        cli: String,
        args: Vec<String>,
    },
    InterruptWorker {
        worker: String,
    },
    ResetWorker {
        worker: String,
    },
    ReportWorkerResult {
        role: String,
        summary: String,
        artifact_path: Option<String>,
    },
    AddRule {
        scope: String,
        text: String,
    },
    ToggleRule {
        rule_id: String,
        enabled: bool,
    },
    PostPit {
        title: String,
        note: String,
    },
    AttachFile {
        path: String,
    },
    FocusPanel {
        panel_id: String,
    },
    LogEvent {
        summary: String,
    },
    SetAutoGreet {
        enabled: bool,
    },
    WorkerAdd {
        name: String,
        #[serde(default)]
        created_by: String,
    },
    WorkerSetup {
        worker: String,
        cli: String,
        #[serde(default)]
        model: Option<String>,
        #[serde(default)]
        effort: Option<String>,
        #[serde(default)]
        rules: Vec<String>,
    },
    WorkerRemove {
        worker: String,
    },
    SetAutoWorker {
        enabled: bool,
    },
    SetWorkerCliFlags {
        cli: String,
        flags: Vec<String>,
    },
    WaitWorker {
        worker: String,
        #[serde(default = "default_wait_secs")]
        timeout_secs: u64,
    },
    FailoverWorker {
        #[serde(default = "default_main_role")]
        role: String,
        #[serde(default)]
        target_id: Option<String>,
        #[serde(default)]
        reason: Option<String>,
    },
    FleetList,
    FleetAdd {
        label: String,
        cli: String,
        #[serde(default)]
        model_override: Option<String>,
        #[serde(default)]
        effort_override: Option<String>,
        #[serde(default)]
        env_key: Option<String>,
        #[serde(default)]
        env_val: Option<String>,
        #[serde(default)]
        ssh_host: Option<String>,
        #[serde(default)]
        ssh_dir: Option<String>,
    },
    SetAutoFailover {
        enabled: bool,
    },
    BridgeListApps {
        #[serde(default)]
        filter: Option<String>,
    },
    BridgeScaffold {
        slug: String,
        name: String,
        exec: String,
        #[serde(default)]
        desktop_id: String,
    },
    BridgeBuild {
        slug: String,
    },
    BridgeCall {
        slug: String,
        action: String,
        #[serde(default)]
        args_json: Option<String>,
    },
    BossStatus,
    BossOpen {
        #[serde(default)]
        target: Option<String>,
    },
    BossAsk {
        prompt: String,
        #[serde(default)]
        target: Option<String>,
        #[serde(default)]
        include_context: bool,
        #[serde(default)]
        include_evidence: bool,
        #[serde(default = "default_boss_timeout_secs")]
        timeout_secs: u64,
    },
    BossStop,
    BossEvidence,
    BossCouncil {
        prompt: String,
        #[serde(default = "default_boss_timeout_secs")]
        timeout_secs: u64,
    },
    ConnectorsList,
    ConnectorCall {
        connector: String,
        tool: String,
        #[serde(default)]
        args_json: Option<String>,
        #[serde(default)]
        confirmed: bool,
    },
    LayerHealth,
}

const fn default_boss_timeout_secs() -> u64 {
    120
}

const fn default_true() -> bool {
    true
}

const fn default_wait_secs() -> u64 {
    45
}

fn default_main_role() -> String {
    "main".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PfResponse {
    pub ok: bool,
    pub data: Value,
    #[serde(default)]
    pub error: Option<String>,
}

impl PfResponse {
    #[must_use]
    pub fn ok(data: Value) -> Self {
        Self {
            ok: true,
            data,
            error: None,
        }
    }

    #[must_use]
    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            data: Value::Null,
            error: Some(msg.into()),
        }
    }
}

pub type PendingIpcCall = (PfRequest, mpsc::SyncSender<PfResponse>);

pub struct PfIpcServer {
    pub ctx_dir: PathBuf,
    pub sock_path: PathBuf,
    shutdown: Arc<AtomicBool>,
    join_handle: Option<JoinHandle<()>>,
}

impl PfIpcServer {
    pub fn start(tx: mpsc::Sender<PendingIpcCall>) -> std::io::Result<Self> {
        let base = std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let ctx_dir = base.join(format!("pw-leader-{}", std::process::id()));
        Self::start_in_dir(ctx_dir, tx)
    }

    pub fn start_in_dir(
        ctx_dir: PathBuf,
        tx: mpsc::Sender<PendingIpcCall>,
    ) -> std::io::Result<Self> {
        fs::create_dir_all(&ctx_dir)?;
        let sock_path = ctx_dir.join("pf.sock");
        if sock_path.exists() {
            let _ = fs::remove_file(&sock_path);
        }
        let listener = UnixListener::bind(&sock_path)?;
        listener.set_nonblocking(true)?;

        let shutdown = Arc::new(AtomicBool::new(false));
        let shutdown_r = Arc::clone(&shutdown);
        let join_handle = std::thread::spawn(move || {
            while !shutdown_r.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let tx_c = tx.clone();
                        std::thread::spawn(move || handle_stream_client(stream, &tx_c));
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(Duration::from_millis(25));
                    }
                    Err(_) => {
                        std::thread::sleep(Duration::from_millis(50));
                    }
                }
            }
        });

        Ok(Self {
            ctx_dir,
            sock_path,
            shutdown,
            join_handle: Some(join_handle),
        })
    }
}

impl Drop for PfIpcServer {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Relaxed);
        if let Some(h) = self.join_handle.take() {
            let _ = h.join();
        }
        let _ = fs::remove_file(&self.sock_path);
        let _ = fs::remove_dir_all(&self.ctx_dir);
    }
}

fn handle_stream_client(mut stream: UnixStream, tx: &mpsc::Sender<PendingIpcCall>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut reader = BufReader::new(&stream);
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
        return;
    }

    let req: PfRequest = match serde_json::from_str(&line) {
        Ok(r) => r,
        Err(err) => {
            let _ = write_json_line(&mut stream, &PfResponse::err(format!("Bad request: {err}")));
            return;
        }
    };

    let (rep_tx, rep_rx) = mpsc::sync_channel(1);
    if tx.send((req, rep_tx)).is_err() {
        let _ = write_json_line(
            &mut stream,
            &PfResponse::err("Workspace UI main loop unavailable"),
        );
        return;
    }

    let resp = rep_rx
        .recv_timeout(Duration::from_secs(315))
        .unwrap_or_else(|_| PfResponse::err("Timed out waiting for workspace main loop"));
    let _ = write_json_line(&mut stream, &resp);
}

fn write_json_line<W: Write, T: Serialize>(w: &mut W, val: &T) -> std::io::Result<()> {
    let mut bytes = serde_json::to_vec(val)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    bytes.push(b'\n');
    w.write_all(&bytes)?;
    w.flush()
}

#[must_use]
pub fn discover_socket_path() -> Option<PathBuf> {
    if let Some(s) = std::env::var_os("PF_IPC_SOCK")
        && !s.is_empty()
    {
        let p = PathBuf::from(s);
        if p.exists() {
            return Some(p);
        }
    }
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    let Ok(entries) = fs::read_dir(runtime) else {
        return None;
    };
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("pw-leader-") {
            continue;
        }
        let sock = entry.path().join("pf.sock");
        if let Ok(meta) = fs::metadata(&sock) {
            let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
            if best.as_ref().is_none_or(|(t, _)| mtime > *t) {
                best = Some((mtime, sock));
            }
        }
    }
    best.map(|(_, p)| p)
}

pub fn send_request(sock_path: &Path, req: &PfRequest) -> Result<PfResponse, String> {
    let mut stream = UnixStream::connect(sock_path)
        .map_err(|e| format!("Failed connecting to {}: {e}", sock_path.display()))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(310)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    write_json_line(&mut stream, req).map_err(|e| format!("Failed writing IPC request: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|e| format!("Failed reading IPC response: {e}"))?;
    serde_json::from_str(&line).map_err(|e| format!("Invalid IPC response JSON: {e}"))
}

fn ipc_call(req: &PfRequest) -> Result<PfResponse, String> {
    let sock = discover_socket_path().ok_or_else(|| {
        "Productivity Workspace is not running (no PF_IPC_SOCK found)".to_string()
    })?;
    send_request(&sock, req)
}

/// Runs the MCP 2024-11-05 JSON-RPC 2.0 stdio server (`productivity-workspace --mcp`).
pub fn run_mcp_stdio() -> i32 {
    let stdin = std::io::stdin();
    let stdout = std::io::stdout();
    let mut out = stdout.lock();

    for line_res in stdin.lock().lines() {
        let Ok(line) = line_res else {
            break;
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };

        let id = msg.get("id").cloned();
        let method = msg.get("method").and_then(Value::as_str).unwrap_or("");

        // JSON-RPC notifications have no `id` and expect no reply.
        let Some(req_id) = id else {
            continue;
        };

        let response = match method {
            "initialize" => {
                let proto = msg
                    .pointer("/params/protocolVersion")
                    .and_then(Value::as_str)
                    .unwrap_or("2024-11-05");
                json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "protocolVersion": proto,
                        "capabilities": { "tools": {} },
                        "serverInfo": {
                            "name": "productivity-workspace-pf",
                            "version": env!("CARGO_PKG_VERSION")
                        }
                    }
                })
            }
            "ping" => json!({ "jsonrpc": "2.0", "id": req_id, "result": {} }),
            "tools/list" => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "result": { "tools": mcp_tool_definitions() }
            }),
            "tools/call" => {
                let name = msg
                    .pointer("/params/name")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let args = msg
                    .pointer("/params/arguments")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let (ok, text) = execute_mcp_tool(name, &args);
                json!({
                    "jsonrpc": "2.0",
                    "id": req_id,
                    "result": {
                        "content": [{ "type": "text", "text": text }],
                        "isError": !ok
                    }
                })
            }
            _ => json!({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {
                    "code": -32601,
                    "message": format!("Method not found: {method}")
                }
            }),
        };

        if write_json_line(&mut out, &response).is_err() {
            break;
        }
    }
    0
}

fn mcp_tool_definitions() -> Value {
    json!([
        {
            "name": "pf_get_workspace",
            "description": "Inspect live state of Productivity Workspace: 8 panels, seats, workers, standing rules, Pit pins, Work surface files, App bridges, and recent Work log events.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "pf_worker_status",
            "description": "Inspect the dynamic Workers board (all named workers, statuses, configured CLI/model/effort, tasks, done counts) and Leader terminal.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "worker": { "type": "string", "description": "Optional worker id (e.g. w-1), name, or 'leader'; omit for full roster." }
                }
            }
        },
        {
            "name": "pf_worker_add",
            "description": "Create a new named worker on the Workers board. IMPORTANT: Even in Auto-worker mode, ALWAYS ask the user once for which CLI (agy/codex/claude), model, and thinking/effort level to use before calling pf_worker_setup.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "name": { "type": "string", "description": "Short human name for the worker (e.g. Nova, Scout)." }
                },
                "required": ["name"]
            }
        },
        {
            "name": "pf_worker_setup",
            "description": "Configure and launch a headless worker in full-access mode after the user explicitly chooses its CLI, model, and effort level.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "worker": { "type": "string", "description": "Worker id (e.g. w-1) or name." },
                    "cli": { "type": "string", "enum": ["agy", "codex", "claude"] },
                    "model": { "type": "string", "description": "Exact model chosen by the user." },
                    "effort": { "type": "string", "description": "Thinking/effort level chosen by the user (e.g. low, medium, high, xhigh)." },
                    "rules": { "type": "array", "items": { "type": "string" }, "description": "Optional worker-specific rules." }
                },
                "required": ["worker", "cli"]
            }
        },
        {
            "name": "pf_worker_remove",
            "description": "Stop and remove a worker from the Workers board.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "worker": { "type": "string", "description": "Worker id (e.g. w-1) or name." }
                },
                "required": ["worker"]
            }
        },
        {
            "name": "pf_auto_worker",
            "description": "Toggle Auto-worker mode (lets Leader create named workers on its own; still ask the user once for each new worker's CLI and model).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "enabled": { "type": "boolean" }
                },
                "required": ["enabled"]
            }
        },
        {
            "name": "pf_dispatch_task",
            "description": "Delegate a task brief from Leader to a named worker (by id e.g. 'w-1' or name, or legacy 'main'/'desk'), inject it into the worker's headless PTY, update the Workers board, and record in Work log.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "worker": { "type": "string" },
                    "brief": { "type": "string", "description": "Clear actionable task brief for the worker." },
                    "submit_to_terminal": { "type": "boolean", "description": "Send the brief directly to the worker's headless PTY stdin (default true)." }
                },
                "required": ["worker", "brief"]
            }
        },
        {
            "name": "pf_read_worker_screen",
            "description": "Peek the live headless PTY screen contents and scrollback tail from a worker (by id/name or legacy 'main'/'desk').",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "worker": { "type": "string" },
                    "tail_lines": { "type": "integer", "description": "Maximum lines to return from the bottom (default 60)." }
                },
                "required": ["worker"]
            }
        },
        {
            "name": "pf_send_worker",
            "description": "Send raw prompt text, follow-up reply, or CLI command directly to a worker's headless PTY stdin.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "worker": { "type": "string" },
                    "text": { "type": "string" },
                    "press_enter": { "type": "boolean", "description": "Submit with Enter after pasting (default true)." }
                },
                "required": ["worker", "text"]
            }
        },
        {
            "name": "pf_launch_worker",
            "description": "Launch a CLI harness (agy, codex, claude, opencode) inside a worker PTY.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "worker": { "type": "string" },
                    "cli": { "type": "string", "enum": ["agy", "codex", "claude", "opencode"] },
                    "args": { "type": "array", "items": { "type": "string" } }
                },
                "required": ["worker", "cli"]
            }
        },
        {
            "name": "pf_interrupt_worker",
            "description": "Send Ctrl+C (^C) interrupt signal to a worker PTY.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "worker": { "type": "string" }
                },
                "required": ["worker"]
            }
        },
        {
            "name": "pf_reset_worker",
            "description": "Restart the bash PTY shell inside Main worker or Desk worker.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "worker": { "type": "string", "enum": ["main", "desk"] }
                },
                "required": ["worker"]
            }
        },
        {
            "name": "pf_report_worker_result",
            "description": "Report completed worker result, findings, or output artifact back to Leader, Pit/handoff, and Work log.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "summary": { "type": "string" },
                    "artifact_path": { "type": "string" }
                },
                "required": ["summary"]
            }
        },
        {
            "name": "pf_add_rule",
            "description": "Add a standing leader rule enforced across the workspace or a specific route (e.g. 'Astra -> Sol' or 'All').",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "scope": { "type": "string" },
                    "text": { "type": "string" }
                },
                "required": ["scope", "text"]
            }
        },
        {
            "name": "pf_toggle_rule",
            "description": "Enable or disable an existing standing leader rule by ID.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "rule_id": { "type": "string" },
                    "enabled": { "type": "boolean" }
                },
                "required": ["rule_id", "enabled"]
            }
        },
        {
            "name": "pf_post_pit",
            "description": "Pin a structured plan, decision, or checkpoint into the Pit panel.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "title": { "type": "string" },
                    "note": { "type": "string" }
                },
                "required": ["title", "note"]
            }
        },
        {
            "name": "pf_attach_file",
            "description": "Attach and preview a local file path on Work surface.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" }
                },
                "required": ["path"]
            }
        },
        {
            "name": "pf_focus_panel",
            "description": "Focus a panel in the UI ('leader', 'main-worker', 'desk-worker', 'pit', 'work-surface', 'app-bridges', 'skills-tools', 'work-log').",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "panel_id": { "type": "string" }
                },
                "required": ["panel_id"]
            }
        },
        {
            "name": "pf_log_event",
            "description": "Record a milestone or leader decision to Work log.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "summary": { "type": "string" }
                },
                "required": ["summary"]
            }
        },
        {
            "name": "pf_wait_worker",
            "description": "Wait (event-driven, up to 300s) until a worker transitions out of Working to Done (ready), Blocked (approval prompt), or RateLimited (quota error), returning turn state + screen tail.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "worker": { "type": "string", "enum": ["main", "desk"] },
                    "timeout_secs": { "type": "integer", "minimum": 1, "maximum": 300 }
                },
                "required": ["worker"]
            }
        },
        {
            "name": "pf_failover_worker",
            "description": "Rotate an agent seat ('main', 'desk', or 'leader') onto the next healthy fleet/account profile or a specific target_id after rate limits or quota errors.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "role": { "type": "string", "enum": ["main", "desk", "leader"] },
                    "target_id": { "type": "string" },
                    "reason": { "type": "string" }
                },
                "required": ["role"]
            }
        },
        {
            "name": "pf_fleet_list",
            "description": "List all configured CLI account profiles, alternate model seats, and SSH remote fleet targets with cooldown status.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "pf_fleet_add",
            "description": "Add a failover target (account config dir, model profile, or SSH remote host).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "label": { "type": "string" },
                    "cli": { "type": "string", "enum": ["agy", "codex", "claude", "opencode"] },
                    "model_override": { "type": "string" },
                    "effort_override": { "type": "string" },
                    "env_key": { "type": "string" },
                    "env_val": { "type": "string" },
                    "ssh_host": { "type": "string" },
                    "ssh_dir": { "type": "string" }
                },
                "required": ["label", "cli"]
            }
        },
        {
            "name": "pf_bridge_list_apps",
            "description": "List desktop apps installed on this PC and current compiled Rust bridges.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "filter": { "type": "string" }
                }
            }
        },
        {
            "name": "pf_bridge_scaffold",
            "description": "Scaffold a pure-Rust app bridge crate in ~/.local/share/productivity-workspace/bridges/<slug>/ so Leader can inspect/customize its Rust source.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "slug": { "type": "string" },
                    "name": { "type": "string" },
                    "exec": { "type": "string" },
                    "desktop_id": { "type": "string" }
                },
                "required": ["slug", "name", "exec"]
            }
        },
        {
            "name": "pf_bridge_build",
            "description": "Compile a scaffolded pure-Rust bridge crate offline via cargo build --release --offline and register its actions in Bridge Maker & App bridges.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "slug": { "type": "string" }
                },
                "required": ["slug"]
            }
        },
        {
            "name": "pf_bridge_call",
            "description": "Execute a compiled 4-tier Rust bridge action: Tier 0 (start_rpc, scene_info, run_bpy, import_reference, render_preview, dbus_call, cli_run), Tier 1 (probe, ui_skeleton, ui_tree, ui_click, ui_type, ui_wait), Tier 2 (pointer_tap, pointer_drag, pointer_scroll, press_key, type_text, ui_batch), Tier 3 (pixel_check, screenshot), plus launch/status/focus.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "slug": { "type": "string" },
                    "action": { "type": "string" },
                    "args_json": { "type": "string" }
                },
                "required": ["slug", "action"]
            }
        },
        {
            "name": "pf_boss_status",
            "description": "Inspect the embedded Web AI Boss tab inside the Leader card (URL, title, CDP port, ready/needs_login/challenge_blocked, auto mode, round counter).",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "pf_boss_open",
            "description": "Open or focus the embedded Web AI Boss tab inside the Leader card using a preset (gemini, chatgpt, claude, deepseek, grok) or URL.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "target": { "type": "string", "description": "Preset name or https:// URL (defaults to current Boss tab URL)." }
                }
            }
        },
        {
            "name": "pf_ask_boss",
            "description": "Send a message/report to the Boss Web AI tab inside the Leader card over pure-Rust CDP, wait for Boss to finish replying, and return Boss's review text directly.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "prompt": { "type": "string", "description": "Summary, results, files, or question for Boss." },
                    "target": { "type": "string", "description": "Optional preset or URL hint." },
                    "include_context": { "type": "boolean", "description": "Prepend compact PF workspace/workers context snapshot." },
                    "timeout_secs": { "type": "integer", "minimum": 5, "maximum": 300 }
                },
                "required": ["prompt"]
            }
        },
        {
            "name": "pf_boss_stop",
            "description": "Cancel any in-flight Boss ask call and reset the Leader↔Boss round counter.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "pf_boss_evidence",
            "description": "Build the live evidence packet (changed files, git diff stat, recent screenshots, Work log test/review signals).",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "pf_boss_council",
            "description": "Send the same prompt and live evidence packet to up to 2 open Boss tabs and compare their structured VERDICT outputs for agreement or SPLIT.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "prompt": { "type": "string" },
                    "timeout_secs": { "type": "integer", "minimum": 5, "maximum": 300 }
                },
                "required": ["prompt"]
            }
        },
        {
            "name": "pf_connectors_list",
            "description": "List Slot 10 MCP connectors (GitHub, Telegram, Gmail, Drive), their permission gates, enabled states, and declared tools.",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        },
        {
            "name": "pf_connector_call",
            "description": "Invoke a declarative Slot 10 connector tool respecting ReadOnly / DraftsOnly / ConfirmOutbound gates (Gmail send is hard-blocked).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "connector": { "type": "string", "description": "github | telegram | gmail | drive" },
                    "tool": { "type": "string" },
                    "args_json": { "type": "string" },
                    "confirmed": { "type": "boolean" }
                },
                "required": ["connector", "tool"]
            }
        },
        {
            "name": "pf_layer_health",
            "description": "Inspect live 6-layer Productivity Workspace health (UI, Core, Harness, Bridges, Wayland Runtime, OS Seams).",
            "inputSchema": { "type": "object", "properties": {}, "additionalProperties": false }
        }
    ])
}

fn current_env_role() -> String {
    std::env::var("PF_ROLE").unwrap_or_else(|_| "leader".to_string())
}

fn execute_mcp_tool(name: &str, args: &Value) -> (bool, String) {
    let req = match name {
        "pf_get_workspace" => PfRequest::GetWorkspace,
        "pf_worker_add" => {
            let name = args
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if name.is_empty() {
                return (false, "Missing non-empty 'name'".to_string());
            }
            PfRequest::WorkerAdd {
                name,
                created_by: "leader".to_string(),
            }
        }
        "pf_worker_setup" => {
            let worker = args
                .get("worker")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let cli = args
                .get("cli")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if worker.is_empty() || cli.is_empty() {
                return (false, "Missing 'worker' or 'cli'".to_string());
            }
            let model = args
                .get("model")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let effort = args
                .get("effort")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            let rules = args
                .get("rules")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            PfRequest::WorkerSetup {
                worker,
                cli,
                model,
                effort,
                rules,
            }
        }
        "pf_worker_remove" => {
            let worker = args
                .get("worker")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if worker.is_empty() {
                return (false, "Missing 'worker'".to_string());
            }
            PfRequest::WorkerRemove { worker }
        }
        "pf_auto_worker" => {
            let enabled = args
                .get("enabled")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            PfRequest::SetAutoWorker { enabled }
        }
        "pf_worker_status" => PfRequest::WorkerStatus {
            worker: args
                .get("worker")
                .and_then(Value::as_str)
                .map(ToString::to_string),
        },
        "pf_dispatch_task" => {
            let worker = args
                .get("worker")
                .and_then(Value::as_str)
                .unwrap_or("main")
                .to_string();
            let brief = args
                .get("brief")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if brief.is_empty() {
                return (false, "Missing non-empty 'brief'".to_string());
            }
            let submit_to_terminal = args
                .get("submit_to_terminal")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            PfRequest::DispatchTask {
                worker,
                brief,
                submit_to_terminal,
            }
        }
        "pf_read_worker_screen" => {
            let worker = args
                .get("worker")
                .and_then(Value::as_str)
                .unwrap_or("main")
                .to_string();
            let tail_lines = args
                .get("tail_lines")
                .and_then(Value::as_u64)
                .unwrap_or(60)
                .min(500) as usize;
            PfRequest::ReadWorkerScreen { worker, tail_lines }
        }
        "pf_send_worker" => {
            let worker = args
                .get("worker")
                .and_then(Value::as_str)
                .unwrap_or("main")
                .to_string();
            let text = args
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if text.trim().is_empty() {
                return (false, "Missing non-empty 'text'".to_string());
            }
            let press_enter = args
                .get("press_enter")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            PfRequest::SendWorkerInput {
                worker,
                text,
                press_enter,
            }
        }
        "pf_launch_worker" => {
            let worker = args
                .get("worker")
                .and_then(Value::as_str)
                .unwrap_or("main")
                .to_string();
            let cli = args
                .get("cli")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if cli.is_empty() {
                return (false, "Missing 'cli'".to_string());
            }
            let extra_args = args
                .get("args")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str().map(ToString::to_string))
                        .collect()
                })
                .unwrap_or_default();
            PfRequest::LaunchWorkerHarness {
                worker,
                cli,
                args: extra_args,
            }
        }
        "pf_interrupt_worker" => PfRequest::InterruptWorker {
            worker: args
                .get("worker")
                .and_then(Value::as_str)
                .unwrap_or("main")
                .to_string(),
        },
        "pf_reset_worker" => PfRequest::ResetWorker {
            worker: args
                .get("worker")
                .and_then(Value::as_str)
                .unwrap_or("main")
                .to_string(),
        },
        "pf_report_worker_result" => {
            let summary = args
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if summary.is_empty() {
                return (false, "Missing 'summary'".to_string());
            }
            let artifact_path = args
                .get("artifact_path")
                .and_then(Value::as_str)
                .map(ToString::to_string)
                .filter(|s| !s.trim().is_empty());
            PfRequest::ReportWorkerResult {
                role: current_env_role(),
                summary,
                artifact_path,
            }
        }
        "pf_add_rule" => {
            let scope = args
                .get("scope")
                .and_then(Value::as_str)
                .unwrap_or("All")
                .to_string();
            let text = args
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if text.is_empty() {
                return (false, "Missing rule 'text'".to_string());
            }
            PfRequest::AddRule { scope, text }
        }
        "pf_toggle_rule" => {
            let rule_id = args
                .get("rule_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let enabled = args.get("enabled").and_then(Value::as_bool).unwrap_or(true);
            PfRequest::ToggleRule { rule_id, enabled }
        }
        "pf_post_pit" => {
            let title = args
                .get("title")
                .and_then(Value::as_str)
                .unwrap_or("Leader note")
                .to_string();
            let note = args
                .get("note")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            PfRequest::PostPit { title, note }
        }
        "pf_attach_file" => {
            let path = args
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if path.is_empty() {
                return (false, "Missing 'path'".to_string());
            }
            PfRequest::AttachFile { path }
        }
        "pf_focus_panel" => {
            let panel_id = args
                .get("panel_id")
                .and_then(Value::as_str)
                .unwrap_or("leader")
                .to_string();
            PfRequest::FocusPanel { panel_id }
        }
        "pf_log_event" => {
            let summary = args
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            if summary.is_empty() {
                return (false, "Missing 'summary'".to_string());
            }
            PfRequest::LogEvent { summary }
        }
        "pf_wait_worker" => {
            let worker = args
                .get("worker")
                .and_then(Value::as_str)
                .unwrap_or("main")
                .to_string();
            let timeout_secs = args
                .get("timeout_secs")
                .and_then(Value::as_u64)
                .unwrap_or(45)
                .clamp(1, 120);
            PfRequest::WaitWorker {
                worker,
                timeout_secs,
            }
        }
        "pf_failover_worker" => {
            let role = args
                .get("role")
                .and_then(Value::as_str)
                .unwrap_or("main")
                .to_string();
            let target_id = args
                .get("target_id")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            let reason = args
                .get("reason")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            PfRequest::FailoverWorker {
                role,
                target_id,
                reason,
            }
        }
        "pf_fleet_list" => PfRequest::FleetList,
        "pf_fleet_add" => {
            let label = args
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_string();
            let cli = args
                .get("cli")
                .and_then(Value::as_str)
                .unwrap_or("codex")
                .to_string();
            if label.is_empty() {
                return (false, "Missing 'label'".to_string());
            }
            PfRequest::FleetAdd {
                label,
                cli,
                model_override: args
                    .get("model_override")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                effort_override: args
                    .get("effort_override")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                env_key: args
                    .get("env_key")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                env_val: args
                    .get("env_val")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                ssh_host: args
                    .get("ssh_host")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                ssh_dir: args
                    .get("ssh_dir")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
            }
        }
        "pf_bridge_list_apps" => PfRequest::BridgeListApps {
            filter: args
                .get("filter")
                .and_then(Value::as_str)
                .map(ToString::to_string),
        },
        "pf_bridge_scaffold" => {
            let slug = args
                .get("slug")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let name = args
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let exec = args
                .get("exec")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let desktop_id = args
                .get("desktop_id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if slug.is_empty() || name.is_empty() || exec.is_empty() {
                return (false, "Missing 'slug', 'name', or 'exec'".to_string());
            }
            PfRequest::BridgeScaffold {
                slug,
                name,
                exec,
                desktop_id,
            }
        }
        "pf_bridge_build" => {
            let slug = args
                .get("slug")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if slug.is_empty() {
                return (false, "Missing 'slug'".to_string());
            }
            PfRequest::BridgeBuild { slug }
        }
        "pf_bridge_call" => {
            let slug = args
                .get("slug")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let action = args
                .get("action")
                .and_then(Value::as_str)
                .unwrap_or("status")
                .to_string();
            let args_json = args
                .get("args_json")
                .and_then(Value::as_str)
                .map(ToString::to_string);
            if slug.is_empty() {
                return (false, "Missing 'slug'".to_string());
            }
            PfRequest::BridgeCall {
                slug,
                action,
                args_json,
            }
        }
        "pf_boss_status" => PfRequest::BossStatus,
        "pf_boss_open" => PfRequest::BossOpen {
            target: args
                .get("target")
                .and_then(Value::as_str)
                .map(ToString::to_string),
        },
        "pf_ask_boss" => {
            let prompt = args
                .get("prompt")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if prompt.trim().is_empty() {
                return (false, "Missing 'prompt'".to_string());
            }
            PfRequest::BossAsk {
                prompt,
                target: args
                    .get("target")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                include_context: args
                    .get("include_context")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                include_evidence: args
                    .get("include_evidence")
                    .and_then(Value::as_bool)
                    .unwrap_or(true),
                timeout_secs: args
                    .get("timeout_secs")
                    .and_then(Value::as_u64)
                    .unwrap_or(120)
                    .clamp(5, 300),
            }
        }
        "pf_boss_stop" => PfRequest::BossStop,
        "pf_boss_evidence" => PfRequest::BossEvidence,
        "pf_boss_council" => {
            let prompt = args
                .get("prompt")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if prompt.trim().is_empty() {
                return (false, "Missing 'prompt'".to_string());
            }
            PfRequest::BossCouncil {
                prompt,
                timeout_secs: args
                    .get("timeout_secs")
                    .and_then(Value::as_u64)
                    .unwrap_or(120)
                    .clamp(5, 300),
            }
        }
        "pf_connectors_list" => PfRequest::ConnectorsList,
        "pf_connector_call" => {
            let connector = args
                .get("connector")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            let tool = args
                .get("tool")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            if connector.is_empty() || tool.is_empty() {
                return (false, "Missing 'connector' or 'tool'".to_string());
            }
            PfRequest::ConnectorCall {
                connector,
                tool,
                args_json: args
                    .get("args_json")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                confirmed: args
                    .get("confirmed")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            }
        }
        "pf_layer_health" => PfRequest::LayerHealth,
        other => return (false, format!("Unknown tool: {other}")),
    };

    match ipc_call(&req) {
        Ok(resp) if resp.ok => (
            true,
            serde_json::to_string_pretty(&resp.data).unwrap_or_else(|_| "ok".to_string()),
        ),
        Ok(resp) => (
            false,
            resp.error
                .unwrap_or_else(|| "Workspace operation failed".to_string()),
        ),
        Err(err) => (false, err),
    }
}

/// Executes `productivity-workspace ctl <subcommand> ...`.
pub fn run_ctl_cli(args: &[String]) -> i32 {
    let sub = args.first().map(String::as_str).unwrap_or("help");
    match sub {
        "status" => print_ipc_result(&PfRequest::GetWorkspace),
        "worker-status" => print_ipc_result(&PfRequest::WorkerStatus {
            worker: args.get(1).cloned(),
        }),
        "worker-read" => {
            let Some(worker) = args.get(1) else {
                eprintln!("Usage: ctl worker-read <main|desk> [lines]");
                return 2;
            };
            let tail_lines = args
                .get(2)
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(60);
            print_ipc_result(&PfRequest::ReadWorkerScreen {
                worker: worker.clone(),
                tail_lines,
            })
        }
        "worker-send" => {
            let Some(worker) = args.get(1) else {
                eprintln!("Usage: ctl worker-send <main|desk> [--no-enter] <text...>");
                return 2;
            };
            let (press_enter, start_idx) = if args.get(2).map(String::as_str) == Some("--no-enter")
            {
                (false, 3)
            } else {
                (true, 2)
            };
            if args.len() <= start_idx {
                eprintln!("Usage: ctl worker-send <main|desk> [--no-enter] <text...>");
                return 2;
            }
            print_ipc_result(&PfRequest::SendWorkerInput {
                worker: worker.clone(),
                text: args[start_idx..].join(" "),
                press_enter,
            })
        }
        "worker-launch" => {
            let (Some(worker), Some(cli)) = (args.get(1), args.get(2)) else {
                eprintln!(
                    "Usage: ctl worker-launch <main|desk> <agy|codex|claude|opencode> [args...]"
                );
                return 2;
            };
            print_ipc_result(&PfRequest::LaunchWorkerHarness {
                worker: worker.clone(),
                cli: cli.clone(),
                args: args[3..].to_vec(),
            })
        }
        "worker-ctrl-c" => {
            let Some(worker) = args.get(1) else {
                eprintln!("Usage: ctl worker-ctrl-c <main|desk>");
                return 2;
            };
            print_ipc_result(&PfRequest::InterruptWorker {
                worker: worker.clone(),
            })
        }
        "worker-reset" => {
            let Some(worker) = args.get(1) else {
                eprintln!("Usage: ctl worker-reset <main|desk>");
                return 2;
            };
            print_ipc_result(&PfRequest::ResetWorker {
                worker: worker.clone(),
            })
        }
        "report" => {
            let Some(summary) = args.get(1) else {
                eprintln!("Usage: ctl report <summary> [artifact_path]");
                return 2;
            };
            print_ipc_result(&PfRequest::ReportWorkerResult {
                role: current_env_role(),
                summary: summary.clone(),
                artifact_path: args.get(2).cloned().filter(|s| !s.trim().is_empty()),
            })
        }
        "seat" => {
            let Some(display_name) = args.get(1) else {
                eprintln!("Usage: ctl seat <name> <cli> [model_label]");
                return 2;
            };
            let backend_label = args.get(2).cloned().unwrap_or_else(|| "cli".to_string());
            let model_label = args.get(3).cloned();
            print_ipc_result(&PfRequest::SetSeat {
                role: current_env_role(),
                display_name: display_name.clone(),
                backend_label,
                model_label,
                log_event: true,
            })
        }
        "worker-add" => {
            let name = args[1..].join(" ").trim().to_string();
            if name.is_empty() {
                eprintln!("Usage: ctl worker-add <name>");
                return 2;
            }
            print_ipc_result(&PfRequest::WorkerAdd {
                name,
                created_by: "leader".to_string(),
            })
        }
        "worker-setup" => {
            let (Some(worker), Some(cli)) = (args.get(1), args.get(2)) else {
                eprintln!(
                    "Usage: ctl worker-setup <id|name> <cli> [--model <m>] [--effort <e>] [--rule <r>]..."
                );
                return 2;
            };
            let mut model = None;
            let mut effort = None;
            let mut rules = Vec::new();
            let mut i = 3;
            while i < args.len() {
                match args[i].as_str() {
                    "--model" | "-m" => {
                        if let Some(v) = args.get(i + 1) {
                            model = Some(v.clone());
                            i += 2;
                        } else {
                            i += 1;
                        }
                    }
                    "--effort" | "-e" => {
                        if let Some(v) = args.get(i + 1) {
                            effort = Some(v.clone());
                            i += 2;
                        } else {
                            i += 1;
                        }
                    }
                    "--rule" | "-r" => {
                        if let Some(v) = args.get(i + 1) {
                            rules.push(v.clone());
                            i += 2;
                        } else {
                            i += 1;
                        }
                    }
                    _ => i += 1,
                }
            }
            print_ipc_result(&PfRequest::WorkerSetup {
                worker: worker.clone(),
                cli: cli.clone(),
                model,
                effort,
                rules,
            })
        }
        "worker-remove" => {
            let Some(worker) = args.get(1) else {
                eprintln!("Usage: ctl worker-remove <id|name>");
                return 2;
            };
            print_ipc_result(&PfRequest::WorkerRemove {
                worker: worker.clone(),
            })
        }
        "worker-peek" => {
            let Some(worker) = args.get(1) else {
                eprintln!("Usage: ctl worker-peek <id|name> [tail_lines]");
                return 2;
            };
            let tail_lines = args
                .get(2)
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(60);
            print_ipc_result(&PfRequest::ReadWorkerScreen {
                worker: worker.clone(),
                tail_lines,
            })
        }
        "auto-worker" => {
            let enabled = matches!(
                args.get(1).map(|s| s.to_ascii_lowercase()).as_deref(),
                Some("on" | "1" | "true" | "yes")
            );
            print_ipc_result(&PfRequest::SetAutoWorker { enabled })
        }
        "worker-flags" => {
            let Some(cli) = args.get(1) else {
                eprintln!("Usage: ctl worker-flags <agy|codex|claude> [flags...]");
                return 2;
            };
            print_ipc_result(&PfRequest::SetWorkerCliFlags {
                cli: cli.clone(),
                flags: args[2..].to_vec(),
            })
        }
        "dispatch" => {
            let Some(worker) = args.get(1) else {
                eprintln!("Usage: ctl dispatch <worker-id|name|main|desk> <brief...>");
                return 2;
            };
            if args.len() < 3 {
                eprintln!("Usage: ctl dispatch <worker-id|name|main|desk> <brief...>");
                return 2;
            }
            let brief = args[2..].join(" ");
            print_ipc_result(&PfRequest::DispatchTask {
                worker: worker.clone(),
                brief,
                submit_to_terminal: true,
            })
        }
        "rule-add" => {
            if args.len() < 3 {
                eprintln!("Usage: ctl rule-add <scope> <text...>");
                return 2;
            }
            let scope = args[1].clone();
            let text = args[2..].join(" ");
            print_ipc_result(&PfRequest::AddRule { scope, text })
        }
        "pit" => {
            if args.len() < 3 {
                eprintln!("Usage: ctl pit <title> <note...>");
                return 2;
            }
            let title = args[1].clone();
            let note = args[2..].join(" ");
            print_ipc_result(&PfRequest::PostPit { title, note })
        }
        "attach" => {
            let Some(path) = args.get(1) else {
                eprintln!("Usage: ctl attach <path>");
                return 2;
            };
            print_ipc_result(&PfRequest::AttachFile { path: path.clone() })
        }
        "focus" => {
            let Some(panel_id) = args.get(1) else {
                eprintln!("Usage: ctl focus <panel_id>");
                return 2;
            };
            print_ipc_result(&PfRequest::FocusPanel {
                panel_id: panel_id.clone(),
            })
        }
        "log" => {
            if args.len() < 2 {
                eprintln!("Usage: ctl log <summary...>");
                return 2;
            }
            print_ipc_result(&PfRequest::LogEvent {
                summary: args[1..].join(" "),
            })
        }
        "auto-greet" => match args.get(1).map(String::as_str) {
            Some("on" | "1" | "true") => {
                print_ipc_result(&PfRequest::SetAutoGreet { enabled: true })
            }
            Some("off" | "0" | "false") => {
                print_ipc_result(&PfRequest::SetAutoGreet { enabled: false })
            }
            _ => {
                eprintln!("Usage: ctl auto-greet <on|off>");
                2
            }
        },
        "worker-wait" => {
            let Some(worker) = args.get(1) else {
                eprintln!("Usage: ctl worker-wait <main|desk> [timeout_secs]");
                return 2;
            };
            let timeout_secs = args
                .get(2)
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(45)
                .clamp(1, 120);
            print_ipc_result(&PfRequest::WaitWorker {
                worker: worker.clone(),
                timeout_secs,
            })
        }
        "failover" => {
            let role = args.get(1).cloned().unwrap_or_else(|| "main".to_string());
            let target_id = args.get(2).cloned().filter(|s| s != "-");
            let reason = if args.len() > 3 {
                Some(args[3..].join(" "))
            } else {
                None
            };
            print_ipc_result(&PfRequest::FailoverWorker {
                role,
                target_id,
                reason,
            })
        }
        "fleet-list" => print_ipc_result(&PfRequest::FleetList),
        "fleet-add" => {
            let (Some(label), Some(cli)) = (args.get(1), args.get(2)) else {
                eprintln!(
                    "Usage: ctl fleet-add <label> <cli> [model_override|-] [ssh_host|-] [ssh_dir]"
                );
                return 2;
            };
            let model_override = args.get(3).filter(|s| *s != "-").cloned();
            let ssh_host = args.get(4).filter(|s| *s != "-").cloned();
            let ssh_dir = args.get(5).cloned();
            print_ipc_result(&PfRequest::FleetAdd {
                label: label.clone(),
                cli: cli.clone(),
                model_override,
                effort_override: None,
                env_key: None,
                env_val: None,
                ssh_host,
                ssh_dir,
            })
        }
        "auto-failover" => match args.get(1).map(String::as_str) {
            Some("on" | "1" | "true") => {
                print_ipc_result(&PfRequest::SetAutoFailover { enabled: true })
            }
            Some("off" | "0" | "false") => {
                print_ipc_result(&PfRequest::SetAutoFailover { enabled: false })
            }
            _ => {
                eprintln!("Usage: ctl auto-failover <on|off>");
                2
            }
        },
        "bridge-apps" => print_ipc_result(&PfRequest::BridgeListApps {
            filter: args.get(1).cloned(),
        }),
        "bridge-scaffold" => {
            if args.len() < 4 {
                eprintln!("Usage: ctl bridge-scaffold <slug> <name> <exec> [desktop_id]");
                return 2;
            }
            print_ipc_result(&PfRequest::BridgeScaffold {
                slug: args[1].clone(),
                name: args[2].clone(),
                exec: args[3].clone(),
                desktop_id: args.get(4).cloned().unwrap_or_default(),
            })
        }
        "bridge-build" => {
            let Some(slug) = args.get(1) else {
                eprintln!("Usage: ctl bridge-build <slug>");
                return 2;
            };
            print_ipc_result(&PfRequest::BridgeBuild { slug: slug.clone() })
        }
        "bridge-call" => {
            let (Some(slug), Some(action)) = (args.get(1), args.get(2)) else {
                eprintln!("Usage: ctl bridge-call <slug> <action> [args_json]");
                return 2;
            };
            let args_json = if args.len() > 3 {
                Some(args[3..].join(" "))
            } else {
                None
            };
            print_ipc_result(&PfRequest::BridgeCall {
                slug: slug.clone(),
                action: action.clone(),
                args_json,
            })
        }
        "boss-status" => print_ipc_result(&PfRequest::BossStatus),
        "boss-open" => print_ipc_result(&PfRequest::BossOpen {
            target: args.get(1).cloned(),
        }),
        "boss-stop" => print_ipc_result(&PfRequest::BossStop),
        "boss-evidence" => print_ipc_result(&PfRequest::BossEvidence),
        "layer-health" => print_ipc_result(&PfRequest::LayerHealth),
        "connectors-list" => print_ipc_result(&PfRequest::ConnectorsList),
        "connector-call" => {
            if args.len() < 3 {
                eprintln!(
                    "Usage: ctl connector-call <github|telegram|gmail|drive> <tool> [args_json] [--confirm]"
                );
                return 2;
            }
            let connector = args[1].clone();
            let tool = args[2].clone();
            let confirmed = args.iter().any(|a| a == "--confirm" || a == "--yes");
            let args_json = args.get(3).filter(|a| !a.starts_with("--")).cloned();
            print_ipc_result(&PfRequest::ConnectorCall {
                connector,
                tool,
                args_json,
                confirmed,
            })
        }
        "boss-council" => {
            if args.len() < 2 {
                eprintln!("Usage: ctl boss-council \"<prompt>\" [--timeout <secs>]");
                return 2;
            }
            let mut prompt_parts = Vec::new();
            let mut timeout_secs = 120u64;
            let mut i = 1;
            while i < args.len() {
                if args[i] == "--timeout"
                    && let Some(v) = args.get(i + 1).and_then(|s| s.parse::<u64>().ok())
                {
                    timeout_secs = v.clamp(5, 300);
                    i += 1;
                } else {
                    prompt_parts.push(args[i].clone());
                }
                i += 1;
            }
            let prompt = prompt_parts.join(" ");
            if prompt.trim().is_empty() {
                eprintln!("Prompt cannot be empty");
                return 2;
            }
            print_ipc_result(&PfRequest::BossCouncil {
                prompt,
                timeout_secs,
            })
        }
        "ask-boss" => {
            if args.len() < 2 {
                eprintln!(
                    "Usage: ctl ask-boss \"<prompt>\" [--ctx] [--no-evidence] [--timeout <secs>] [--target <preset|url>]"
                );
                return 2;
            }
            let mut prompt_parts = Vec::new();
            let mut include_context = false;
            let mut include_evidence = true;
            let mut timeout_secs = 120u64;
            let mut target = None;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--ctx" | "--context" => include_context = true,
                    "--no-evidence" => include_evidence = false,
                    "--timeout" => {
                        if let Some(v) = args.get(i + 1).and_then(|s| s.parse::<u64>().ok()) {
                            timeout_secs = v.clamp(5, 300);
                            i += 1;
                        }
                    }
                    "--target" => {
                        if let Some(v) = args.get(i + 1) {
                            target = Some(v.clone());
                            i += 1;
                        }
                    }
                    other => prompt_parts.push(other.to_string()),
                }
                i += 1;
            }
            let prompt = prompt_parts.join(" ");
            if prompt.trim().is_empty() {
                eprintln!("Prompt cannot be empty");
                return 2;
            }
            print_ipc_result(&PfRequest::BossAsk {
                prompt,
                target,
                include_context,
                include_evidence,
                timeout_secs,
            })
        }
        "prepare-harness" => run_prepare_harness_ctl(&args[1..]),
        "harness-ended" => {
            let cli = args.get(1).cloned().unwrap_or_default();
            let exit_code = args.get(2).and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);
            let _ = ipc_call(&PfRequest::SetHarnessStandby {
                role: current_env_role(),
                cli,
                exit_code,
            });
            0
        }
        "agy-hook" => run_agy_hook_ctl(&args[1..]),
        _ => {
            eprintln!(
                "Usage: productivity-workspace ctl <status|layer-health|connectors-list|connector-call|boss-status|boss-open|boss-evidence|boss-council|ask-boss|boss-stop|worker-add|worker-setup|worker-remove|worker-peek|auto-worker|worker-flags|worker-status|worker-wait|worker-read|worker-send|worker-launch|worker-ctrl-c|worker-reset|failover|fleet-list|fleet-add|auto-failover|bridge-apps|bridge-scaffold|bridge-build|bridge-call|dispatch|report|rule-add|pit|attach|focus|log|auto-greet>"
            );
            2
        }
    }
}

fn print_ipc_result(req: &PfRequest) -> i32 {
    match ipc_call(req) {
        Ok(resp) if resp.ok => {
            println!(
                "{}",
                serde_json::to_string_pretty(&resp.data).unwrap_or_else(|_| "{}".to_string())
            );
            0
        }
        Ok(resp) => {
            eprintln!("{}", resp.error.unwrap_or_else(|| "Error".to_string()));
            1
        }
        Err(err) => {
            eprintln!("{err}");
            1
        }
    }
}

fn run_prepare_harness_ctl(args: &[String]) -> i32 {
    let Some(cli_name) = args.first() else {
        return 2;
    };
    let cwd = args.get(1).cloned().unwrap_or_else(|| ".".to_string());
    let launch_id = args
        .get(2)
        .cloned()
        .unwrap_or_else(|| "launch-0".to_string());
    let cli_args = if args.get(3).map(String::as_str) == Some("--") {
        args[4..].to_vec()
    } else if args.len() > 3 {
        args[3..].to_vec()
    } else {
        Vec::new()
    };
    let role_str = current_env_role();

    if let Ok(resp) = ipc_call(&PfRequest::PrepareHarness {
        role: role_str.clone(),
        cli: cli_name.clone(),
        cwd,
        args: cli_args.clone(),
        launch_id: launch_id.clone(),
    }) && resp.ok
    {
        if let Some(p) = resp.data.get("prefix").and_then(Value::as_str) {
            println!("{p}");
        }
        return 0;
    }

    // Fallback offline preparation when GUI IPC is unreachable so shell commands still run cleanly.
    let Some(cli) = CliHarnessKind::parse(cli_name) else {
        return 1;
    };
    let role = parse_role_str(&role_str);
    let ctx_dir = std::env::var_os("PF_CONTEXT_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::temp_dir().join(format!("pw-leader-{}", std::process::id())));
    let bin = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("productivity-workspace"));
    let sock = discover_socket_path().unwrap_or_else(|| ctx_dir.join("pf.sock"));
    let store = StateStore::from_env_or_xdg();
    let ws = store
        .load_workspace("personal")
        .unwrap_or_else(|_| crate::geometry::default_personal_workspace("personal"));
    let cfg = UserHarnessConfigs::from_env();
    let auto_greet = std::env::var("PF_AUTO_GREET")
        .map(|v| v != "0" && v != "false")
        .unwrap_or(true);
    let lctx = LaunchContext {
        role,
        bin_path: &bin,
        sock_path: &sock,
        ctx_dir: &ctx_dir,
        auto_greet,
    };
    let Ok(prep) = prepare_harness_launch(cli, &cli_args, &ws, &cfg, &lctx) else {
        return 1;
    };
    if write_launch_artifacts(&ctx_dir, &launch_id, &prep).is_err() {
        return 1;
    }
    println!("{launch_id}");
    0
}

fn run_agy_hook_ctl(args: &[String]) -> i32 {
    let mut role_str = current_env_role();
    let mut idx = 0;
    while idx < args.len() {
        if args[idx] == "--role"
            && let Some(r) = args.get(idx + 1)
        {
            role_str = r.clone();
            break;
        } else if let Some(r) = args[idx].strip_prefix("--role=") {
            role_str = r.to_string();
            break;
        }
        idx += 1;
    }

    let mut input = String::new();
    let _ = std::io::Read::read_to_string(&mut std::io::stdin(), &mut input);
    let parsed: Option<Value> = serde_json::from_str(&input).ok();
    let hook_event = parsed
        .as_ref()
        .and_then(|v| v.get("hookEventName"))
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let model_name = parsed
        .as_ref()
        .and_then(|v| v.get("modelName"))
        .and_then(Value::as_str)
        .map(ToString::to_string);
    let fully_idle = parsed
        .as_ref()
        .and_then(|v| v.get("fullyIdle"))
        .and_then(Value::as_bool);
    let error = parsed
        .as_ref()
        .and_then(|v| v.get("error"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .map(ToString::to_string);

    let is_session_start = hook_event
        .as_deref()
        .is_none_or(|ev| ev.eq_ignore_ascii_case("SessionStart"));

    if let Ok(resp) = ipc_call(&PfRequest::AgyHook {
        role: role_str.clone(),
        model_name: model_name.clone(),
        hook_event,
        fully_idle,
        error,
    }) && resp.ok
    {
        if !is_session_start {
            println!("{{}}");
            return 0;
        }
        if let Some(sys_msg) = resp.data.get("systemMessage").and_then(Value::as_str) {
            let out = json!({
                "injectSteps": [
                    {
                        "systemMessage": {
                            "systemMessage": sys_msg
                        }
                    }
                ]
            });
            println!("{out}");
            return 0;
        }
    }

    if !is_session_start {
        println!("{{}}");
        return 0;
    }

    // Fallback to context file on disk if socket unavailable.
    let role = parse_role_str(&role_str);
    let sys_msg = std::env::var_os("PF_CONTEXT_DIR")
        .map(PathBuf::from)
        .and_then(|d| fs::read_to_string(d.join(role.panel_id()).join("pf-role-system.md")).ok())
        .unwrap_or_else(|| {
            let detected = model_name
                .as_deref()
                .map(|m| {
                    let (p, e) = parse_model_and_effort(m);
                    DetectedHarness {
                        cli: CliHarnessKind::Agy,
                        display_name: p,
                        thinking: e.map(|x| normalize_effort(&x)),
                        raw_model: Some(m.to_string()),
                    }
                })
                .unwrap_or_else(|| UserHarnessConfigs::from_env().detect(CliHarnessKind::Agy, &[]));
            let store = StateStore::from_env_or_xdg();
            let ws = store
                .load_workspace("personal")
                .unwrap_or_else(|_| crate::geometry::default_personal_workspace("personal"));
            let bin =
                std::env::current_exe().unwrap_or_else(|_| PathBuf::from("productivity-workspace"));
            build_role_system_prompt(role, &ws, &detected, &bin)
        });

    let out = json!({
        "injectSteps": [
            {
                "systemMessage": {
                    "systemMessage": sys_msg
                }
            }
        ]
    });
    println!("{out}");
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn ipc_server_roundtrips_request_and_response() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("pw-ipc-test-{}-{nanos}", std::process::id()));
        let (tx, rx) = mpsc::channel::<PendingIpcCall>();
        let server = PfIpcServer::start_in_dir(dir.clone(), tx).expect("bind socket");

        let handler = std::thread::spawn(move || {
            let (req, rep) = rx.recv_timeout(Duration::from_secs(2)).expect("recv req");
            assert!(matches!(req, PfRequest::GetWorkspace));
            let _ = rep.send(PfResponse::ok(json!({ "leader": "hydrogen" })));
        });

        let resp = send_request(&server.sock_path, &PfRequest::GetWorkspace).expect("client rpc");
        assert!(resp.ok);
        assert_eq!(
            resp.data.get("leader").and_then(Value::as_str),
            Some("hydrogen")
        );

        handler.join().expect("handler thread");
        drop(server);
        assert!(!dir.exists());
    }
}
