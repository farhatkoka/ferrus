use std::path::Path;
use std::rc::Rc;

use gtk::gio;
use gtk::prelude::*;

use crate::bridge_maker::{
    BuiltBridgeMeta, build_and_register_bridge, scaffold_rust_bridge, scan_installed_desktop_apps,
    sync_built_bridge_into_ws,
};
use crate::failover::{FailoverProfile, FleetTargetKind, build_pty_launch_command, unix_now_secs};
use crate::files::add_local_artifact;
use crate::harness_layer::CliHarnessKind;
use crate::model::{Event, EventKind, PanelKind, Pin, PortAnchor, Role, RunnerKind, Seat, Side};
use crate::ui::actions::AppActions;
use crate::ui::state::SharedState;

pub fn show_assign_seat_dialog(
    parent: &gtk::ApplicationWindow,
    role: Role,
    state: &SharedState,
    actions: &AppActions,
) {
    let current = {
        let st = state.borrow();
        st.active_ws()
            .seat_for_role(role)
            .cloned()
            .unwrap_or_else(|| Seat::unassigned(role, format!("seat-{:?}", role).to_lowercase()))
    };

    let win = gtk::Window::builder()
        .title(format!("Assign {}", role.label()))
        .transient_for(parent)
        .modal(true)
        .default_width(380)
        .resizable(false)
        .build();
    win.add_css_class("pw-window-solid");

    let root = gtk::Box::new(gtk::Orientation::Vertical, 10);
    root.set_margin_top(14);
    root.set_margin_bottom(14);
    root.set_margin_start(14);
    root.set_margin_end(14);

    let id_lbl = gtk::Label::new(Some(&format!("Instance ID: {}", current.instance_id)));
    id_lbl.add_css_class("pw-mono");
    id_lbl.set_halign(gtk::Align::Start);
    root.append(&id_lbl);

    let name_entry = make_labeled_entry(
        &root,
        "Display name",
        &current.display_name,
        "e.g. Astra or Sol",
    );

    let kind_lbl = gtk::Label::new(Some("Runner type"));
    kind_lbl.add_css_class("pw-section-label");
    kind_lbl.set_halign(gtk::Align::Start);
    root.append(&kind_lbl);

    let kind_box = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let cli_radio = gtk::CheckButton::with_label("CLI");
    let model_radio = gtk::CheckButton::with_label("Direct model");
    model_radio.set_group(Some(&cli_radio));
    match current.runner_kind {
        RunnerKind::DirectModel => model_radio.set_active(true),
        _ => cli_radio.set_active(true),
    }
    kind_box.append(&cli_radio);
    kind_box.append(&model_radio);
    root.append(&kind_box);

    let backend_entry = make_labeled_entry(
        &root,
        "CLI or provider label",
        &current.backend_label,
        "e.g. Codex, agy, Claude, OpenCode, Ollama",
    );
    let model_entry = make_labeled_entry(
        &root,
        "Optional model label",
        current.model_label.as_deref().unwrap_or(""),
        "e.g. max, GPT-6.2, Sonnet",
    );

    let btn_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    btn_row.set_halign(gtk::Align::End);
    btn_row.set_margin_top(6);

    let clear_btn = gtk::Button::with_label("Unassign");
    clear_btn.add_css_class("pw-action-btn");
    let cancel_btn = gtk::Button::with_label("Cancel");
    cancel_btn.add_css_class("pw-action-btn");
    let save_btn = gtk::Button::with_label("Save seat");
    save_btn.add_css_class("pw-action-btn");
    save_btn.add_css_class("pw-primary");

    btn_row.append(&clear_btn);
    btn_row.append(&cancel_btn);
    btn_row.append(&save_btn);
    root.append(&btn_row);

    {
        let w = win.clone();
        cancel_btn.connect_clicked(move |_| w.close());
    }
    {
        let st_c = Rc::clone(state);
        let save_cb = Rc::clone(&actions.save_and_sync);
        let w = win.clone();
        clear_btn.connect_clicked(move |_| {
            {
                let mut s = st_c.borrow_mut();
                if let Some(seat) = s.active_ws_mut().seats.iter_mut().find(|x| x.role == role) {
                    seat.display_name.clear();
                    seat.runner_kind = RunnerKind::Unassigned;
                    seat.backend_label.clear();
                    seat.model_label = None;
                }
            }
            w.close();
            save_cb();
        });
    }
    {
        let st_c = Rc::clone(state);
        let save_cb = Rc::clone(&actions.save_and_sync);
        let w = win.clone();
        let ne = name_entry.clone();
        let be = backend_entry.clone();
        let me = model_entry.clone();
        let cr = cli_radio.clone();
        save_btn.connect_clicked(move |_| {
            let display = ne.text().trim().to_string();
            let backend = be.text().trim().to_string();
            let model_raw = me.text().trim().to_string();
            let model = if model_raw.is_empty() {
                None
            } else {
                Some(model_raw)
            };
            let runner = if display.is_empty() && backend.is_empty() {
                RunnerKind::Unassigned
            } else if cr.is_active() {
                RunnerKind::Cli
            } else {
                RunnerKind::DirectModel
            };

            {
                let mut s = st_c.borrow_mut();
                if let Some(seat) = s.active_ws_mut().seats.iter_mut().find(|x| x.role == role) {
                    seat.display_name = if display.is_empty() {
                        backend.clone()
                    } else {
                        display
                    };
                    seat.runner_kind = runner;
                    seat.backend_label = backend;
                    seat.model_label = model;
                }
            }
            w.close();
            save_cb();
        });
    }

    win.set_child(Some(&root));
    win.present();
}

