use crate::assets::ExampleAssetPaths;
use crate::geometry::{default_bridges, default_connections, default_panels, default_skills};
use crate::model::{
    AppliedRuleSnapshot, Artifact, BridgeStatus, CURRENT_SCHEMA_VERSION, Event, EventKind, Handoff,
    HandoffState, LeaderRule, Pin, PreviewType, Role, RunnerKind, Seat, SkillEntry, WorkspaceData,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplayPlayback {
    Playing,
    Paused,
    Completed,
}

impl ReplayPlayback {
    #[must_use]
    pub const fn badge_label(self) -> &'static str {
        match self {
            Self::Playing => "Example playing",
            Self::Paused => "Example paused",
            Self::Completed => "Example paused",
        }
    }
}

#[derive(Debug, Clone)]
pub struct ExampleSession {
    pub workspace: WorkspaceData,
    pub playback: ReplayPlayback,
    pub step_index: usize,
    pub total_steps: usize,
    pub active_wire_id: Option<String>,
    pub active_wire_reverse: bool,
    pub asset_paths: ExampleAssetPaths,
}

impl ExampleSession {
    #[must_use]
    pub fn new(asset_paths: ExampleAssetPaths, start_playing: bool) -> Self {
        let mut session = Self {
            workspace: build_initial_example_workspace(&asset_paths),
            playback: if start_playing {
                ReplayPlayback::Playing
            } else {
                ReplayPlayback::Paused
            },
            step_index: 0,
            total_steps: 4,
            active_wire_id: None,
            active_wire_reverse: false,
            asset_paths,
        };
        if !start_playing {
            // When opened paused directly into inspection, advance to step 4 so the handoff is ready,
            // or callers can start from step 0 and replay step by step.
            while session.step_index < session.total_steps {
                session.step_forward();
            }
            session.playback = ReplayPlayback::Paused;
        }
        session
    }

    pub fn reset(&mut self, start_playing: bool) {
        let prefs = self.workspace.prefs.clone();
        self.workspace = build_initial_example_workspace(&self.asset_paths);
        self.workspace.prefs = prefs;
        self.step_index = 0;
        self.active_wire_id = None;
        self.active_wire_reverse = false;
        self.playback = if start_playing {
            ReplayPlayback::Playing
        } else {
            ReplayPlayback::Paused
        };
    }

    pub fn step_forward(&mut self) -> bool {
        if self.step_index >= self.total_steps {
            self.playback = ReplayPlayback::Completed;
            return false;
        }
        self.step_index += 1;
        apply_step(&mut self.workspace, self.step_index);
        match self.step_index {
            1 => {
                self.active_wire_id = Some("conn-main-leader".to_string());
                self.active_wire_reverse = false;
                self.workspace.selected_connection_id = self.active_wire_id.clone();
                self.workspace.selected_event_id = Some("evt-ex-1".to_string());
            }
            2 => {
                self.active_wire_id = Some("conn-leader-desk".to_string());
                self.active_wire_reverse = false;
                self.workspace.selected_connection_id = self.active_wire_id.clone();
                self.workspace.selected_event_id = Some("evt-ex-2".to_string());
            }
            3 => {
                self.active_wire_id = Some("conn-leader-desk".to_string());
                self.active_wire_reverse = true;
                self.workspace.selected_connection_id = self.active_wire_id.clone();
                self.workspace.selected_event_id = Some("evt-ex-3".to_string());
            }
            4 => {
                self.active_wire_id = Some("conn-main-leader".to_string());
                self.active_wire_reverse = true;
                self.workspace.selected_connection_id = self.active_wire_id.clone();
                self.workspace.selected_event_id = Some("evt-ex-4".to_string());
                self.playback = ReplayPlayback::Completed;
            }
            _ => {}
        }
        true
    }

