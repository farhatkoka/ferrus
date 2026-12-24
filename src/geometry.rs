use crate::model::{
    AppBridge, BoardRect, BridgeAction, BridgeStatus, CURRENT_SCHEMA_VERSION, Connection,
    PanelKind, PanelState, PortAnchor, Role, Seat, Side, SkillEntry, WorkspaceData, WorkspacePrefs,
};

pub const BOARD_WIDTH: f64 = 1440.0;
pub const BOARD_HEIGHT: f64 = 860.0;
pub const HEADER_HEIGHT: f64 = 32.0;
pub const NARROW_SCALE_THRESHOLD: f64 = 0.76;
pub const MIN_PANEL_WIDTH: f64 = 170.0;
pub const MIN_PANEL_HEIGHT: f64 = 120.0;
pub const HEADER_KEEP_VISIBLE_X: f64 = 72.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoardTransform {
    pub scale: f64,
    pub offset_x: f64,
    pub offset_y: f64,
    pub client_w: f64,
    pub client_h: f64,
}

impl BoardTransform {
    #[must_use]
    pub fn compute(client_w: f64, client_h: f64, fit_to_window: bool) -> Self {
        let w = client_w.max(1.0);
        let h = client_h.max(1.0);
        if !fit_to_window {
            let ox = ((w - BOARD_WIDTH) * 0.5).max(0.0);
            let oy = ((h - BOARD_HEIGHT) * 0.5).max(0.0);
            return Self {
                scale: 1.0,
                offset_x: ox,
                offset_y: oy,
                client_w: w,
                client_h: h,
            };
        }
        let scale = (w / BOARD_WIDTH).min(h / BOARD_HEIGHT).min(1.0);
        let ox = (w - BOARD_WIDTH * scale) * 0.5;
        let oy = (h - BOARD_HEIGHT * scale) * 0.5;
        Self {
            scale,
            offset_x: ox,
            offset_y: oy,
            client_w: w,
            client_h: h,
        }
    }

    #[must_use]
    pub fn board_to_screen_rect(self, rect: BoardRect) -> BoardRect {
        BoardRect {
            x: self.offset_x + rect.x * self.scale,
            y: self.offset_y + rect.y * self.scale,
            w: rect.w * self.scale,
            h: rect.h * self.scale,
        }
    }

    #[must_use]
    pub fn board_to_screen_point(self, bx: f64, by: f64) -> (f64, f64) {
        (
            self.offset_x + bx * self.scale,
            self.offset_y + by * self.scale,
        )
    }

    #[must_use]
    pub fn screen_to_board_point(self, sx: f64, sy: f64) -> (f64, f64) {
        (
            (sx - self.offset_x) / self.scale,
            (sy - self.offset_y) / self.scale,
        )
    }

    #[must_use]
    pub fn is_narrow(self, text_scale: f64) -> bool {
        let effective_scale = self.scale / text_scale.max(1.0);
        effective_scale < NARROW_SCALE_THRESHOLD
    }
}

#[must_use]
pub const fn preset_rect(kind: PanelKind) -> BoardRect {
    match kind {
        PanelKind::Leader => BoardRect::new(640.0, 302.0, 259.0, 188.0),
        PanelKind::DeskWorker => BoardRect::new(984.0, 310.0, 207.0, 317.0),
        PanelKind::SkillsTools => BoardRect::new(1213.0, 109.0, 217.0, 416.0),
        PanelKind::Pit => BoardRect::new(884.0, 104.0, 306.0, 181.0),
        PanelKind::WorkSurface => BoardRect::new(436.0, 46.0, 440.0, 216.0),
        PanelKind::AppBridges => BoardRect::new(109.0, 134.0, 287.0, 196.0),
        PanelKind::MainWorker => BoardRect::new(194.0, 384.0, 334.0, 300.0),
        PanelKind::WorkLog => BoardRect::new(549.0, 601.0, 371.0, 202.0),
        PanelKind::AppStage => BoardRect::new(16.0, 702.0, 496.0, 146.0),
        PanelKind::Connectors => BoardRect::new(1235.0, 560.0, 195.0, 280.0),
    }
}