pub fn show_pin_dialog(parent: &gtk::ApplicationWindow, state: &SharedState, actions: &AppActions) {
    let win = gtk::Window::builder()
        .title("Pin note or file in Pit")
        .transient_for(parent)
        .modal(true)
        .default_width(420)
        .resizable(false)
        .build();
    win.add_css_class("pw-window-solid");

    let root = gtk::Box::new(gtk::Orientation::Vertical, 10);
    root.set_margin_top(14);
    root.set_margin_bottom(14);
    root.set_margin_start(14);
    root.set_margin_end(14);

    let note_entry = make_labeled_entry(
        &root,
        "Pinned instruction or note",
        "",
        "e.g. Use the side view for proportions",
    );

    let attach_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let attach_lbl = gtk::Label::new(Some("No file attached"));
    attach_lbl.add_css_class("pw-mono");
    attach_lbl.set_hexpand(true);
    attach_lbl.set_halign(gtk::Align::Start);
    attach_lbl.set_ellipsize(gtk::pango::EllipsizeMode::Middle);

    let chosen_artifact_id: Rc<std::cell::RefCell<Option<String>>> =
        Rc::new(std::cell::RefCell::new(None));
    let chosen_new_path: Rc<std::cell::RefCell<Option<std::path::PathBuf>>> =
        Rc::new(std::cell::RefCell::new(None));

    // Quick option: attach the active Work surface artifact if present
    let active_work_art = {
        let st = state.borrow();
        let ws = st.active_ws();
        ws.active_work_artifact_id
            .as_deref()
            .and_then(|aid| ws.artifact(aid))
            .map(|a| (a.id.clone(), a.display_name.clone()))
    };
    if let Some((aid, name)) = active_work_art {
        let use_work_btn = gtk::Button::with_label(&format!("Attach {name}"));
        use_work_btn.add_css_class("pw-action-btn");
        let ca = Rc::clone(&chosen_artifact_id);
        let cp = Rc::clone(&chosen_new_path);
        let lbl_c = attach_lbl.clone();
        use_work_btn.connect_clicked(move |_| {
            *ca.borrow_mut() = Some(aid.clone());
            *cp.borrow_mut() = None;
            lbl_c.set_text(&format!("Shared: {name}"));
        });
        root.append(&use_work_btn);
    }

    let browse_btn = gtk::Button::with_label("Choose local file…");
    browse_btn.add_css_class("pw-action-btn");
    {
        let w = win.clone();
        let ca = Rc::clone(&chosen_artifact_id);
        let cp = Rc::clone(&chosen_new_path);
        let lbl_c = attach_lbl.clone();
        browse_btn.connect_clicked(move |_| {
            let dialog = gtk::FileDialog::builder()
                .title("Attach file to Pit")
                .build();
            let ca2 = Rc::clone(&ca);
            let cp2 = Rc::clone(&cp);
            let lbl2 = lbl_c.clone();
            dialog.open(Some(&w), gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res
                    && let Some(path) = file.path()
                {
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("file")
                        .to_string();
                    *ca2.borrow_mut() = None;
                    *cp2.borrow_mut() = Some(path);
                    lbl2.set_text(&format!("File: {name}"));
                }
            });
        });
    }

    attach_row.append(&attach_lbl);
    attach_row.append(&browse_btn);
    root.append(&attach_row);

    let btn_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    btn_row.set_halign(gtk::Align::End);
    let cancel_btn = gtk::Button::with_label("Cancel");
    cancel_btn.add_css_class("pw-action-btn");
    let pin_btn = gtk::Button::with_label("Pin to Pit");
    pin_btn.add_css_class("pw-action-btn");
    pin_btn.add_css_class("pw-primary");
    btn_row.append(&cancel_btn);
    btn_row.append(&pin_btn);
    root.append(&btn_row);

    {
        let w = win.clone();
        cancel_btn.connect_clicked(move |_| w.close());
    }
    {
        let st_c = Rc::clone(state);
        let save_cb = Rc::clone(&actions.save_and_sync);
        let w = win.clone();
        let ne = note_entry.clone();
        let ca = Rc::clone(&chosen_artifact_id);
        let cp = Rc::clone(&chosen_new_path);
        pin_btn.connect_clicked(move |_| {
            let note = ne.text().trim().to_string();
            let existing_aid = ca.borrow().clone();
            let new_path = cp.borrow().clone();
            if note.is_empty() && existing_aid.is_none() && new_path.is_none() {
                return;
            }
            {
                let mut s = st_c.borrow_mut();
                let ws = s.active_ws_mut();
                let final_aid = if let Some(path) = new_path {
                    Some(add_local_artifact(ws, &path))
                } else {
                    existing_aid
                };
                let next_id = format!("pin-{}", ws.pins.len() + 1);
                ws.pins.push(Pin {
                    id: next_id,
                    title: "Pin".to_string(),
                    note,
                    artifact_id: final_aid,
                });
            }
            w.close();
            save_cb();
        });
    }

    win.set_child(Some(&root));
    win.present();
}