    pub fn choose_returned_artifact(&mut self, artifact_id: &str) {
        if let Some(h) = self.workspace.handoffs.first_mut() {
            h.chosen_artifact_id = Some(artifact_id.to_string());
            h.state = HandoffState::Delivered;
        }
        self.workspace.active_work_artifact_id = Some(artifact_id.to_string());
        let name = self
            .workspace
            .artifact(artifact_id)
            .map(|a| a.display_name.clone())
            .unwrap_or_else(|| artifact_id.to_string());
        let evt = Event {
            event_id: format!("evt-ex-use-{artifact_id}"),
            request_id: "req-window-sill".to_string(),
            from_panel_id: Some("main-worker".to_string()),
            to_panel_id: Some("work-surface".to_string()),
            connection_id: Some("conn-leader-work".to_string()),
            from_label: "Main worker".to_string(),
            to_label: "Work surface".to_string(),
            kind: EventKind::Chosen,
            summary: format!("Main worker selected {name} (Use this)"),
            timestamp: "14:10".to_string(),
            source: "example".to_string(),
            artifact_ids: vec![artifact_id.to_string()],
            action_used: Some("Open preview".to_string()),
        };
        let eid = evt.event_id.clone();
        self.workspace.push_event_dedup(evt);
        self.workspace.selected_event_id = Some(eid);
    }

    pub fn request_another_view(&mut self, follow_up: &str) {
        let note = if follow_up.trim().is_empty() {
            "Need an angle showing how the back rebate meets the frame.".to_string()
        } else {
            follow_up.trim().to_string()
        };
        if let Some(h) = self.workspace.handoffs.first_mut() {
            h.state = HandoffState::FollowUpRequested;
            h.follow_up_note = Some(note.clone());
        }
        let evt = Event {
            event_id: format!("evt-ex-followup-{}", self.workspace.events.len() + 1),
            request_id: "req-window-sill".to_string(),
            from_panel_id: Some("main-worker".to_string()),
            to_panel_id: Some("leader".to_string()),
            connection_id: Some("conn-main-leader".to_string()),
            from_label: "Main worker".to_string(),
            to_label: "Leader".to_string(),
            kind: EventKind::FollowUp,
            summary: format!("Asked for another view: {note}"),
            timestamp: "14:11".to_string(),
            source: "example".to_string(),
            artifact_ids: Vec::new(),
            action_used: None,
        };
        let eid = evt.event_id.clone();
        self.workspace.push_event_dedup(evt);
        self.workspace.selected_event_id = Some(eid);
        self.workspace.selected_connection_id = Some("conn-main-leader".to_string());
        self.active_wire_id = Some("conn-main-leader".to_string());
        self.active_wire_reverse = false;
    }
}

