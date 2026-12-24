use std::fmt;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::geometry::default_personal_workspace;
use crate::model::{CURRENT_SCHEMA_VERSION, WorkspaceData};

#[derive(Debug)]
pub enum PersistenceError {
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    Parse {
        path: PathBuf,
        source: serde_json::Error,
    },
    UnsupportedSchemaVersion {
        path: PathBuf,
        found: u32,
        supported: u32,
    },
}

impl fmt::Display for PersistenceError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io { path, source } => {
                write!(f, "I/O error at {}: {source}", path.display())
            }
            Self::Parse { path, source } => {
                write!(f, "Invalid workspace JSON at {}: {source}", path.display())
            }
            Self::UnsupportedSchemaVersion {
                path,
                found,
                supported,
            } => write!(
                f,
                "Unsupported schema version {found} in {} (this build supports up to {supported})",
                path.display()
            ),
        }
    }
}

impl std::error::Error for PersistenceError {}

#[derive(Debug, Clone)]
pub struct StateStore {
    root_dir: PathBuf,
}

impl StateStore {
    #[must_use]
    pub fn from_env_or_xdg() -> Self {
        if let Some(override_dir) = std::env::var_os("PRODUCTIVITY_WORKSPACE_STATE_DIR")
            && !override_dir.is_empty()
        {
            return Self {
                root_dir: PathBuf::from(override_dir),
            };
        }
        let base = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                let home = std::env::var_os("HOME")
                    .map(PathBuf::from)
                    .unwrap_or_else(|| PathBuf::from("."));
                home.join(".local/share")
            });
        Self {
            root_dir: base.join("productivity-workspace"),
        }
    }

    #[must_use]
    pub fn with_root(root_dir: impl Into<PathBuf>) -> Self {
        Self {
            root_dir: root_dir.into(),
        }
    }

    #[must_use]
    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    #[must_use]
    pub fn workspace_dir(&self, workspace_id: &str) -> PathBuf {
        self.root_dir.join("workspaces").join(workspace_id)
    }

    #[must_use]
    pub fn workspace_file(&self, workspace_id: &str) -> PathBuf {
        self.workspace_dir(workspace_id).join("workspace.json")
    }

    #[must_use]
    pub fn backup_file(&self, workspace_id: &str) -> PathBuf {
        self.workspace_dir(workspace_id).join("workspace.json.bak")
    }

    pub fn load_workspace(&self, workspace_id: &str) -> Result<WorkspaceData, PersistenceError> {
        let path = self.workspace_file(workspace_id);
        if !path.exists() {
            return Ok(default_personal_workspace(workspace_id));
        }
        let raw = fs::read_to_string(&path).map_err(|source| PersistenceError::Io {
            path: path.clone(),
            source,
        })?;
        let probe: serde_json::Value =
            serde_json::from_str(&raw).map_err(|source| PersistenceError::Parse {
                path: path.clone(),
                source,
            })?;
        if let Some(version) = probe.get("schema_version").and_then(|v| v.as_u64())
            && version > u64::from(CURRENT_SCHEMA_VERSION)
        {
            return Err(PersistenceError::UnsupportedSchemaVersion {
                path,
                found: version as u32,
                supported: CURRENT_SCHEMA_VERSION,
            });
        }
        let mut data: WorkspaceData =
            serde_json::from_value(probe).map_err(|source| PersistenceError::Parse {
                path: path.clone(),
                source,
            })?;
        if data.schema_version > CURRENT_SCHEMA_VERSION {
            return Err(PersistenceError::UnsupportedSchemaVersion {
                path,
                found: data.schema_version,
                supported: CURRENT_SCHEMA_VERSION,
            });
        }
        sanitize_workspace_seats(&mut data);
        ensure_default_panels(&mut data);
        migrate_unified_workers_board(&mut data);
        Ok(data)
    }

    pub fn save_workspace(&self, data: &WorkspaceData) -> Result<PathBuf, PersistenceError> {
        let dir = self.workspace_dir(&data.workspace_id);
        fs::create_dir_all(&dir).map_err(|source| PersistenceError::Io {
            path: dir.clone(),
            source,
        })?;

        let target = self.workspace_file(&data.workspace_id);
        if target.exists() {
            // Protect against clobbering a newer schema version written by a future release.
            if let Ok(existing_raw) = fs::read_to_string(&target)
                && let Ok(existing_val) = serde_json::from_str::<serde_json::Value>(&existing_raw)
                && let Some(version) = existing_val.get("schema_version").and_then(|v| v.as_u64())
                && version > u64::from(CURRENT_SCHEMA_VERSION)
            {
                return Err(PersistenceError::UnsupportedSchemaVersion {
                    path: target,
                    found: version as u32,
                    supported: CURRENT_SCHEMA_VERSION,
                });
            }
            if serde_json::from_str::<WorkspaceData>(
                &fs::read_to_string(&target).unwrap_or_default(),
            )
            .is_ok()
            {
                let _ = fs::copy(&target, self.backup_file(&data.workspace_id));
            }
        }

        let payload =
            serde_json::to_string_pretty(data).map_err(|source| PersistenceError::Parse {
                path: target.clone(),
                source,
            })?;

        let tmp_name = format!(".workspace.json.tmp.{}", std::process::id());
        let tmp_path = dir.join(tmp_name);
        {
            let mut file = File::create(&tmp_path).map_err(|source| PersistenceError::Io {
                path: tmp_path.clone(),
                source,
            })?;
            file.write_all(payload.as_bytes())
                .map_err(|source| PersistenceError::Io {
                    path: tmp_path.clone(),
                    source,
                })?;
            file.sync_all().map_err(|source| PersistenceError::Io {
                path: tmp_path.clone(),
                source,
            })?;
        }

        fs::rename(&tmp_path, &target).map_err(|source| {
            let _ = fs::remove_file(&tmp_path);
            PersistenceError::Io {
                path: target.clone(),
                source,
            }
        })?;

        Ok(target)
    }
}