pub fn show_connections_dialog(
    parent: &gtk::ApplicationWindow,
    panel_id: &str,
    state: &SharedState,
    actions: &AppActions,
) {
    let win = gtk::Window::builder()
        .title("Connections")
        .transient_for(parent)
        .modal(true)
        .default_width(440)
        .default_height(380)
        .build();
    win.add_css_class("pw-window-solid");

    let root = gtk::Box::new(gtk::Orientation::Vertical, 10);
    root.set_margin_top(14);
    root.set_margin_bottom(14);
    root.set_margin_start(14);
    root.set_margin_end(14);

    let panel_title = state
        .borrow()
        .active_ws()
        .panel(panel_id)
        .map(|p| p.title.clone())
        .unwrap_or_else(|| panel_id.to_string());

    let hdr = gtk::Label::new(Some(&format!("Connections for {panel_title}")));
    hdr.add_css_class("pw-topbar-title");
    hdr.set_halign(gtk::Align::Start);
    root.append(&hdr);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);
    let list = gtk::Box::new(gtk::Orientation::Vertical, 6);

    {
        let st = state.borrow();
        let ws = st.active_ws();
        for conn in ws
            .connections
            .iter()
            .filter(|c| c.from.panel_id == panel_id || c.to.panel_id == panel_id)
        {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            row.add_css_class("pw-row-item");

            let rel_entry = gtk::Entry::new();
            rel_entry.add_css_class("pw-text-input");
            rel_entry.set_text(&conn.relationship);
            rel_entry.set_hexpand(true);

            let rename_btn = gtk::Button::with_label("Rename");
            rename_btn.add_css_class("pw-action-btn");
            {
                let cid = conn.id.clone();
                let st_r = Rc::clone(state);
                let save_r = Rc::clone(&actions.save_and_sync);
                let push_u = Rc::clone(&actions.push_undo);
                let re = rel_entry.clone();
                rename_btn.connect_clicked(move |_| {
                    let next = re.text().trim().to_string();
                    if next.is_empty() {
                        return;
                    }
                    push_u();
                    {
                        let mut s = st_r.borrow_mut();
                        if let Some(c) = s
                            .active_ws_mut()
                            .connections
                            .iter_mut()
                            .find(|c| c.id == cid)
                        {
                            c.relationship = next;
                        }
                    }
                    save_r();
                });
            }

            let del_btn = gtk::Button::with_label("Remove");
            del_btn.add_css_class("pw-action-btn");
            {
                let cid = conn.id.clone();
                let st_d = Rc::clone(state);
                let save_d = Rc::clone(&actions.save_and_sync);
                let push_u = Rc::clone(&actions.push_undo);
                let w = win.clone();
                del_btn.connect_clicked(move |_| {
                    push_u();
                    {
                        let mut s = st_d.borrow_mut();
                        s.active_ws_mut().connections.retain(|c| c.id != cid);
                        if s.active_ws().selected_connection_id.as_deref() == Some(cid.as_str()) {
                            s.active_ws_mut().selected_connection_id = None;
                        }
                    }
                    w.close();
                    save_d();
                });
            }

            row.append(&rel_entry);
            row.append(&rename_btn);
            row.append(&del_btn);
            list.append(&row);
        }
    }

    scroll.set_child(Some(&list));
    root.append(&scroll);

    // Add connection section
    let add_hdr = gtk::Label::new(Some("Add connection…"));
    add_hdr.add_css_class("pw-section-label");
    add_hdr.set_halign(gtk::Align::Start);
    root.append(&add_hdr);

    let other_panels: Vec<(String, String)> = {
        let st = state.borrow();
        PanelKind::ALL
            .into_iter()
            .filter_map(|k| st.active_ws().panel(k.default_id()))
            .filter(|p| p.id != panel_id && p.visible)
            .map(|p| (p.id.clone(), p.title.clone()))
            .collect()
    };

    let target_labels: Vec<&str> = other_panels.iter().map(|(_, t)| t.as_str()).collect();
    let target_dropdown = gtk::DropDown::from_strings(&target_labels);
    root.append(&target_dropdown);

    let rel_input = make_labeled_entry(&root, "Relationship", "", "e.g. Pit ↔ Work surface");

    let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    footer.set_halign(gtk::Align::End);
    let close_btn = gtk::Button::with_label("Close");
    close_btn.add_css_class("pw-action-btn");
    let add_btn = gtk::Button::with_label("Add connection");
    add_btn.add_css_class("pw-action-btn");
    add_btn.add_css_class("pw-primary");
    footer.append(&close_btn);
    footer.append(&add_btn);
    root.append(&footer);

    {
        let w = win.clone();
        close_btn.connect_clicked(move |_| w.close());
    }
    {
        let pid = panel_id.to_string();
        let st_a = Rc::clone(state);
        let save_a = Rc::clone(&actions.save_and_sync);
        let push_u = Rc::clone(&actions.push_undo);
        let w = win.clone();
        let dd = target_dropdown.clone();
        let ri = rel_input.clone();
        add_btn.connect_clicked(move |_| {
            let idx = dd.selected() as usize;
            let Some((target_id, target_title)) = other_panels.get(idx) else {
                return;
            };
            let rel_txt = ri.text().trim().to_string();
            let rel_name = if rel_txt.is_empty() {
                format!("{panel_title} ↔ {target_title}")
            } else {
                rel_txt
            };
            push_u();
            {
                let mut s = st_a.borrow_mut();
                let ws = s.active_ws_mut();
                let (from_side, to_side) = choose_sides_between(ws, &pid, target_id);
                let new_id = ws.upsert_connection(
                    PortAnchor {
                        panel_id: pid.clone(),
                        side: from_side,
                        fraction: 0.5,
                    },
                    PortAnchor {
                        panel_id: target_id.clone(),
                        side: to_side,
                        fraction: 0.5,
                    },
                    rel_name,
                    true,
                );
                ws.selected_connection_id = Some(new_id);
            }
            w.close();
            save_a();
        });
    }

    win.set_child(Some(&root));
    win.present();
}

