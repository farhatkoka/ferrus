use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use productivity_workspace::assets::ExampleAssetPaths;
use productivity_workspace::example::ExampleSession;
use productivity_workspace::files::{
    LoadedArtifactContent, add_local_artifact, load_artifact_bounded, repair_artifact_location,
};
use productivity_workspace::geometry::{BoardTransform, default_personal_workspace};
use productivity_workspace::model::{
    BoardRect, Event, EventKind, HandoffState, LeaderRule, PanelKind, Pin, Role, RunnerKind, Seat,
};
use productivity_workspace::persistence::{PersistenceError, StateStore};
use productivity_workspace::routing::route_all;

fn unique_temp_dir(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    std::env::temp_dir().join(format!("pw-int-{tag}-{}-{nanos}", std::process::id()))
}

fn dummy_assets(dir: &Path) -> ExampleAssetPaths {
    ExampleAssetPaths {
        window_section: dir.join("window-section.png"),
        sill_side_a: dir.join("sill-side-a.png"),
        sill_side_b: dir.join("sill-side-b.png"),
    }
}

#[test]
fn acceptance_geometry_and_window_scaling() {
    let ws = default_personal_workspace("personal");
    assert_eq!(ws.panels.len(), 10);
    assert_eq!(ws.connections.len(), 8);

    // 1440x860 exact client allocation
    let t_full = BoardTransform::compute(1440.0, 860.0, true);
    assert!((t_full.scale - 1.0).abs() < 1e-9);
    for p in &ws.panels {
        let sr = t_full.board_to_screen_rect(p.rect);
        assert!((sr.x - p.rect.x).abs() < 2.0);
        assert!((sr.y - p.rect.y).abs() < 2.0);
        assert!((sr.w - p.rect.w).abs() < 2.0);
        assert!((sr.h - p.rect.h).abs() < 2.0);
    }

    // 1280x680 still fits overview (s >= 0.76)
    let t_laptop = BoardTransform::compute(1280.0, 680.0, true);
    assert!(!t_laptop.is_narrow(1.0));

    // 900x600 switches to narrow single-panel mode (s < 0.76)
    let t_narrow = BoardTransform::compute(900.0, 600.0, true);
    assert!(t_narrow.is_narrow(1.0));
}

#[test]
fn acceptance_role_handoff_example_isolation_and_return_to_personal() {
    let dir = unique_temp_dir("isolation");
    fs::create_dir_all(&dir).expect("mkdir");
    let store = StateStore::with_root(&dir);

    let mut personal = default_personal_workspace("personal");
    personal.pins.push(Pin {
        id: "pin-user".to_string(),
        title: "Personal note".to_string(),
        note: "Keep personal note intact.".to_string(),
        artifact_id: None,
    });
    personal.seats = vec![
        Seat {
            instance_id: "seat-codex-1".to_string(),
            role: Role::Leader,
            display_name: "Astra".to_string(),
            runner_kind: RunnerKind::Cli,
            backend_label: "Codex".to_string(),
            model_label: Some("max".to_string()),
        },
        Seat {
            instance_id: "seat-agy".to_string(),
            role: Role::MainWorker,
            display_name: "Main".to_string(),
            runner_kind: RunnerKind::Cli,
            backend_label: "agy".to_string(),
            model_label: None,
        },
        Seat {
            instance_id: "seat-codex-2".to_string(),
            role: Role::DeskWorker,
            display_name: "Sol".to_string(),
            runner_kind: RunnerKind::Cli,
            backend_label: "Codex".to_string(),
            model_label: None,
        },
    ];
    personal.rules.push(LeaderRule {
        id: "rule-p1".to_string(),
        author: "Farhat".to_string(),
        recipient_scope: "Astra → Sol".to_string(),
        order: 1,
        text: "Check project files first.".to_string(),
        enabled: true,
    });
    store.save_workspace(&personal).expect("save personal");

    // Run example replay twice in memory; personal store must stay untouched.
    let mut ex = ExampleSession::new(dummy_assets(&dir), true);
    for _ in 0..2 {
        ex.reset(true);
        while ex.step_forward() {}
        assert_eq!(ex.workspace.events.len(), 4);
        assert_eq!(ex.workspace.handoffs[0].state, HandoffState::Delivered);
        // Duplicate delivery ID check
        let dup = ex.workspace.events[3].clone();
        assert!(!ex.workspace.push_event_dedup(dup));
        assert_eq!(ex.workspace.events.len(), 4);
    }

    let reloaded = store.load_workspace("personal").expect("reload personal");
    assert_eq!(reloaded.pins.len(), 1);
    assert_eq!(reloaded.events.len(), 0);
    assert_eq!(reloaded.seats[0].instance_id, "seat-codex-1");
    assert_eq!(reloaded.seats[2].instance_id, "seat-codex-2");
    assert_eq!(reloaded.rules[0].text, "Check project files first.");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn acceptance_missing_file_recovery_and_unwritable_state_error() {
    let dir = unique_temp_dir("errors");
    fs::create_dir_all(&dir).expect("mkdir");
    let missing_file = dir.join("gone.txt");
    let good_file = dir.join("note.md");
    fs::write(&good_file, "# Recovered\nSill depth 38 mm.").expect("write good");

    let mut ws = default_personal_workspace("personal");
    let aid_missing = add_local_artifact(&mut ws, &missing_file);
    let aid_good = add_local_artifact(&mut ws, &good_file);

    assert!(matches!(
        load_artifact_bounded(ws.artifact(&aid_missing).expect("missing")),
        LoadedArtifactContent::Missing { .. }
    ));
    assert!(matches!(
        load_artifact_bounded(ws.artifact(&aid_good).expect("good")),
        LoadedArtifactContent::TextExcerpt { .. }
    ));

    assert!(repair_artifact_location(&mut ws, &aid_missing, &good_file));
    assert!(matches!(
        load_artifact_bounded(ws.artifact(&aid_missing).expect("repaired")),
        LoadedArtifactContent::TextExcerpt { .. }
    ));

    // Unwritable state directory: place a regular file where workspaces dir needs to be created
    let blocker = dir.join("blocked-root");
    fs::write(&blocker, "not a directory").expect("write blocker");
    let bad_store = StateStore::with_root(&blocker);
    let err = bad_store.save_workspace(&ws).expect_err("must fail save");
    assert!(matches!(err, PersistenceError::Io { .. }));

    // Routing remains intact across hide/restore and resize
    if let Some(p) = ws.panel_mut(PanelKind::Leader.default_id()) {
        p.rect = BoardRect::new(660.0, 310.0, 280.0, 196.0);
    }
    let wires = route_all(&ws.connections, &ws.panels);
    assert_eq!(wires.len(), 8);

    // Event deduplication sanity
    assert!(ws.push_event_dedup(Event {
        event_id: "e1".to_string(),
        request_id: "r1".to_string(),
        from_panel_id: None,
        to_panel_id: None,
        connection_id: None,
        from_label: "a".to_string(),
        to_label: "b".to_string(),
        kind: EventKind::LocalAction,
        summary: "s".to_string(),
        timestamp: "now".to_string(),
        source: "local".to_string(),
        artifact_ids: vec![],
        action_used: None,
    }));

    let _ = fs::remove_dir_all(&dir);
}
