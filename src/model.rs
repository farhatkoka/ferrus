use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const CURRENT_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PanelKind {
    Leader,
    DeskWorker,
    SkillsTools,
    Pit,
    WorkSurface,
    AppBridges,
    MainWorker,
    WorkLog,
    AppStage,
    Connectors,
}

impl PanelKind {
    pub const ALL: [Self; 10] = [
        Self::Leader,
        Self::DeskWorker,
        Self::SkillsTools,
        Self::Pit,
        Self::WorkSurface,
        Self::AppBridges,
        Self::MainWorker,
        Self::WorkLog,
        Self::AppStage,
        Self::Connectors,
    ];

    #[must_use]
    pub const fn default_id(self) -> &'static str {
        match self {
            Self::Leader => "leader",
            Self::DeskWorker => "desk-worker",
            Self::SkillsTools => "skills-tools",
            Self::Pit => "pit",
            Self::WorkSurface => "work-surface",
            Self::AppBridges => "app-bridges",
            Self::MainWorker => "main-worker",
            Self::WorkLog => "work-log",
            Self::AppStage => "app-stage",
            Self::Connectors => "connectors",
        }
    }

    #[must_use]
    pub const fn default_title(self) -> &'static str {
        match self {
            Self::Leader => "Leader",
            Self::DeskWorker => "Desk worker",
            Self::SkillsTools => "Skills & tools",
            Self::Pit => "Pit",
            Self::WorkSurface => "Work surface",
            Self::AppBridges => "App bridges",
            Self::MainWorker => "Main worker",
            Self::WorkLog => "Work log",
            Self::AppStage => "App stage",
            Self::Connectors => "Connectors",
        }
    }

    #[must_use]
    pub const fn slot_number(self) -> u8 {
        match self {
            Self::Leader => 1,
            Self::DeskWorker => 2,
            Self::SkillsTools => 3,
            Self::Pit => 4,
            Self::WorkSurface => 5,
            Self::AppBridges => 6,
            Self::MainWorker => 7,
            Self::WorkLog => 8,
            Self::AppStage => 9,
            Self::Connectors => 10,
        }
    }

    #[must_use]
    pub fn from_slot(slot: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.slot_number() == slot)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct BoardRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

impl BoardRect {
    #[must_use]
    pub const fn new(x: f64, y: f64, w: f64, h: f64) -> Self {
        Self { x, y, w, h }
    }

    #[must_use]
    pub fn right(self) -> f64 {
        self.x + self.w
    }

    #[must_use]
    pub fn bottom(self) -> f64 {
        self.y + self.h
    }

    #[must_use]
    pub fn contains_point(self, px: f64, py: f64, margin: f64) -> bool {
        px > self.x - margin
            && px < self.x + self.w + margin
            && py > self.y - margin
            && py < self.y + self.h + margin
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PanelState {
    pub id: String,
    pub slot: u8,
    pub kind: PanelKind,
    pub title: String,
    pub rect: BoardRect,
    pub z_index: u32,
    pub visible: bool,
    #[serde(default)]
    pub popout_size: Option<(i32, i32)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    Leader,
    MainWorker,
    DeskWorker,
}

impl Role {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Leader => "Leader",
            Self::MainWorker => "Main worker",
            Self::DeskWorker => "Desk worker",
        }
    }