#[must_use]
pub fn build_initial_example_workspace(assets: &ExampleAssetPaths) -> WorkspaceData {
    let mut bridges = default_bridges();
    if let Some(browser) = bridges.iter_mut().find(|b| b.id == "bridge-browser") {
        browser.status = BridgeStatus::Example;
    }

    let mut skills = default_skills();
    skills.extend([
        SkillEntry {
            id: "skill-ex-image-preview".to_string(),
            name: "Image preview".to_string(),
            available_locally: false,
            event_id: Some("evt-ex-3".to_string()),
            description: "Inspect returned reference thumbnails for the sill joint.".to_string(),
        },
        SkillEntry {
            id: "skill-ex-file-lookup".to_string(),
            name: "File lookup".to_string(),
            available_locally: false,
            event_id: Some("evt-ex-2".to_string()),
            description: "Check project references before running an external search.".to_string(),
        },
    ]);

    let artifacts = vec![
        Artifact {
            id: "art-window-section".to_string(),
            display_name: "window-section.png".to_string(),
            path: assets.window_section.to_string_lossy().into_owned(),
            source_url: None,
            preview_type: PreviewType::Image,
            note_excerpt: Some("Window sill and jamb section, 38 mm depth.".to_string()),
        },
        Artifact {
            id: "art-sill-side-a".to_string(),
            display_name: "sill-side-a.png".to_string(),
            path: assets.sill_side_a.to_string_lossy().into_owned(),
            source_url: Some("example://joinery-archive/sill-side-a".to_string()),
            preview_type: PreviewType::Image,
            note_excerpt: Some("Side elevation showing outer bevel and 38 mm mortise.".to_string()),
        },
        Artifact {
            id: "art-sill-side-b".to_string(),
            display_name: "sill-side-b.png".to_string(),
            path: assets.sill_side_b.to_string_lossy().into_owned(),
            source_url: Some("example://joinery-archive/sill-side-b".to_string()),
            preview_type: PreviewType::Image,
            note_excerpt: Some("Exploded profile showing tenon and capillary groove.".to_string()),
        },
    ];

    let rule = LeaderRule {
        id: "rule-ex-1".to_string(),
        author: "Farhat".to_string(),
        recipient_scope: "Astra → Sol".to_string(),
        order: 1,
        text: "Check our project references before you search the web.".to_string(),
        enabled: true,
    };

    WorkspaceData {
        schema_version: CURRENT_SCHEMA_VERSION,
        workspace_id: "example-window-study".to_string(),
        name: "Window study".to_string(),
        panels: default_panels(),
        connections: default_connections(),
        seats: vec![
            Seat {
                instance_id: "seat-ex-leader".to_string(),
                role: Role::Leader,
                display_name: "Astra".to_string(),
                runner_kind: RunnerKind::Cli,
                backend_label: "Codex".to_string(),
                model_label: Some("max".to_string()),
            },
            Seat {
                instance_id: "seat-ex-main".to_string(),
                role: Role::MainWorker,
                display_name: "Window study".to_string(),
                runner_kind: RunnerKind::Cli,
                backend_label: "agy".to_string(),
                model_label: None,
            },
            Seat {
                instance_id: "seat-ex-desk".to_string(),
                role: Role::DeskWorker,
                display_name: "Sol".to_string(),
                runner_kind: RunnerKind::Cli,
                backend_label: "Codex".to_string(),
                model_label: None,
            },
        ],
        rules: vec![rule],
        pins: vec![Pin {
            id: "pin-ex-1".to_string(),
            title: "Sill depth spec".to_string(),
            note: "Keep the sill depth at 38 mm.".to_string(),
            artifact_id: Some("art-window-section".to_string()),
        }],
        artifacts,
        handoffs: vec![Handoff {
            request_id: "req-window-sill".to_string(),
            brief: "Find a side view showing how the sill meets the frame.".to_string(),
            requester_seat_id: "seat-ex-main".to_string(),
            assigned_seat_id: "seat-ex-desk".to_string(),
            state: HandoffState::Requested,
            returned_artifact_ids: Vec::new(),
            chosen_artifact_id: None,
            follow_up_note: None,
            applied_rules: Vec::new(),
        }],
        events: Vec::new(),
        bridges,
        skills,
        active_work_artifact_id: Some("art-window-section".to_string()),
        selected_panel_id: Some("leader".to_string()),
        selected_connection_id: None,
        selected_event_id: None,
        selected_bridge_id: Some("bridge-project-files".to_string()),
        prefs: Default::default(),
        stage_favorites: Vec::new(),
        workers: Vec::new(),
        auto_worker_mode: false,
        worker_cli_flags: crate::model::default_worker_cli_flags(),
        workers_board_migrated: false,
        leader_active_tab_id: Some("leader-cli".to_string()),
        leader_tabs: crate::model::default_leader_tabs(),
        boss_auto_mode: true,
        boss_auto_forward_direct: false,
        boss_max_rounds: 6,
    }
}