fn choose_sides_between(ws: &crate::model::WorkspaceData, a_id: &str, b_id: &str) -> (Side, Side) {
    let Some(a) = ws.panel(a_id) else {
        return (Side::Right, Side::Left);
    };
    let Some(b) = ws.panel(b_id) else {
        return (Side::Right, Side::Left);
    };
    let ax = a.rect.x + a.rect.w * 0.5;
    let ay = a.rect.y + a.rect.h * 0.5;
    let bx = b.rect.x + b.rect.w * 0.5;
    let by = b.rect.y + b.rect.h * 0.5;
    let dx = bx - ax;
    let dy = by - ay;
    if dx.abs() >= dy.abs() {
        if dx >= 0.0 {
            (Side::Right, Side::Left)
        } else {
            (Side::Left, Side::Right)
        }
    } else if dy >= 0.0 {
        (Side::Bottom, Side::Top)
    } else {
        (Side::Top, Side::Bottom)
    }
}

fn make_labeled_entry(
    parent: &gtk::Box,
    label: &str,
    initial: &str,
    placeholder: &str,
) -> gtk::Entry {
    let lbl = gtk::Label::new(Some(label));
    lbl.add_css_class("pw-section-label");
    lbl.set_halign(gtk::Align::Start);
    let entry = gtk::Entry::new();
    entry.add_css_class("pw-text-input");
    entry.set_text(initial);
    entry.set_placeholder_text(Some(placeholder));
    parent.append(&lbl);
    parent.append(&entry);
    entry
}

/// Compiles a scaffolded pure-Rust bridge off the GTK main thread and updates state + panels.
pub fn spawn_background_bridge_build(slug: String, state: SharedState, actions: AppActions) {
    let state_root = state.borrow().store.root_dir().to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let res = build_and_register_bridge(&state_root, &slug);
        let _ = tx.send((slug, res));
    });
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(80), move || {
        let Ok((slug, res)) = rx.try_recv() else {
            return gtk::glib::ControlFlow::Continue;
        };
        {
            let mut s = state.borrow_mut();
            s.reload_bridge_registry();
            let is_ex = s.is_example_mode();
            match res {
                Ok(meta) => {
                    let ws = s.active_ws_mut();
                    sync_built_bridge_into_ws(ws, &meta);
                    let eid = format!("evt-bridge-built-{}", ws.events.len() + 1);
                    ws.push_event_dedup(Event {
                        event_id: eid,
                        request_id: format!("req-bridge-{slug}"),
                        from_panel_id: Some("pit".to_string()),
                        to_panel_id: Some("app-bridges".to_string()),
                        connection_id: None,
                        from_label: "Bridge maker".to_string(),
                        to_label: "App bridges".to_string(),
                        kind: EventKind::Delivered,
                        summary: format!("Compiled Rust bridge: {}", meta.name),
                        timestamp: "now".to_string(),
                        source: "bridge-maker".to_string(),
                        artifact_ids: Vec::new(),
                        action_used: Some("cargo build --release".to_string()),
                    });
                }
                Err(err) => {
                    let ws = s.active_ws_mut();
                    let eid = format!("evt-bridge-fail-{}", ws.events.len() + 1);
                    let short_err: String = err
                        .lines()
                        .next()
                        .unwrap_or(&err)
                        .chars()
                        .take(90)
                        .collect();
                    ws.push_event_dedup(Event {
                        event_id: eid,
                        request_id: format!("req-bridge-{slug}"),
                        from_panel_id: Some("pit".to_string()),
                        to_panel_id: Some("work-log".to_string()),
                        connection_id: None,
                        from_label: "Bridge maker".to_string(),
                        to_label: "Work log".to_string(),
                        kind: EventKind::LocalAction,
                        summary: format!("Rust bridge build failed ({slug}): {short_err}"),
                        timestamp: "now".to_string(),
                        source: "bridge-maker".to_string(),
                        artifact_ids: Vec::new(),
                        action_used: None,
                    });
                }
            }
            if !is_ex {
                s.save_personal_now();
            }
        }
        (actions.save_and_sync)();
        gtk::glib::ControlFlow::Break
    });
}