fn migrate_unified_workers_board(ws: &mut WorkspaceData) {
    if ws.workers_board_migrated || ws.workspace_id == "example-window-study" {
        return;
    }
    ws.workers_board_migrated = true;
    if ws.worker_cli_flags.is_empty() {
        ws.worker_cli_flags = crate::model::default_worker_cli_flags();
    }
    if let Some(desk) = ws.panel_mut("desk-worker") {
        desk.visible = false;
    }
}

/// Ensures workspaces saved before newer slots (like Slot 9 `App stage` or Slot 10 `Connectors`)
/// automatically receive those missing default cards without overlapping existing panels.
fn ensure_default_panels(ws: &mut WorkspaceData) {
    let mut next_z = ws.panels.iter().map(|p| p.z_index).max().unwrap_or(0) + 1;
    let preferred_stage = crate::model::BoardRect::new(740.0, 10.0, 484.0, 306.0);
    let preferred_connectors = crate::model::BoardRect::new(1044.0, 428.0, 365.0, 333.0);
    for kind in crate::model::PanelKind::ALL {
        let id = kind.default_id();
        if ws.panel(id).is_none() {
            let rect = if kind == crate::model::PanelKind::AppStage
                && !rects_overlap_any(preferred_stage, &ws.panels)
            {
                preferred_stage
            } else if kind == crate::model::PanelKind::Connectors
                && !rects_overlap_any(preferred_connectors, &ws.panels)
            {
                preferred_connectors
            } else {
                crate::geometry::preset_rect(kind)
            };
            ws.panels.push(crate::model::PanelState {
                id: id.to_string(),
                slot: kind.slot_number(),
                kind,
                title: kind.default_title().to_string(),
                rect,
                z_index: next_z,
                visible: true,
                popout_size: None,
            });
            next_z += 1;
        }
    }
    if ws.leader_tabs.is_empty() {
        ws.leader_tabs = crate::model::default_leader_tabs();
    }
    if ws.leader_active_tab_id.is_none() {
        ws.leader_active_tab_id = Some(
            ws.leader_tabs
                .first()
                .map(|t| t.id.clone())
                .unwrap_or_else(|| "leader-cli".to_string()),
        );
    }
    if ws.boss_max_rounds == 0 {
        ws.boss_max_rounds = 6;
    }
}