/// Edge-aligned 4-column studio layout that fits cleanly above the viewport edge
/// with uniform 18px gutters, zero overlaps, and Leader centered as the hero.
#[must_use]
pub const fn tidy_studio_rect(kind: PanelKind) -> BoardRect {
    match kind {
        PanelKind::AppBridges => BoardRect::new(24.0, 12.0, 300.0, 212.0),
        PanelKind::MainWorker => BoardRect::new(24.0, 242.0, 300.0, 538.0),
        PanelKind::WorkSurface => BoardRect::new(342.0, 12.0, 416.0, 260.0),
        PanelKind::Leader => BoardRect::new(342.0, 290.0, 416.0, 490.0),
        PanelKind::AppStage => BoardRect::new(776.0, 12.0, 408.0, 356.0),
        PanelKind::WorkLog => BoardRect::new(776.0, 386.0, 408.0, 214.0),
        PanelKind::Pit => BoardRect::new(776.0, 618.0, 408.0, 162.0),
        PanelKind::DeskWorker => BoardRect::new(776.0, 386.0, 408.0, 214.0),
        PanelKind::SkillsTools => BoardRect::new(1202.0, 12.0, 214.0, 548.0),
        PanelKind::Connectors => BoardRect::new(1202.0, 578.0, 214.0, 202.0),
    }
}

#[must_use]
pub fn default_panels() -> Vec<PanelState> {
    PanelKind::ALL
        .into_iter()
        .enumerate()
        .map(|(idx, kind)| PanelState {
            id: kind.default_id().to_string(),
            slot: kind.slot_number(),
            kind,
            title: kind.default_title().to_string(),
            rect: preset_rect(kind),
            z_index: (idx as u32) + 1,
            visible: true,
            popout_size: None,
        })
        .collect()
}

#[must_use]
pub fn default_connections() -> Vec<Connection> {
    vec![
        Connection {
            id: "conn-main-leader".to_string(),
            from: PortAnchor {
                panel_id: "main-worker".to_string(),
                side: Side::Right,
                fraction: 0.1733,
            },
            to: PortAnchor {
                panel_id: "leader".to_string(),
                side: Side::Left,
                fraction: 0.7128,
            },
            relationship: "Main worker ↔ Leader".to_string(),
            bidirectional: true,
        },
        Connection {
            id: "conn-leader-desk".to_string(),
            from: PortAnchor {
                panel_id: "leader".to_string(),
                side: Side::Right,
                fraction: 0.5532,
            },
            to: PortAnchor {
                panel_id: "desk-worker".to_string(),
                side: Side::Left,
                fraction: 0.3028,
            },
            relationship: "Leader ↔ Desk worker".to_string(),
            bidirectional: true,
        },
        Connection {
            id: "conn-leader-work".to_string(),
            from: PortAnchor {
                panel_id: "leader".to_string(),
                side: Side::Top,
                fraction: 0.4942,
            },
            to: PortAnchor {
                panel_id: "work-surface".to_string(),
                side: Side::Bottom,
                fraction: 0.7545,
            },
            relationship: "Leader ↔ Work surface".to_string(),
            bidirectional: true,
        },
        Connection {
            id: "conn-leader-pit".to_string(),
            from: PortAnchor {
                panel_id: "leader".to_string(),
                side: Side::Top,
                fraction: 0.8494,
            },
            to: PortAnchor {
                panel_id: "pit".to_string(),
                side: Side::Bottom,
                fraction: 0.1438,
            },
            relationship: "Leader ↔ Pit".to_string(),
            bidirectional: true,
        },
        Connection {
            id: "conn-bridges-leader".to_string(),
            from: PortAnchor {
                panel_id: "app-bridges".to_string(),
                side: Side::Right,
                fraction: 0.50,
            },
            to: PortAnchor {
                panel_id: "leader".to_string(),
                side: Side::Left,
                fraction: 0.2872,
            },
            relationship: "App bridges ↔ Leader".to_string(),
            bidirectional: true,
        },
        Connection {
            id: "conn-bridges-main".to_string(),
            from: PortAnchor {
                panel_id: "app-bridges".to_string(),
                side: Side::Bottom,
                fraction: 0.5470,
            },
            to: PortAnchor {
                panel_id: "main-worker".to_string(),
                side: Side::Top,
                fraction: 0.2156,
            },
            relationship: "App bridges ↔ Main worker".to_string(),
            bidirectional: true,
        },
        Connection {
            id: "conn-desk-skills".to_string(),
            from: PortAnchor {
                panel_id: "desk-worker".to_string(),
                side: Side::Right,
                fraction: 0.5110,
            },
            to: PortAnchor {
                panel_id: "skills-tools".to_string(),
                side: Side::Left,
                fraction: 0.8726,
            },
            relationship: "Desk worker ↔ Skills & tools".to_string(),
            bidirectional: true,
        },
        Connection {
            id: "conn-leader-log".to_string(),
            from: PortAnchor {
                panel_id: "leader".to_string(),
                side: Side::Bottom,
                fraction: 0.4942,
            },
            to: PortAnchor {
                panel_id: "work-log".to_string(),
                side: Side::Top,
                fraction: 0.5903,
            },
            relationship: "Leader → Work log".to_string(),
            bidirectional: false,
        },
    ]
}