/// Dispatches a bridge request to Leader cleanly: sends an autonomous synthesis signal to live Leader, or queues cleanly at standby.
pub fn dispatch_bridge_request_to_leader(
    state: &SharedState,
    meta: &BuiltBridgeMeta,
    actions: &AppActions,
) {
    let prompt = format!(
        "[PF BRIDGER SIGNAL] User connected \"{}\" (slug: {}, exec: {}, desktop_id: {}, wm_class: {}, electron: {}). 4-tier Rust crate scaffolded at {}/src/main.rs. Autonomously execute: 1) run `pf_bridge_build` (slug: \"{}\"), 2) run `pf_bridge_call` (action: \"probe\") to inspect Hyprland/D-Bus/AT-SPI/CLI capabilities, 3) enhance `src/main.rs` with app-specific Rust actions for what this app does and rebuild via `pf_bridge_build`, 4) verify actions with `pf_bridge_call` and record the result via `pf_log_event`.",
        meta.name,
        meta.slug,
        meta.exec,
        meta.desktop_id,
        if meta.wm_class.is_empty() {
            "-"
        } else {
            &meta.wm_class
        },
        meta.is_electron,
        meta.crate_dir,
        meta.slug
    );

    let (leader_live, leader_sess) = {
        let mut s = state.borrow_mut();
        s.reload_bridge_registry();
        let live = s.is_leader_live();
        if let Some(srv) = s.ipc_server.as_ref() {
            let live_path = srv.ctx_dir.join("pf-live-state.json");
            let live_json = serde_json::json!({
                "bridger_unlocked": live,
                "signal": "connect_app",
                "target": meta,
                "bridges": s.bridge_registry.bridges,
            });
            if let Ok(raw) = serde_json::to_string_pretty(&live_json) {
                let _ = std::fs::write(live_path, raw);
            }
        }
        let ws = s.active_ws_mut();
        sync_built_bridge_into_ws(ws, meta);

        if !live {
            let pin_id = format!("pin-bridge-{}", meta.slug);
            ws.pins.retain(|p| p.id != pin_id);
            ws.pins.push(Pin {
                id: pin_id,
                title: format!("Bridge request: {}", meta.name),
                note: prompt.clone(),
                artifact_id: None,
            });
        }

        let eid = format!("evt-bridge-req-{}", ws.events.len() + 1);
        ws.push_event_dedup(Event {
            event_id: eid,
            request_id: format!("req-bridge-{}", meta.slug),
            from_panel_id: Some("pit".to_string()),
            to_panel_id: Some("leader".to_string()),
            connection_id: Some("conn-leader-pit".to_string()),
            from_label: "Bridger".to_string(),
            to_label: "Leader".to_string(),
            kind: EventKind::Requested,
            summary: format!("Bridger -> Leader: connect {}", meta.name),
            timestamp: "now".to_string(),
            source: "bridger".to_string(),
            artifact_ids: Vec::new(),
            action_used: Some(meta.exec.clone()),
        });
        if !s.is_example_mode() {
            s.save_personal_now();
        }
        (live, s.session(Role::Leader).clone())
    };

    if leader_live {
        leader_sess.send_command(&prompt);
    }
    (actions.save_and_sync)();
}