fn apply_step(ws: &mut WorkspaceData, step: usize) {
    match step {
        1 => {
            if let Some(h) = ws.handoffs.first_mut() {
                h.state = HandoffState::Requested;
            }
            ws.push_event_dedup(Event {
                event_id: "evt-ex-1".to_string(),
                request_id: "req-window-sill".to_string(),
                from_panel_id: Some("main-worker".to_string()),
                to_panel_id: Some("leader".to_string()),
                connection_id: Some("conn-main-leader".to_string()),
                from_label: "Main worker".to_string(),
                to_label: "Leader".to_string(),
                kind: EventKind::Requested,
                summary: "Main worker requested a side view".to_string(),
                timestamp: "14:08".to_string(),
                source: "example".to_string(),
                artifact_ids: Vec::new(),
                action_used: None,
            });
        }
        2 => {
            let applied: Vec<AppliedRuleSnapshot> = ws
                .rules
                .iter()
                .filter(|r| r.enabled)
                .map(|r| AppliedRuleSnapshot {
                    rule_id: r.id.clone(),
                    recipient_scope: r.recipient_scope.clone(),
                    text: r.text.clone(),
                })
                .collect();
            if let Some(h) = ws.handoffs.first_mut() {
                h.state = HandoffState::Assigned;
                h.applied_rules = applied;
            }
            ws.push_event_dedup(Event {
                event_id: "evt-ex-2".to_string(),
                request_id: "req-window-sill".to_string(),
                from_panel_id: Some("leader".to_string()),
                to_panel_id: Some("desk-worker".to_string()),
                connection_id: Some("conn-leader-desk".to_string()),
                from_label: "Astra".to_string(),
                to_label: "Sol".to_string(),
                kind: EventKind::Assigned,
                summary: "Astra assigned Sol".to_string(),
                timestamp: "14:08".to_string(),
                source: "example".to_string(),
                artifact_ids: Vec::new(),
                action_used: Some("File lookup".to_string()),
            });
        }
        3 => {
            let ret_ids = vec!["art-sill-side-a".to_string(), "art-sill-side-b".to_string()];
            if let Some(h) = ws.handoffs.first_mut() {
                h.state = HandoffState::Returned;
                h.returned_artifact_ids = ret_ids.clone();
            }
            ws.push_event_dedup(Event {
                event_id: "evt-ex-3".to_string(),
                request_id: "req-window-sill".to_string(),
                from_panel_id: Some("desk-worker".to_string()),
                to_panel_id: Some("leader".to_string()),
                connection_id: Some("conn-leader-desk".to_string()),
                from_label: "Sol".to_string(),
                to_label: "Astra".to_string(),
                kind: EventKind::Returned,
                summary: "Sol returned two images".to_string(),
                timestamp: "14:09".to_string(),
                source: "example".to_string(),
                artifact_ids: ret_ids,
                action_used: Some("Image preview".to_string()),
            });
        }
        4 => {
            let ret_ids = vec!["art-sill-side-a".to_string(), "art-sill-side-b".to_string()];
            if let Some(h) = ws.handoffs.first_mut() {
                h.state = HandoffState::Delivered;
                h.returned_artifact_ids = ret_ids.clone();
            }
            ws.push_event_dedup(Event {
                event_id: "evt-ex-4".to_string(),
                request_id: "req-window-sill".to_string(),
                from_panel_id: Some("leader".to_string()),
                to_panel_id: Some("main-worker".to_string()),
                connection_id: Some("conn-main-leader".to_string()),
                from_label: "Astra".to_string(),
                to_label: "Main worker".to_string(),
                kind: EventKind::Delivered,
                summary: "Astra delivered the references".to_string(),
                timestamp: "14:09".to_string(),
                source: "example".to_string(),
                artifact_ids: ret_ids,
                action_used: Some("Open preview".to_string()),
            });
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn dummy_assets() -> ExampleAssetPaths {
        ExampleAssetPaths {
            window_section: PathBuf::from("/tmp/window-section.png"),
            sill_side_a: PathBuf::from("/tmp/sill-side-a.png"),
            sill_side_b: PathBuf::from("/tmp/sill-side-b.png"),
        }
    }

    #[test]
    fn replay_carries_same_request_and_links_two_files() {
        let mut session = ExampleSession::new(dummy_assets(), true);
        while session.step_forward() {}

        assert_eq!(session.workspace.events.len(), 4);
        for evt in &session.workspace.events {
            assert_eq!(evt.request_id, "req-window-sill");
        }
        let delivery = &session.workspace.events[3];
        assert_eq!(delivery.kind, EventKind::Delivered);
        assert_eq!(
            delivery.artifact_ids,
            vec!["art-sill-side-a".to_string(), "art-sill-side-b".to_string()]
        );
        assert_eq!(
            session.workspace.handoffs[0].applied_rules[0].text,
            "Check our project references before you search the web."
        );
    }

    #[test]
    fn use_this_and_ask_for_another_preserve_original_brief() {
        let mut session = ExampleSession::new(dummy_assets(), false);
        session.choose_returned_artifact("art-sill-side-a");
        assert_eq!(
            session.workspace.handoffs[0].chosen_artifact_id.as_deref(),
            Some("art-sill-side-a")
        );

        session.request_another_view("Show the back groove against the jamb.");
        let h = &session.workspace.handoffs[0];
        assert_eq!(
            h.brief,
            "Find a side view showing how the sill meets the frame."
        );
        assert_eq!(h.state, HandoffState::FollowUpRequested);
        assert_eq!(
            h.follow_up_note.as_deref(),
            Some("Show the back groove against the jamb.")
        );
    }
}