#[must_use]
pub fn default_bridges() -> Vec<AppBridge> {
    vec![
        AppBridge {
            id: "bridge-project-files".to_string(),
            name: "Project files".to_string(),
            status: BridgeStatus::Local,
            actions: vec![
                BridgeAction {
                    name: "Attach file".to_string(),
                    inputs: "Local file path or dropped URI".to_string(),
                    expected_output: "Shared artifact record with bounded preview".to_string(),
                },
                BridgeAction {
                    name: "Open in app".to_string(),
                    inputs: "Artifact URI".to_string(),
                    expected_output: "System default app launched for non-image/text formats"
                        .to_string(),
                },
                BridgeAction {
                    name: "Locate file…".to_string(),
                    inputs: "Artifact ID + replacement file URI".to_string(),
                    expected_output: "Repairs all workspace references to the moved file"
                        .to_string(),
                },
            ],
        },
        AppBridge {
            id: "bridge-browser".to_string(),
            name: "Browser".to_string(),
            status: BridgeStatus::Unconfigured,
            actions: vec![BridgeAction {
                name: "Collect visual references".to_string(),
                inputs: "Search brief + reference angle constraints".to_string(),
                expected_output: "Downloaded local image artifacts with source attribution"
                    .to_string(),
            }],
        },
        AppBridge {
            id: "bridge-blender".to_string(),
            name: "Blender".to_string(),
            status: BridgeStatus::Unconfigured,
            actions: vec![BridgeAction {
                name: "Import reference image".to_string(),
                inputs: "Artifact image path + active scene".to_string(),
                expected_output: "Reference plane placed in active Blender project".to_string(),
            }],
        },
    ]
}

#[must_use]
pub fn default_skills() -> Vec<SkillEntry> {
    vec![
        SkillEntry {
            id: "skill-attach".to_string(),
            name: "Attach file".to_string(),
            available_locally: true,
            event_id: None,
            description: "Register a local image, note, or project file into shared artifacts."
                .to_string(),
        },
        SkillEntry {
            id: "skill-pin".to_string(),
            name: "Pin note".to_string(),
            available_locally: true,
            event_id: None,
            description: "Pin an instruction or artifact reference inside Pit.".to_string(),
        },
        SkillEntry {
            id: "skill-preview".to_string(),
            name: "Open preview".to_string(),
            available_locally: true,
            event_id: None,
            description: "Render a bounded image or text excerpt in Work surface.".to_string(),
        },
        SkillEntry {
            id: "skill-open-app".to_string(),
            name: "Open in app".to_string(),
            available_locally: true,
            event_id: None,
            description: "Hand off a project file to its configured desktop application."
                .to_string(),
        },
    ]
}

#[must_use]
pub fn default_personal_workspace(workspace_id: impl Into<String>) -> WorkspaceData {
    WorkspaceData {
        schema_version: CURRENT_SCHEMA_VERSION,
        workspace_id: workspace_id.into(),
        name: "Personal workspace".to_string(),
        panels: default_panels(),
        connections: default_connections(),
        seats: vec![
            Seat::unassigned(Role::Leader, "seat-leader-1"),
            Seat::unassigned(Role::MainWorker, "seat-main-1"),
            Seat::unassigned(Role::DeskWorker, "seat-desk-1"),
        ],
        rules: Vec::new(),
        pins: Vec::new(),
        artifacts: Vec::new(),
        handoffs: Vec::new(),
        events: Vec::new(),
        bridges: default_bridges(),
        skills: default_skills(),
        active_work_artifact_id: None,
        selected_panel_id: Some("leader".to_string()),
        selected_connection_id: None,
        selected_event_id: None,
        selected_bridge_id: Some("bridge-project-files".to_string()),
        prefs: WorkspacePrefs::default(),
        stage_favorites: Vec::new(),
        workers: Vec::new(),
        auto_worker_mode: false,
        worker_cli_flags: crate::model::default_worker_cli_flags(),
        workers_board_migrated: true,
        leader_active_tab_id: Some("leader-cli".to_string()),
        leader_tabs: crate::model::default_leader_tabs(),
        boss_auto_mode: true,
        boss_auto_forward_direct: false,
        boss_max_rounds: 6,
    }
}

