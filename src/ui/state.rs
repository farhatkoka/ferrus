use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, mpsc};
use std::time::Instant;

use gtk::glib;

use crate::app_stage::AppStageState;
use crate::assets::ExampleAssetPaths;
use crate::bridge_maker::{BridgeRegistry, sync_built_bridge_into_ws};
use crate::cdp::{BossTabRuntime, BossVerdict};
use crate::connectors::ConnectorRegistry;
use crate::example::{ExampleSession, ReplayPlayback};
use crate::failover::FailoverRegistry;
use crate::geometry::default_panels;
use crate::harness_layer::{AgentTurnState, DetectedHarness, TurnStateReport};
use crate::model::{
    BoardRect, BoardUndoState, PanelKind, PanelState, Role, WorkerLifecycle, WorkspaceData,
};
use crate::persistence::StateStore;
use crate::pf_ipc::{PfIpcServer, PfResponse};
use crate::ui::stage_view::StageSurfaceView;
use crate::ui::terminal_view::AgentTerminalSession;
use crate::workers::HeadlessWorkerSession;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyboardOpKind {
    Move,
    Resize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalTone {
    /// Outgoing request / dispatch / call (copper -> ivory).
    Call,
    /// Return / report-back / delivered artifact (emerald -> mint-ivory).
    Return,
    /// Quota 429 / blocked / interrupt / failure (crimson -> rose).
    Alert,
    /// Local / inspection / log action (warm ivory).
    Info,
}

#[derive(Debug, Clone)]
pub struct QueuedBeamPulse {
    pub connection_id: String,
    pub reverse: bool,
    pub tone: SignalTone,
    pub delay_secs: f64,
    pub duration_secs: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct KeyboardOp {
    pub panel_id: String,
    pub kind: KeyboardOpKind,
    pub original_rect: BoardRect,
}

pub struct PendingWorkerWait {
    pub role: Role,
    pub saw_working: bool,
    pub created_at: Instant,
    pub dispatched_recently: bool,
    pub deadline: Instant,
    pub rep_tx: mpsc::SyncSender<PfResponse>,
}

pub struct AppState {
    pub store: StateStore,
    pub personal: WorkspaceData,
    pub example: Option<ExampleSession>,
    pub asset_paths: ExampleAssetPaths,
    pub undo_stack: Vec<BoardUndoState>,
    pub save_error: Option<String>,
    pub focused_panel_id: Option<String>,
    pub narrow_panel_id: Option<String>,
    pub force_board_when_narrow: bool,
    pub keyboard_op: Option<KeyboardOp>,
    pub drag_guides: Vec<(bool, f64)>,
    pub hovered_connection_id: Option<String>,
    pub pending_pulses: Vec<QueuedBeamPulse>,
    pub popout_windows: HashMap<String, gtk::ApplicationWindow>,
    pub detached_panels: HashMap<String, bool>,
    pub is_narrow_active: bool,
    pub replay_timer: Option<glib::SourceId>,
    pub delivery_anim_timer: Option<glib::SourceId>,
    pub autosave_timer: Option<glib::SourceId>,
    pub ipc_poll_timer: Option<glib::SourceId>,
    pub proc_watch_timer: Option<glib::SourceId>,
    pub stage_sync_timer: Option<glib::SourceId>,
    pub stage_event_source: Option<glib::SourceId>,
    pub app_stage: AppStageState,
    pub stage_views: HashMap<u64, StageSurfaceView>,
    pub agent_sessions: [AgentTerminalSession; 3],
    pub worker_sessions: HashMap<String, HeadlessWorkerSession>,
    pub worker_alert_dedup: HashMap<String, WorkerLifecycle>,
    pub worker_add_open: bool,
    pub boss_busy: bool,
    pub boss_cancel: Arc<AtomicBool>,
    pub boss_rounds_used: u32,
    pub boss_last_status: Option<String>,
    pub boss_show_picker: bool,
    pub boss_brief_pending_key: Option<String>,
    pub boss_poll_in_flight: bool,
    pub boss_tab_states: HashMap<String, BossTabRuntime>,
    pub boss_last_poll_at: Option<Instant>,
    pub boss_last_verdict: Option<BossVerdict>,
    pub boss_last_council_summary: Option<String>,
    pub boss_cdp_opt_in: bool,
    pub connectors: ConnectorRegistry,
    pub ipc_server: Option<PfIpcServer>,
    pub live_harnesses: [Option<DetectedHarness>; 3],
    pub turn_states: [TurnStateReport; 3],
    pub agy_hook_turn_active: [bool; 3],
    pub agy_hook_error: [Option<String>; 3],
    pub last_dispatch_at: [Option<Instant>; 3],
    pub failover: FailoverRegistry,
    pub bridge_registry: BridgeRegistry,
    pub pending_waits: Vec<PendingWorkerWait>,
    pub auto_greet: bool,
}

pub const AGENT_ROLES: [Role; 3] = [Role::Leader, Role::MainWorker, Role::DeskWorker];

const fn role_idx(role: Role) -> usize {
    match role {
        Role::Leader => 0,
        Role::MainWorker => 1,
        Role::DeskWorker => 2,
    }
}

impl AppState {
    pub fn new(
        store: StateStore,
        mut personal: WorkspaceData,
        asset_paths: ExampleAssetPaths,
    ) -> Self {
        let failover = FailoverRegistry::load_or_default(store.root_dir());
        let bridge_registry = BridgeRegistry::load_or_default(store.root_dir());
        let connectors = ConnectorRegistry::load(store.root_dir());
        for meta in &bridge_registry.bridges {
            sync_built_bridge_into_ws(&mut personal, meta);
        }
        let idle = || TurnStateReport {
            state: AgentTurnState::Idle,
            reason: None,
        };
        Self {
            store,
            personal,
            example: None,
            asset_paths,
            undo_stack: Vec::new(),
            save_error: None,
            focused_panel_id: None,
            narrow_panel_id: Some("leader".to_string()),
            force_board_when_narrow: false,
            keyboard_op: None,
            drag_guides: Vec::new(),
            hovered_connection_id: None,
            pending_pulses: Vec::new(),
            popout_windows: HashMap::new(),
            detached_panels: HashMap::new(),
            is_narrow_active: false,
            replay_timer: None,
            delivery_anim_timer: None,
            autosave_timer: None,
            ipc_poll_timer: None,
            proc_watch_timer: None,
            stage_sync_timer: None,
            stage_event_source: None,
            app_stage: AppStageState::default(),
            stage_views: HashMap::new(),
            agent_sessions: [
                AgentTerminalSession::new(Role::Leader),
                AgentTerminalSession::new(Role::MainWorker),
                AgentTerminalSession::new(Role::DeskWorker),
            ],
            worker_sessions: HashMap::new(),
            worker_alert_dedup: HashMap::new(),
            worker_add_open: false,
            boss_busy: false,
            boss_cancel: Arc::new(AtomicBool::new(false)),
            boss_rounds_used: 0,
            boss_last_status: None,
            boss_show_picker: false,
            boss_brief_pending_key: None,
            boss_poll_in_flight: false,
            boss_tab_states: HashMap::new(),
            boss_last_poll_at: None,
            boss_last_verdict: None,
            boss_last_council_summary: None,
            boss_cdp_opt_in: false,
            connectors,
            ipc_server: None,
            live_harnesses: [None, None, None],
            turn_states: [idle(), idle(), idle()],
            agy_hook_turn_active: [false, false, false],
            agy_hook_error: [None, None, None],
            last_dispatch_at: [None, None, None],
            failover,
            bridge_registry,
            pending_waits: Vec::new(),
            auto_greet: true,
        }
    }

    #[must_use]
    pub fn session(&self, role: Role) -> &AgentTerminalSession {
        &self.agent_sessions[role_idx(role)]
    }

    #[must_use]
    pub fn live_harness(&self, role: Role) -> Option<&DetectedHarness> {
        self.live_harnesses[role_idx(role)].as_ref()
    }

    pub fn set_live_harness(&mut self, role: Role, det: Option<DetectedHarness>) {
        self.live_harnesses[role_idx(role)] = det;
    }

    #[must_use]
    pub fn turn_state(&self, role: Role) -> &TurnStateReport {
        &self.turn_states[role_idx(role)]
    }

    pub fn set_turn_state(&mut self, role: Role, report: TurnStateReport) {
        self.turn_states[role_idx(role)] = report;
    }

    pub fn set_agy_hook_turn(&mut self, role: Role, active: bool, error: Option<String>) {
        let idx = role_idx(role);
        self.agy_hook_turn_active[idx] = active;
        self.agy_hook_error[idx] = error;
    }

    #[must_use]
    pub fn agy_hook_turn_active(&self, role: Role) -> bool {
        self.agy_hook_turn_active[role_idx(role)]
    }

    #[must_use]
    pub fn agy_hook_error(&self, role: Role) -> Option<&str> {
        self.agy_hook_error[role_idx(role)].as_deref()
    }

    pub fn mark_dispatched_turn(&mut self, role: Role) {
        let idx = role_idx(role);
        self.last_dispatch_at[idx] = Some(Instant::now());
        self.turn_states[idx] = TurnStateReport {
            state: AgentTurnState::Working,
            reason: Some("dispatched".to_string()),
        };
    }

    pub fn clear_dispatch_settling(&mut self, role: Role) {
        self.last_dispatch_at[role_idx(role)] = None;
    }

    #[must_use]
    pub fn is_dispatch_settling(&self, role: Role) -> bool {
        self.last_dispatch_at[role_idx(role)]
            .is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(3_000))
    }

    pub fn save_failover(&self) {
        let _ = self.failover.save(self.store.root_dir());
    }

    /// Emits a real directional beam from `from_panel` to `to_panel` (relaying via `leader` if needed).
    pub fn emit_beam(&mut self, from_panel: &str, to_panel: &str, tone: SignalTone) {
        self.emit_beam_delayed(from_panel, to_panel, tone, 0.0);
    }

    pub fn emit_beam_delayed(
        &mut self,
        from_panel: &str,
        to_panel: &str,
        tone: SignalTone,
        delay_secs: f64,
    ) {
        if from_panel == to_panel {
            return;
        }
        let duration_secs = match tone {
            SignalTone::Call => 0.90,
            SignalTone::Return => 0.95,
            SignalTone::Alert => 0.85,
            SignalTone::Info => 0.78,
        };
        if let Some((cid, rev)) = self.find_connection_dir(from_panel, to_panel) {
            self.pending_pulses.push(QueuedBeamPulse {
                connection_id: cid,
                reverse: rev,
                tone,
                delay_secs,
                duration_secs,
            });
            return;
        }
        // Two-hop relay through Leader so cross-panel calls stay physically faithful to the topology.
        if from_panel != "leader" && to_panel != "leader" {
            if let Some((cid1, rev1)) = self.find_connection_dir(from_panel, "leader") {
                self.pending_pulses.push(QueuedBeamPulse {
                    connection_id: cid1,
                    reverse: rev1,
                    tone,
                    delay_secs,
                    duration_secs: duration_secs * 0.75,
                });
            }
            if let Some((cid2, rev2)) = self.find_connection_dir("leader", to_panel) {
                self.pending_pulses.push(QueuedBeamPulse {
                    connection_id: cid2,
                    reverse: rev2,
                    tone,
                    delay_secs: delay_secs + duration_secs * 0.55,
                    duration_secs: duration_secs * 0.85,
                });
            }
        }
    }

    fn find_connection_dir(&self, from_panel: &str, to_panel: &str) -> Option<(String, bool)> {
        for c in &self.active_ws().connections {
            if c.from.panel_id == from_panel && c.to.panel_id == to_panel {
                return Some((c.id.clone(), false));
            }
            if c.from.panel_id == to_panel && c.to.panel_id == from_panel {
                return Some((c.id.clone(), true));
            }
        }
        None
    }

    pub fn reload_bridge_registry(&mut self) {
        self.bridge_registry = BridgeRegistry::load_or_default(self.store.root_dir());
    }

    pub fn shutdown_all_sessions(&mut self) {
        for s in &self.agent_sessions {
            s.shutdown();
        }
        for (_, mut w) in self.worker_sessions.drain() {
            w.shutdown();
        }
    }

    #[must_use]
    pub fn is_example_mode(&self) -> bool {
        self.example.is_some()
    }

    /// Returns `"Bridger"` for Slot 4 and `"Workers"` for Slot 7 in Personal mode while keeping
    /// `"Pit"` / `"Main worker"` in `--example` mode or if custom-renamed.
    #[must_use]
    pub fn display_panel_title(&self, p: &PanelState) -> String {
        if !self.is_example_mode() && p.kind == PanelKind::Pit && p.id == "pit" && p.title == "Pit"
        {
            "Bridger".to_string()
        } else if !self.is_example_mode()
            && p.kind == PanelKind::MainWorker
            && p.id == "main-worker"
            && p.title == "Main worker"
        {
            "Workers".to_string()
        } else {
            p.title.clone()
        }
    }

    /// True when a live AI Leader harness is active inside the Leader terminal.
    #[must_use]
    pub fn is_leader_live(&self) -> bool {
        self.live_harness(Role::Leader).is_some() || self.session(Role::Leader).is_alt_screen()
    }

    #[must_use]
    pub fn active_leader_tab(&self) -> Option<&crate::model::LeaderTabRecord> {
        let ws = self.active_ws();
        let aid = ws.leader_active_tab_id.as_deref();
        aid.and_then(|id| ws.leader_tabs.iter().find(|t| t.id == id))
            .or_else(|| ws.leader_tabs.first())
    }

    #[must_use]
    pub fn active_boss_tab(&self) -> Option<&crate::model::LeaderTabRecord> {
        let ws = self.active_ws();
        if let Some(cur) = self.active_leader_tab()
            && cur.kind == crate::model::LeaderTabKind::Boss
        {
            return Some(cur);
        }
        ws.leader_tabs
            .iter()
            .find(|t| t.kind == crate::model::LeaderTabKind::Boss)
    }

    pub fn stage_profile_dir(&self) -> std::path::PathBuf {
        self.store.root_dir().join("stage-profiles").join("chrome")
    }

    pub fn boss_profile_dir(&self) -> std::path::PathBuf {
        self.store.root_dir().join("stage-profiles").join("boss")
    }

    #[must_use]
    pub fn active_ws(&self) -> &WorkspaceData {
        match &self.example {
            Some(ex) => &ex.workspace,
            None => &self.personal,
        }
    }

    pub fn active_ws_mut(&mut self) -> &mut WorkspaceData {
        match &mut self.example {
            Some(ex) => &mut ex.workspace,
            None => &mut self.personal,
        }
    }

    pub fn push_undo(&mut self) {
        let snap = self.active_ws().snapshot_for_undo();
        self.undo_stack.push(snap);
        if self.undo_stack.len() > 30 {
            self.undo_stack.remove(0);
        }
    }

    pub fn pop_undo(&mut self) -> bool {
        if let Some(snap) = self.undo_stack.pop() {
            self.active_ws_mut().restore_undo(snap);
            true
        } else {
            false
        }
    }

    pub fn restore_sketch_layout(&mut self) {
        self.push_undo();
        let defaults = default_panels();
        let ws = self.active_ws_mut();
        for def in defaults {
            if let Some(p) = ws.panel_mut(&def.id) {
                p.rect = def.rect;
                p.z_index = def.z_index;
                p.visible = true;
            }
        }
    }

    pub fn apply_tidy_studio_layout(&mut self) {
        self.push_undo();
        let is_ex = self.is_example_mode();
        let ws = self.active_ws_mut();
        for p in &mut ws.panels {
            p.rect = crate::geometry::tidy_studio_rect(p.kind);
            p.visible = is_ex || p.kind != PanelKind::DeskWorker;
        }
    }

    pub fn save_personal_now(&mut self) -> bool {
        if self.example.is_some() {
            return true;
        }
        match self.store.save_workspace(&self.personal) {
            Ok(_) => {
                self.save_error = None;
                true
            }
            Err(err) => {
                self.save_error = Some(err.to_string());
                false
            }
        }
    }

    #[must_use]
    pub fn example_badge(&self) -> Option<&'static str> {
        self.example.as_ref().map(|ex| ex.playback.badge_label())
    }

    #[must_use]
    pub fn example_playback(&self) -> Option<ReplayPlayback> {
        self.example.as_ref().map(|ex| ex.playback)
    }
}

pub type SharedState = Rc<RefCell<AppState>>;