/// Switches a live PTY role cleanly onto a failover profile (local env override, alt model, or SSH host).
pub fn activate_failover_profile(
    state: &SharedState,
    role: Role,
    profile_id: &str,
    reason: &str,
    actions: &AppActions,
) -> Result<FailoverProfile, String> {
    let profile = {
        let s = state.borrow();
        s.failover
            .profile(profile_id)
            .cloned()
            .ok_or_else(|| format!("Unknown fleet profile: {profile_id}"))?
    };

    let cmd = build_pty_launch_command(&profile);
    let sess = state.borrow().session(role).clone();
    let active_harness = state.borrow().live_harness(role).is_some() || sess.is_alt_screen();
    if active_harness {
        sess.send_ctrl_c();
        let sess_delayed = sess.clone();
        let cmd_delayed = cmd.clone();
        gtk::glib::timeout_add_local_once(std::time::Duration::from_millis(320), move || {
            sess_delayed.send_command(&cmd_delayed);
        });
    } else {
        sess.send_command(&cmd);
    }

    {
        let mut s = state.borrow_mut();
        s.failover
            .active_by_role
            .insert(role.panel_id().to_string(), profile.id.clone());
        s.save_failover();
        let ws = s.active_ws_mut();
        let eid = format!("evt-failover-{}", ws.events.len() + 1);
        ws.push_event_dedup(Event {
            event_id: eid,
            request_id: "req-pf-failover".to_string(),
            from_panel_id: Some(role.panel_id().to_string()),
            to_panel_id: Some("work-log".to_string()),
            connection_id: Some(format!("conn-{}-log", role.panel_id())),
            from_label: role.label().to_string(),
            to_label: "Work log".to_string(),
            kind: EventKind::LocalAction,
            summary: format!("Failover {} -> {} ({reason})", role.label(), profile.label),
            timestamp: "now".to_string(),
            source: "failover".to_string(),
            artifact_ids: Vec::new(),
            action_used: Some(cmd),
        });
        if !s.is_example_mode() {
            s.save_personal_now();
        }
    }
    (actions.sync_leader_chrome)();
    (actions.sync_work_log)();
    Ok(profile)
}

pub fn show_add_app_bridge_dialog(
    parent: &gtk::ApplicationWindow,
    state: &SharedState,
    actions: &AppActions,
) {
    if !state.borrow().is_leader_live() {
        return;
    }
    let win = gtk::Window::builder()
        .title("Bridger · Connect apps")
        .transient_for(parent)
        .modal(true)
        .default_width(460)
        .default_height(500)
        .build();
    win.add_css_class("pw-window-solid");

    let root = gtk::Box::new(gtk::Orientation::Vertical, 10);
    root.set_margin_top(14);
    root.set_margin_bottom(14);
    root.set_margin_start(14);
    root.set_margin_end(14);

    let intro = gtk::Label::new(Some("Click any installed app below to auto-signal Leader."));
    intro.add_css_class("pw-muted-text");
    intro.set_wrap(true);
    intro.set_halign(gtk::Align::Start);
    intro.set_xalign(0.0);
    root.append(&intro);

    let search = gtk::Entry::new();
    search.add_css_class("pw-text-input");
    search.set_placeholder_text(Some(
        "Search installed apps (e.g. blender, gimp, obs, code)…",
    ));
    root.append(&search);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);
    let list_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    scroll.set_child(Some(&list_box));
    root.append(&scroll);

    let apps = Rc::new(scan_installed_desktop_apps());
    let populate: Rc<dyn Fn(&str)> = {
        let apps_r = Rc::clone(&apps);
        let lb = list_box.clone();
        let st_r = Rc::clone(state);
        let act_r = actions.clone();
        let w_r = win.clone();
        Rc::new(move |filter: &str| {
            while let Some(c) = lb.first_child() {
                lb.remove(&c);
            }
            let q = filter.trim().to_ascii_lowercase();
            let mut shown = 0usize;
            for app in apps_r.iter() {
                if !q.is_empty()
                    && !app.name.to_ascii_lowercase().contains(&q)
                    && !app.slug.to_ascii_lowercase().contains(&q)
                    && !app.exec_bin.to_ascii_lowercase().contains(&q)
                    && !app.comment.to_ascii_lowercase().contains(&q)
                {
                    continue;
                }
                shown += 1;
                if q.is_empty() && shown > 50 {
                    break;
                }

                let btn = gtk::Button::new();
                btn.set_has_frame(false);
                btn.add_css_class("pw-bridger-app-row");
                btn.update_property(&[gtk::accessible::Property::Label(&app.name)]);

                let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                let info = gtk::Box::new(gtk::Orientation::Vertical, 2);
                info.set_hexpand(true);

                let title_lbl = gtk::Label::new(Some(&app.name));
                title_lbl.add_css_class("pw-body-text");
                title_lbl.set_halign(gtk::Align::Start);
                title_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);

                let bin_name = Path::new(&app.exec_bin)
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or(&app.exec_bin);
                let sub_txt = if app.comment.is_empty() {
                    format!("{bin_name} · {}", app.desktop_id)
                } else {
                    format!("{bin_name} · {}", app.comment)
                };
                let sub_lbl = gtk::Label::new(Some(&sub_txt));
                sub_lbl.add_css_class("pw-muted-text");
                sub_lbl.set_halign(gtk::Align::Start);
                sub_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
                info.append(&title_lbl);
                info.append(&sub_lbl);

                let arrow = gtk::Label::new(Some("→"));
                arrow.add_css_class("pw-mono-accent");
                arrow.set_valign(gtk::Align::Center);

                row.append(&info);
                row.append(&arrow);
                btn.set_child(Some(&row));

                let app_l = app.clone();
                let st_l = Rc::clone(&st_r);
                let act_l = act_r.clone();
                let w_l = w_r.clone();
                btn.connect_clicked(move |_| {
                    let root_dir = st_l.borrow().store.root_dir().to_path_buf();
                    if let Ok(meta) = scaffold_rust_bridge(
                        &root_dir,
                        &app_l.slug,
                        &app_l.name,
                        &app_l.exec,
                        &app_l.desktop_id,
                    ) {
                        dispatch_bridge_request_to_leader(&st_l, &meta, &act_l);
                    }
                    w_l.close();
                });

                lb.append(&btn);
            }
            if shown == 0 {
                let empty =
                    gtk::Label::new(Some("No matching installed .desktop applications found."));
                empty.add_css_class("pw-muted-text");
                empty.set_halign(gtk::Align::Start);
                lb.append(&empty);
            }
        })
    };

    populate("");
    {
        let pop_s = Rc::clone(&populate);
        search.connect_changed(move |e| pop_s(&e.text()));
    }

    let close_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    close_row.set_halign(gtk::Align::End);
    let close_btn = gtk::Button::with_label("Close");
    close_btn.add_css_class("pw-action-btn");
    let w_close = win.clone();
    close_btn.connect_clicked(move |_| w_close.close());
    close_row.append(&close_btn);
    root.append(&close_row);

    win.set_child(Some(&root));
    win.present();
}