/// Clamps a moved rectangle so at least a retrievable slice of its header remains inside the board.
#[must_use]
pub fn clamp_move_rect(rect: BoardRect) -> BoardRect {
    let min_x = -(rect.w - HEADER_KEEP_VISIBLE_X);
    let max_x = BOARD_WIDTH - HEADER_KEEP_VISIBLE_X;
    let min_y = 0.0;
    let max_y = BOARD_HEIGHT - HEADER_HEIGHT;
    BoardRect {
        x: rect.x.clamp(min_x, max_x),
        y: rect.y.clamp(min_y, max_y),
        w: rect.w,
        h: rect.h,
    }
}

/// Clamps a resized rectangle within minimum readable bounds and board edges.
#[must_use]
pub fn clamp_resize_rect(rect: BoardRect) -> BoardRect {
    let max_w = (BOARD_WIDTH - rect.x).max(MIN_PANEL_WIDTH);
    let max_h = (BOARD_HEIGHT - rect.y).max(MIN_PANEL_HEIGHT);
    BoardRect {
        x: rect.x,
        y: rect.y,
        w: rect.w.clamp(MIN_PANEL_WIDTH, max_w),
        h: rect.h.clamp(MIN_PANEL_HEIGHT, max_h),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preset_matches_translated_collage_geometry() {
        // Collage script desktop Y minus 40px Waybar reservation
        let leader = preset_rect(PanelKind::Leader);
        assert_eq!(leader, BoardRect::new(640.0, 302.0, 259.0, 188.0));
        let work_surface = preset_rect(PanelKind::WorkSurface);
        assert_eq!(work_surface, BoardRect::new(436.0, 46.0, 440.0, 216.0));
        let desk = preset_rect(PanelKind::DeskWorker);
        assert_eq!(desk, BoardRect::new(984.0, 310.0, 207.0, 317.0));
        let skills = preset_rect(PanelKind::SkillsTools);
        assert_eq!(skills, BoardRect::new(1213.0, 109.0, 217.0, 416.0));
        let pit = preset_rect(PanelKind::Pit);
        assert_eq!(pit, BoardRect::new(884.0, 104.0, 306.0, 181.0));
        let bridges = preset_rect(PanelKind::AppBridges);
        assert_eq!(bridges, BoardRect::new(109.0, 134.0, 287.0, 196.0));
        let main = preset_rect(PanelKind::MainWorker);
        assert_eq!(main, BoardRect::new(194.0, 384.0, 334.0, 300.0));
        let log = preset_rect(PanelKind::WorkLog);
        assert_eq!(log, BoardRect::new(549.0, 601.0, 371.0, 202.0));
    }

    #[test]
    fn transform_inverse_roundtrips_at_1280x680() {
        let t = BoardTransform::compute(1280.0, 680.0, true);
        assert!(t.scale > NARROW_SCALE_THRESHOLD);
        assert!(!t.is_narrow(1.0));
        let (sx, sy) = t.board_to_screen_point(640.0, 302.0);
        let (bx, by) = t.screen_to_board_point(sx, sy);
        assert!((bx - 640.0).abs() < 1e-6);
        assert!((by - 302.0).abs() < 1e-6);
    }

    #[test]
    fn narrow_threshold_triggers_below_0_76() {
        let t = BoardTransform::compute(900.0, 600.0, true);
        assert!(t.scale < NARROW_SCALE_THRESHOLD);
        assert!(t.is_narrow(1.0));
    }

    #[test]
    fn tidy_studio_layout_fits_without_overlap() {
        let rects: Vec<BoardRect> = PanelKind::ALL
            .into_iter()
            .filter(|k| *k != PanelKind::DeskWorker)
            .map(tidy_studio_rect)
            .collect();
        for (i, a) in rects.iter().enumerate() {
            assert!(a.x >= 0.0 && a.y >= 0.0);
            assert!(a.x + a.w <= BOARD_WIDTH);
            assert!(a.y + a.h <= 790.0);
            for b in rects.iter().skip(i + 1) {
                let overlap_x = a.x < b.x + b.w && a.x + a.w > b.x;
                let overlap_y = a.y < b.y + b.h && a.y + a.h > b.y;
                assert!(!(overlap_x && overlap_y), "overlap: {a:?} vs {b:?}");
            }
        }
    }
}