fn rects_overlap_any(
    candidate: crate::model::BoardRect,
    panels: &[crate::model::PanelState],
) -> bool {
    panels.iter().any(|p| {
        p.visible
            && candidate.x < p.rect.x + p.rect.w
            && candidate.x + candidate.w > p.rect.x
            && candidate.y < p.rect.y + p.rect.h
            && candidate.y + candidate.h > p.rect.y
    })
}

/// Repairs legacy persisted seats where an effort token (e.g. `"xhigh"`) was mistakenly stored
/// as `display_name` or compound `model_label` (`"xhigh · xhigh"`).
fn sanitize_workspace_seats(ws: &mut WorkspaceData) {
    for seat in &mut ws.seats {
        if !seat.is_assigned() {
            continue;
        }
        let ml_parts = seat
            .model_label
            .as_deref()
            .and_then(|ml| ml.split_once('·'))
            .map(|(h, t)| (h.trim(), t.trim()));
        let bad_name = crate::harness_layer::is_effort_token(&seat.display_name);
        let bad_compound_label =
            ml_parts.is_some_and(|(h, _)| crate::harness_layer::is_effort_token(h));
        if bad_name || bad_compound_label {
            let effort = ml_parts
                .map(|(_, t)| t)
                .filter(|s| !s.is_empty())
                .map(crate::harness_layer::normalize_effort)
                .or_else(|| {
                    bad_name.then(|| crate::harness_layer::normalize_effort(&seat.display_name))
                });
            let safe_name = if !bad_name && !seat.display_name.trim().is_empty() {
                seat.display_name.trim().to_string()
            } else if !seat.backend_label.trim().is_empty()
                && !crate::harness_layer::is_effort_token(&seat.backend_label)
            {
                seat.backend_label.trim().to_ascii_lowercase()
            } else {
                "auto".to_string()
            };
            seat.display_name = safe_name.clone();
            seat.model_label = Some(match effort {
                Some(eff) => format!("{safe_name} · {eff}"),
                None => safe_name,
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{LeaderRule, Pin, Role, RunnerKind, Seat};
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_store(name: &str) -> StateStore {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir =
            std::env::temp_dir().join(format!("pw-test-{name}-{}-{nanos}", std::process::id()));
        StateStore::with_root(dir)
    }

    #[test]
    fn roundtrip_preserves_independent_codex_seats_rules_and_pins() {
        let store = temp_store("roundtrip");
        let mut ws = default_personal_workspace("personal");
        ws.seats = vec![
            Seat {
                instance_id: "seat-leader-codex".to_string(),
                role: Role::Leader,
                display_name: "Astra".to_string(),
                runner_kind: RunnerKind::Cli,
                backend_label: "Codex".to_string(),
                model_label: Some("max".to_string()),
            },
            Seat {
                instance_id: "seat-main-agy".to_string(),
                role: Role::MainWorker,
                display_name: "Window study".to_string(),
                runner_kind: RunnerKind::Cli,
                backend_label: "agy".to_string(),
                model_label: None,
            },
            Seat {
                instance_id: "seat-desk-codex".to_string(),
                role: Role::DeskWorker,
                display_name: "Sol".to_string(),
                runner_kind: RunnerKind::Cli,
                backend_label: "Codex".to_string(),
                model_label: Some("standard".to_string()),
            },
        ];
        ws.rules.push(LeaderRule {
            id: "rule-1".to_string(),
            author: "Farhat".to_string(),
            recipient_scope: "Astra → Sol".to_string(),
            order: 1,
            text: "Check our project references before you search the web.".to_string(),
            enabled: true,
        });
        ws.pins.push(Pin {
            id: "pin-1".to_string(),
            title: "Sill depth".to_string(),
            note: "Keep the sill depth at 38 mm.".to_string(),
            artifact_id: None,
        });

        let saved_path = store.save_workspace(&ws).expect("save should succeed");
        assert!(saved_path.exists());

        let loaded = store
            .load_workspace("personal")
            .expect("load should succeed");
        assert_eq!(loaded.seats.len(), 3);
        assert_eq!(loaded.seats[0].instance_id, "seat-leader-codex");
        assert_eq!(loaded.seats[2].instance_id, "seat-desk-codex");
        assert_eq!(loaded.seats[0].display_name, "Astra");
        assert_eq!(loaded.seats[2].display_name, "Sol");
        assert_eq!(loaded.rules.len(), 1);
        assert_eq!(loaded.pins[0].note, "Keep the sill depth at 38 mm.");

        let _ = fs::remove_dir_all(store.root_dir());
    }

    #[test]
    fn refuses_to_overwrite_newer_schema_version() {
        let store = temp_store("schema");
        let dir = store.workspace_dir("personal");
        fs::create_dir_all(&dir).expect("mkdir");
        let file = store.workspace_file("personal");
        fs::write(
            &file,
            r#"{"schema_version": 99, "workspace_id": "personal"}"#,
        )
        .expect("write");

        let load_err = store.load_workspace("personal").expect_err("must reject");
        assert!(matches!(
            load_err,
            PersistenceError::UnsupportedSchemaVersion { found: 99, .. }
        ));

        let ws = default_personal_workspace("personal");
        let save_err = store.save_workspace(&ws).expect_err("must refuse save");
        assert!(matches!(
            save_err,
            PersistenceError::UnsupportedSchemaVersion { found: 99, .. }
        ));

        let _ = fs::remove_dir_all(store.root_dir());
    }

    #[test]
    fn sanitizes_stale_effort_only_seat_names() {
        let store = temp_store("sanitize-seat");
        let mut ws = default_personal_workspace("personal");
        ws.seats.retain(|s| s.role != Role::Leader);
        ws.seats.push(Seat {
            instance_id: "seat-layer-leader-agy".to_string(),
            role: Role::Leader,
            display_name: "xhigh".to_string(),
            runner_kind: RunnerKind::Cli,
            backend_label: "agy".to_string(),
            model_label: Some("xhigh · xhigh".to_string()),
        });
        store.save_workspace(&ws).expect("save");
        let loaded = store.load_workspace("personal").expect("load");
        let leader = loaded.seat_for_role(Role::Leader).expect("leader seat");
        assert_ne!(leader.display_name, "xhigh");
        assert_eq!(leader.display_name, "agy");
        assert_eq!(leader.model_label.as_deref(), Some("agy · xhigh"));
        let _ = fs::remove_dir_all(store.root_dir());
    }

    #[test]
    fn migrates_legacy_workspace_to_add_connectors_without_clobbering() {
        let store = temp_store("migrate-connectors");
        let mut ws = default_personal_workspace("personal");
        ws.panels
            .retain(|p| p.kind != crate::model::PanelKind::Connectors);
        // Match Farhat's unified live board geometry (DeskWorker hidden, SkillsTools ends above y=428).
        if let Some(d) = ws.panel_mut("desk-worker") {
            d.visible = false;
        }
        if let Some(st) = ws.panel_mut("skills-tools") {
            st.rect = crate::model::BoardRect::new(1239.0, 0.0, 170.0, 410.0);
        }
        ws.leader_tabs.clear();
        ws.leader_active_tab_id = None;
        ws.boss_max_rounds = 0;
        store.save_workspace(&ws).expect("save");
        let loaded = store.load_workspace("personal").expect("load");
        let conn = loaded
            .panel("connectors")
            .expect("connectors card auto-added");
        assert_eq!(conn.slot, 10);
        assert_eq!(
            conn.rect,
            crate::model::BoardRect::new(1044.0, 428.0, 365.0, 333.0)
        );
        assert!(loaded.leader_tabs.len() >= 2);
        assert_eq!(loaded.leader_active_tab_id.as_deref(), Some("leader-cli"));
        assert_eq!(loaded.boss_max_rounds, 6);
        let _ = fs::remove_dir_all(store.root_dir());
    }
}