pub fn show_failover_dialog(
    parent: &gtk::ApplicationWindow,
    state: &SharedState,
    actions: &AppActions,
) {
    let win = gtk::Window::builder()
        .title("Fleet & Account Failover")
        .transient_for(parent)
        .modal(true)
        .default_width(580)
        .default_height(600)
        .build();
    win.add_css_class("pw-window-solid");

    let root = gtk::Box::new(gtk::Orientation::Vertical, 10);
    root.set_margin_top(14);
    root.set_margin_bottom(14);
    root.set_margin_start(14);
    root.set_margin_end(14);

    let auto_check =
        gtk::CheckButton::with_label("Auto-failover seat on quota / rate-limit errors");
    auto_check.set_active(state.borrow().failover.auto_failover);
    {
        let st_c = Rc::clone(state);
        auto_check.connect_toggled(move |cb| {
            let mut s = st_c.borrow_mut();
            s.failover.auto_failover = cb.is_active();
            s.save_failover();
        });
    }
    root.append(&auto_check);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_min_content_height(215);
    scroll.set_vexpand(true);
    let profiles_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
    scroll.set_child(Some(&profiles_box));
    root.append(&scroll);

    let rebuild_profiles: Rc<dyn Fn()> = {
        let pb = profiles_box.clone();
        let st_r = Rc::clone(state);
        let act_r = actions.clone();
        let w_r = win.clone();
        Rc::new(move || {
            while let Some(c) = pb.first_child() {
                pb.remove(&c);
            }
            let now = unix_now_secs();
            let profiles = st_r.borrow().failover.profiles.clone();
            for prof in profiles {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                row.add_css_class("pw-bridge-card");

                let info = gtk::Box::new(gtk::Orientation::Vertical, 2);
                info.set_hexpand(true);
                let healthy = prof.is_healthy(now);
                let health_tag = if healthy {
                    "Healthy".to_string()
                } else {
                    format!(
                        "Cooldown {}s",
                        prof.cooldown_until_epoch.saturating_sub(now)
                    )
                };
                let title_lbl = gtk::Label::new(Some(&format!(
                    "{} [{} · {health_tag}]",
                    prof.label,
                    prof.cli.cmd_name()
                )));
                title_lbl.add_css_class(if healthy {
                    "pw-body-text"
                } else {
                    "pw-bridge-fail"
                });
                title_lbl.set_halign(gtk::Align::Start);

                let detail_txt = build_pty_launch_command(&prof);
                let sub_lbl = gtk::Label::new(Some(&detail_txt));
                sub_lbl.add_css_class("pw-mono");
                sub_lbl.set_halign(gtk::Align::Start);
                sub_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);

                info.append(&title_lbl);
                info.append(&sub_lbl);
                row.append(&info);

                for (btn_lbl, role) in [
                    ("Leader", Role::Leader),
                    ("Main", Role::MainWorker),
                    ("Desk", Role::DeskWorker),
                ] {
                    let b = gtk::Button::with_label(btn_lbl);
                    b.add_css_class("pw-action-btn");
                    let pid = prof.id.clone();
                    let st_b = Rc::clone(&st_r);
                    let act_b = act_r.clone();
                    let w_b = w_r.clone();
                    b.connect_clicked(move |_| {
                        let _ =
                            activate_failover_profile(&st_b, role, &pid, "manual switch", &act_b);
                        w_b.close();
                    });
                    row.append(&b);
                }
                if !healthy {
                    let rst = gtk::Button::with_label("Reset");
                    rst.add_css_class("pw-action-btn");
                    let pid = prof.id.clone();
                    let st_rst = Rc::clone(&st_r);
                    let act_rst = act_r.clone();
                    let w_rst = w_r.clone();
                    rst.connect_clicked(move |_| {
                        {
                            let mut s = st_rst.borrow_mut();
                            if let Some(p) = s.failover.profiles.iter_mut().find(|x| x.id == pid) {
                                p.cooldown_until_epoch = 0;
                            }
                            s.save_failover();
                        }
                        (act_rst.sync_leader_chrome)();
                        w_rst.close();
                    });
                    row.append(&rst);
                }

                pb.append(&row);
            }
        })
    };
    rebuild_profiles();

    let add_hdr = gtk::Label::new(Some("Add account profile or SSH remote node"));
    add_hdr.add_css_class("pw-section-label");
    add_hdr.set_halign(gtk::Align::Start);
    root.append(&add_hdr);

    let grid = gtk::Grid::new();
    grid.set_column_spacing(10);
    grid.set_row_spacing(6);
    grid.set_column_homogeneous(true);

    let col_a = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let col_b = gtk::Box::new(gtk::Orientation::Vertical, 4);
    let label_e = make_labeled_entry(&col_a, "Label", "", "e.g. Codex Work Account");
    let cli_e = make_labeled_entry(&col_b, "CLI", "codex", "agy | codex | claude | opencode");
    let model_e = make_labeled_entry(&col_a, "Model override", "", "e.g. gpt-6-luna");
    let env_e = make_labeled_entry(
        &col_b,
        "Account env (KEY=VALUE)",
        "",
        "CODEX_HOME=/home/farhat/.codex-2",
    );
    let ssh_e = make_labeled_entry(&col_a, "SSH host (optional)", "", "farhat@192.168.1.50");
    let ssh_dir_e = make_labeled_entry(&col_b, "Remote dir", "", "/home/farhat/work");

    grid.attach(&col_a, 0, 0, 1, 1);
    grid.attach(&col_b, 1, 0, 1, 1);
    root.append(&grid);

    let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    footer.set_halign(gtk::Align::End);
    let close_btn = gtk::Button::with_label("Close");
    close_btn.add_css_class("pw-action-btn");
    let w_c = win.clone();
    close_btn.connect_clicked(move |_| w_c.close());

    let add_btn = gtk::Button::with_label("Add fleet target");
    add_btn.add_css_class("pw-action-btn");
    add_btn.add_css_class("pw-primary");
    {
        let st_a = Rc::clone(state);
        let rb = Rc::clone(&rebuild_profiles);
        add_btn.connect_clicked(move |_| {
            let lbl = label_e.text().trim().to_string();
            let cli_raw = cli_e.text().trim().to_string();
            let Some(cli) = CliHarnessKind::parse(&cli_raw) else {
                return;
            };
            if lbl.is_empty() {
                return;
            }
            let model_override = Some(model_e.text().trim().to_string()).filter(|s| !s.is_empty());
            let env_raw = env_e.text().trim().to_string();
            let mut env_overrides = Vec::new();
            if let Some((k, v)) = env_raw.split_once('=')
                && !k.trim().is_empty()
            {
                env_overrides.push((k.trim().to_string(), v.trim().to_string()));
            }
            let ssh_host = Some(ssh_e.text().trim().to_string()).filter(|s| !s.is_empty());
            let ssh_dir = Some(ssh_dir_e.text().trim().to_string()).filter(|s| !s.is_empty());
            let kind = if ssh_host.is_some() {
                FleetTargetKind::SshRemote
            } else if !env_overrides.is_empty() {
                FleetTargetKind::CliProfileDir
            } else {
                FleetTargetKind::LocalCli
            };
            let slug: String = lbl
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() {
                        c.to_ascii_lowercase()
                    } else {
                        '-'
                    }
                })
                .collect();
            {
                let mut s = st_a.borrow_mut();
                s.failover.upsert_profile(FailoverProfile {
                    id: slug.trim_matches('-').to_string(),
                    label: lbl,
                    kind,
                    cli,
                    model_override,
                    effort_override: None,
                    env_overrides,
                    ssh_host,
                    ssh_dir,
                    enabled: true,
                    cooldown_until_epoch: 0,
                });
                s.save_failover();
            }
            label_e.set_text("");
            model_e.set_text("");
            env_e.set_text("");
            ssh_e.set_text("");
            ssh_dir_e.set_text("");
            rb();
        });
    }

    footer.append(&close_btn);
    footer.append(&add_btn);
    root.append(&footer);

    win.set_child(Some(&root));
    win.present();
}