    #[must_use]
    pub const fn panel_id(self) -> &'static str {
        match self {
            Self::Leader => "leader",
            Self::MainWorker => "main-worker",
            Self::DeskWorker => "desk-worker",
        }
    }

    #[must_use]
    pub const fn panel_kind(self) -> PanelKind {
        match self {
            Self::Leader => PanelKind::Leader,
            Self::MainWorker => PanelKind::MainWorker,
            Self::DeskWorker => PanelKind::DeskWorker,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RunnerKind {
    Unassigned,
    Cli,
    DirectModel,
}

impl RunnerKind {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Unassigned => "Unassigned",
            Self::Cli => "CLI",
            Self::DirectModel => "Direct model",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seat {
    pub instance_id: String,
    pub role: Role,
    pub display_name: String,
    pub runner_kind: RunnerKind,
    pub backend_label: String,
    #[serde(default)]
    pub model_label: Option<String>,
}

impl Seat {
    #[must_use]
    pub fn unassigned(role: Role, instance_id: impl Into<String>) -> Self {
        Self {
            instance_id: instance_id.into(),
            role,
            display_name: String::new(),
            runner_kind: RunnerKind::Unassigned,
            backend_label: String::new(),
            model_label: None,
        }
    }

    #[must_use]
    pub fn is_assigned(&self) -> bool {
        self.runner_kind != RunnerKind::Unassigned && !self.display_name.trim().is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Side {
    Top,
    Right,
    Bottom,
    Left,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PortAnchor {
    pub panel_id: String,
    pub side: Side,
    pub fraction: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Connection {
    pub id: String,
    pub from: PortAnchor,
    pub to: PortAnchor,
    pub relationship: String,
    #[serde(default = "default_true")]
    pub bidirectional: bool,
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HandoffState {
    Requested,
    Assigned,
    Returned,
    Delivered,
    FollowUpRequested,
    Failed,
    Cancelled,
}

impl HandoffState {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Requested => "Requested",
            Self::Assigned => "Assigned",
            Self::Returned => "Returned",
            Self::Delivered => "Delivered",
            Self::FollowUpRequested => "Follow-up requested",
            Self::Failed => "Failed",
            Self::Cancelled => "Cancelled",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppliedRuleSnapshot {
    pub rule_id: String,
    pub recipient_scope: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handoff {
    pub request_id: String,
    pub brief: String,
    pub requester_seat_id: String,
    pub assigned_seat_id: String,
    pub state: HandoffState,
    #[serde(default)]
    pub returned_artifact_ids: Vec<String>,
    #[serde(default)]
    pub chosen_artifact_id: Option<String>,
    #[serde(default)]
    pub follow_up_note: Option<String>,
    #[serde(default)]
    pub applied_rules: Vec<AppliedRuleSnapshot>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EventKind {
    Requested,
    Assigned,
    Returned,
    Delivered,
    FollowUp,
    Chosen,
    LocalAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub event_id: String,
    pub request_id: String,
    pub from_panel_id: Option<String>,
    pub to_panel_id: Option<String>,
    pub connection_id: Option<String>,
    pub from_label: String,
    pub to_label: String,
    pub kind: EventKind,
    pub summary: String,
    pub timestamp: String,
    pub source: String,
    #[serde(default)]
    pub artifact_ids: Vec<String>,
    #[serde(default)]
    pub action_used: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PreviewType {
    Image,
    Text,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    pub id: String,
    pub display_name: String,
    pub path: String,
    #[serde(default)]
    pub source_url: Option<String>,
    pub preview_type: PreviewType,
    #[serde(default)]
    pub note_excerpt: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pin {
    pub id: String,
    pub title: String,
    pub note: String,
    #[serde(default)]
    pub artifact_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaderRule {
    pub id: String,
    pub author: String,
    pub recipient_scope: String,
    pub order: u32,
    pub text: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeAction {
    pub name: String,
    pub inputs: String,
    pub expected_output: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BridgeStatus {
    Local,
    Example,
    Unconfigured,
    Connected,
}

impl BridgeStatus {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Local => "Local",
            Self::Example => "Example",
            Self::Unconfigured => "Unconfigured",
            Self::Connected => "Connected",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppBridge {
    pub id: String,
    pub name: String,
    pub status: BridgeStatus,
    #[serde(default)]
    pub actions: Vec<BridgeAction>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillEntry {
    pub id: String,
    pub name: String,
    pub available_locally: bool,
    #[serde(default)]
    pub event_id: Option<String>,
    pub description: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CanvasSurface {
    Solid,
    Transparent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspacePrefs {
    pub canvas_surface: CanvasSurface,
    pub fit_to_window: bool,
    pub reduced_motion: bool,
}

impl Default for WorkspacePrefs {
    fn default() -> Self {
        Self {
            canvas_surface: CanvasSurface::Solid,
            fit_to_window: true,
            reduced_motion: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum WorkerLifecycle {
    #[default]
    PendingSetup,
    Idle,
    Working,
    Blocked,
    Quota,
    Error,
    Done,
}

impl WorkerLifecycle {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::PendingSetup => "Setup pending",
            Self::Idle => "Idle",
            Self::Working => "Working",
            Self::Blocked => "Blocked",
            Self::Quota => "Quota limit",
            Self::Error => "Error",
            Self::Done => "Done",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum WorkerCreator {
    #[default]
    User,
    Leader,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum WorkerTaskState {
    #[default]
    Queued,
    Working,
    Done,
    Failed,
}

impl WorkerTaskState {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Queued => "Queued",
            Self::Working => "Working",
            Self::Done => "Done",
            Self::Failed => "Failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerTask {
    pub id: String,
    pub brief: String,
    pub state: WorkerTaskState,
    pub created_at: String,
    #[serde(default)]
    pub completed_at: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub artifact_ids: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerRecord {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub cli: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub rules: Vec<String>,
    #[serde(default)]
    pub tasks: Vec<WorkerTask>,
    #[serde(default)]
    pub created_by: WorkerCreator,
    #[serde(default)]
    pub status: WorkerLifecycle,
    #[serde(default)]
    pub status_note: Option<String>,
    #[serde(default)]
    pub expanded: bool,
}

impl WorkerRecord {
    #[must_use]
    pub fn is_configured(&self) -> bool {
        self.cli.as_deref().is_some_and(|c| !c.trim().is_empty())
    }

    #[must_use]
    pub fn backend_pill(&self) -> String {
        let Some(cli) = self.cli.as_deref().filter(|c| !c.trim().is_empty()) else {
            return "Waiting for Leader".to_string();
        };
        let mut parts = vec![cli.trim().to_string()];
        if let Some(m) = self.model.as_deref().filter(|s| !s.trim().is_empty()) {
            parts.push(m.trim().to_string());
        }
        if let Some(e) = self.effort.as_deref().filter(|s| !s.trim().is_empty()) {
            parts.push(e.trim().to_string());
        }
        parts.join(" · ")
    }

    #[must_use]
    pub fn active_task(&self) -> Option<&WorkerTask> {
        self.tasks
            .iter()
            .rev()
            .find(|t| matches!(t.state, WorkerTaskState::Working | WorkerTaskState::Queued))
    }

    #[must_use]
    pub fn done_count(&self) -> usize {
        self.tasks
            .iter()
            .filter(|t| t.state == WorkerTaskState::Done)
            .count()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum LeaderTabKind {
    #[default]
    Cli,
    Boss,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaderTabRecord {
    pub id: String,
    pub kind: LeaderTabKind,
    pub label: String,
    #[serde(default)]
    pub url: Option<String>,
}

#[must_use]
pub fn default_leader_tabs() -> Vec<LeaderTabRecord> {
    vec![
        LeaderTabRecord {
            id: "leader-cli".to_string(),
            kind: LeaderTabKind::Cli,
            label: "Leader".to_string(),
            url: None,
        },
        LeaderTabRecord {
            id: "boss-1".to_string(),
            kind: LeaderTabKind::Boss,
            label: "Boss".to_string(),
            url: Some("https://gemini.google.com/app".to_string()),
        },
    ]
}

const fn default_boss_max_rounds() -> u32 {
    6
}

#[must_use]
pub fn default_worker_cli_flags() -> BTreeMap<String, Vec<String>> {
    let mut map = BTreeMap::new();
    map.insert(
        "agy".to_string(),
        vec!["--dangerously-skip-permissions".to_string()],
    );
    map.insert("codex".to_string(), vec!["--full-auto".to_string()]);
    map.insert(
        "claude".to_string(),
        vec!["--dangerously-skip-permissions".to_string()],
    );
    map
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WorkspaceData {
    pub schema_version: u32,
    pub workspace_id: String,
    pub name: String,
    pub panels: Vec<PanelState>,
    pub connections: Vec<Connection>,
    pub seats: Vec<Seat>,
    pub rules: Vec<LeaderRule>,
    pub pins: Vec<Pin>,
    pub artifacts: Vec<Artifact>,
    pub handoffs: Vec<Handoff>,
    pub events: Vec<Event>,
    pub bridges: Vec<AppBridge>,
    pub skills: Vec<SkillEntry>,
    #[serde(default)]
    pub active_work_artifact_id: Option<String>,
    #[serde(default)]
    pub selected_panel_id: Option<String>,
    #[serde(default)]
    pub selected_connection_id: Option<String>,
    #[serde(default)]
    pub selected_event_id: Option<String>,
    #[serde(default)]
    pub selected_bridge_id: Option<String>,
    #[serde(default)]
    pub prefs: WorkspacePrefs,
    #[serde(default)]
    pub stage_favorites: Vec<String>,
    #[serde(default)]
    pub workers: Vec<WorkerRecord>,
    #[serde(default)]
    pub auto_worker_mode: bool,
    #[serde(default = "default_worker_cli_flags")]
    pub worker_cli_flags: BTreeMap<String, Vec<String>>,
    #[serde(default)]
    pub workers_board_migrated: bool,
    #[serde(default)]
    pub leader_active_tab_id: Option<String>,
    #[serde(default = "default_leader_tabs")]
    pub leader_tabs: Vec<LeaderTabRecord>,
    #[serde(default = "default_true")]
    pub boss_auto_mode: bool,
    #[serde(default)]
    pub boss_auto_forward_direct: bool,
    #[serde(default = "default_boss_max_rounds")]
    pub boss_max_rounds: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BoardUndoState {
    pub panels: Vec<PanelState>,
    pub connections: Vec<Connection>,
    pub selected_panel_id: Option<String>,
    pub selected_connection_id: Option<String>,
}

impl WorkspaceData {
    #[must_use]
    pub fn snapshot_for_undo(&self) -> BoardUndoState {
        BoardUndoState {
            panels: self.panels.clone(),
            connections: self.connections.clone(),
            selected_panel_id: self.selected_panel_id.clone(),
            selected_connection_id: self.selected_connection_id.clone(),
        }
    }

    pub fn restore_undo(&mut self, snap: BoardUndoState) {
        self.panels = snap.panels;
        self.connections = snap.connections;
        self.selected_panel_id = snap.selected_panel_id;
        self.selected_connection_id = snap.selected_connection_id;
    }

    #[must_use]
    pub fn next_worker_id(&self) -> String {
        let max_n = self
            .workers
            .iter()
            .filter_map(|w| w.id.strip_prefix("w-")?.parse::<u64>().ok())
            .max()
            .unwrap_or(0);
        format!("w-{}", max_n + 1)
    }

    pub fn add_worker(
        &mut self,
        name: impl Into<String>,
        created_by: WorkerCreator,
    ) -> WorkerRecord {
        let clean = name.into().trim().to_string();
        let rec = WorkerRecord {
            id: self.next_worker_id(),
            name: clean,
            cli: None,
            model: None,
            effort: None,
            rules: Vec::new(),
            tasks: Vec::new(),
            created_by,
            status: WorkerLifecycle::PendingSetup,
            status_note: None,
            expanded: false,
        };
        self.workers.push(rec.clone());
        rec
    }

    #[must_use]
    pub fn find_worker(&self, query: &str) -> Option<&WorkerRecord> {
        let q = query.trim();
        if q.is_empty() {
            return None;
        }
        let ql = q.to_ascii_lowercase();
        self.workers
            .iter()
            .find(|w| w.id.eq_ignore_ascii_case(q) || w.name.to_ascii_lowercase() == ql)
            .or_else(|| {
                let mut hits = self
                    .workers
                    .iter()
                    .filter(|w| w.name.to_ascii_lowercase().starts_with(&ql));
                let first = hits.next()?;
                hits.next().is_none().then_some(first)
            })
    }

    pub fn find_worker_mut(&mut self, query: &str) -> Option<&mut WorkerRecord> {
        let id = self.find_worker(query)?.id.clone();
        self.workers.iter_mut().find(|w| w.id == id)
    }

    pub fn remove_worker(&mut self, query: &str) -> Option<WorkerRecord> {
        let id = self.find_worker(query)?.id.clone();
        let idx = self.workers.iter().position(|w| w.id == id)?;
        Some(self.workers.remove(idx))
    }

    #[must_use]
    pub fn panel(&self, id: &str) -> Option<&PanelState> {
        self.panels.iter().find(|p| p.id == id)
    }

    pub fn panel_mut(&mut self, id: &str) -> Option<&mut PanelState> {
        self.panels.iter_mut().find(|p| p.id == id)
    }

    #[must_use]
    pub fn seat_for_role(&self, role: Role) -> Option<&Seat> {
        self.seats.iter().find(|s| s.role == role)
    }

    #[must_use]
    pub fn seat_by_id(&self, instance_id: &str) -> Option<&Seat> {
        self.seats.iter().find(|s| s.instance_id == instance_id)
    }

    #[must_use]
    pub fn artifact(&self, id: &str) -> Option<&Artifact> {
        self.artifacts.iter().find(|a| a.id == id)
    }

    pub fn artifact_mut(&mut self, id: &str) -> Option<&mut Artifact> {
        self.artifacts.iter_mut().find(|a| a.id == id)
    }

    /// Inserts an event while deduplicating by `event_id`.
    /// Returns `true` if inserted, `false` if already present.
    pub fn push_event_dedup(&mut self, event: Event) -> bool {
        if self.events.iter().any(|e| e.event_id == event.event_id) {
            return false;
        }
        self.events.push(event);
        true
    }

    pub fn raise_panel(&mut self, panel_id: &str) {
        let max_z = self.panels.iter().map(|p| p.z_index).max().unwrap_or(0);
        if let Some(panel) = self.panel_mut(panel_id) {
            panel.z_index = max_z.saturating_add(1);
        }
        self.selected_panel_id = Some(panel_id.to_string());
    }

    #[must_use]
    pub fn panels_sorted_by_z(&self) -> Vec<&PanelState> {
        let mut list: Vec<&PanelState> = self.panels.iter().collect();
        list.sort_by_key(|p| (p.z_index, p.slot));
        list
    }

    pub fn upsert_connection(
        &mut self,
        from: PortAnchor,
        to: PortAnchor,
        relationship: impl Into<String>,
        bidirectional: bool,
    ) -> String {
        let rel = relationship.into();
        if let Some(existing) = self.connections.iter_mut().find(|c| {
            c.relationship.eq_ignore_ascii_case(rel.trim())
                && ((c.from.panel_id == from.panel_id && c.to.panel_id == to.panel_id)
                    || (c.from.panel_id == to.panel_id && c.to.panel_id == from.panel_id))
        }) {
            existing.from = from;
            existing.to = to;
            existing.relationship = rel.trim().to_string();
            existing.bidirectional = bidirectional;
            return existing.id.clone();
        }
        let next_num = self.connections.len() + 1;
        let id = format!("conn-{next_num}-{}", from.panel_id);
        self.connections.push(Connection {
            id: id.clone(),
            from,
            to,
            relationship: rel.trim().to_string(),
            bidirectional,
        });
        id
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::default_personal_workspace;

    #[test]
    fn dedup_event_ignores_repeat_event_id() {
        let mut ws = default_personal_workspace("personal");
        let ev = Event {
            event_id: "evt-1".to_string(),
            request_id: "req-1".to_string(),
            from_panel_id: Some("main-worker".to_string()),
            to_panel_id: Some("leader".to_string()),
            connection_id: Some("conn-main-leader".to_string()),
            from_label: "Main worker".to_string(),
            to_label: "Leader".to_string(),
            kind: EventKind::Requested,
            summary: "Main requested a side view".to_string(),
            timestamp: "14:08".to_string(),
            source: "local".to_string(),
            artifact_ids: vec![],
            action_used: None,
        };
        assert!(ws.push_event_dedup(ev.clone()));
        assert!(!ws.push_event_dedup(ev));
        assert_eq!(ws.events.len(), 1);
    }

    #[test]
    fn upsert_connection_reuses_same_endpoints_and_relationship() {
        let mut ws = default_personal_workspace("personal");
        let before = ws.connections.len();
        let a = PortAnchor {
            panel_id: "pit".to_string(),
            side: Side::Left,
            fraction: 0.5,
        };
        let b = PortAnchor {
            panel_id: "work-surface".to_string(),
            side: Side::Right,
            fraction: 0.5,
        };
        let id1 = ws.upsert_connection(a.clone(), b.clone(), "Reference link", true);
        let id2 = ws.upsert_connection(b, a, "reference link", true);
        assert_eq!(id1, id2);
        assert_eq!(ws.connections.len(), before + 1);
    }
}
