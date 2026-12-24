use std::path::Path;
use std::rc::Rc;

use gtk::gdk;
use gtk::gio;
use gtk::prelude::*;

use crate::app_stage::{
    EmbeddedAppTab, TabOwner, build_embedded_launch_spec, icon_file_path, resolve_favorite_apps,
    spawn_embedded_app,
};
use crate::bridge_maker::{BridgeBuildState, invoke_bridge_action};
use crate::cdp::{
    BOSS_PRESETS, discover_embedded_cdp_port, reload_target, select_boss_page_target,
};
use crate::files::{add_local_artifact, local_hhmm_now};
use crate::model::{
    Artifact, BridgeStatus, Event, EventKind, LeaderRule, LeaderTabKind, PanelKind, Role, Seat,
    WorkspaceData,
};
use crate::ui::actions::{AppActions, ViewMode};
use crate::ui::dialogs::spawn_background_bridge_build;
use crate::ui::preview::ArtifactPreviewWidget;
use crate::ui::state::{SharedState, SignalTone};
use crate::ui::terminal_view::TerminalView;
use crate::wayland_embed::EmbedCommand;

pub fn build_panel_body(
    panel_id: &str,
    kind: PanelKind,
    mode: ViewMode,
    state: &SharedState,
    actions: &AppActions,
    scroll_positions: &Rc<std::cell::RefCell<std::collections::HashMap<String, f64>>>,
) -> gtk::Widget {
    let st = state.borrow();
    let ws = st.active_ws();
    let is_detached = st.detached_panels.get(panel_id).copied().unwrap_or(false);

    if is_detached && mode == ViewMode::Compact {
        let box_v = gtk::Box::new(gtk::Orientation::Vertical, 8);
        box_v.set_valign(gtk::Align::Center);
        box_v.set_vexpand(true);

        let seat_hint = match kind {
            PanelKind::Leader => ws.seat_for_role(Role::Leader),
            PanelKind::MainWorker => ws.seat_for_role(Role::MainWorker),
            PanelKind::DeskWorker => ws.seat_for_role(Role::DeskWorker),
            _ => None,
        };
        if let Some(seat) = seat_hint
            && seat.is_assigned()
        {
            let name = gtk::Label::new(Some(&seat.display_name));
            name.add_css_class("pw-hero-name");
            name.set_halign(gtk::Align::Start);
            box_v.append(&name);
        }

        let info = gtk::Label::new(Some("Detached in its own window."));
        info.add_css_class("pw-muted-text");
        info.set_wrap(true);
        info.set_halign(gtk::Align::Start);
        box_v.append(&info);

        let btns = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let show_btn = gtk::Button::with_label("Show window");
        show_btn.add_css_class("pw-action-btn");
        let pid_show = panel_id.to_string();
        let popout_cb = Rc::clone(&actions.popout_panel);
        show_btn.connect_clicked(move |_| popout_cb(pid_show.clone()));

        let ret_btn = gtk::Button::with_label("Return here");
        ret_btn.add_css_class("pw-action-btn");
        ret_btn.add_css_class("pw-primary");
        let pid_ret = panel_id.to_string();
        let ret_cb = Rc::clone(&actions.return_panel);
        ret_btn.connect_clicked(move |_| ret_cb(pid_ret.clone()));

        btns.append(&show_btn);
        btns.append(&ret_btn);
        box_v.append(&btns);
        return box_v.upcast();
    }

    if kind == PanelKind::AppStage && !(is_detached && mode == ViewMode::Compact) {
        drop(st);
        return build_app_stage_body(mode, state, actions);
    }

    if kind == PanelKind::MainWorker
        && !st.is_example_mode()
        && !(is_detached && mode == ViewMode::Compact)
    {
        drop(st);
        return build_workers_board_body(mode, state, actions);
    }

    if kind == PanelKind::Leader
        && !st.is_example_mode()
        && !(is_detached && mode == ViewMode::Compact)
    {
        drop(st);
        return build_leader_card_body(mode, state, actions);
    }

    if kind == PanelKind::Connectors {
        drop(st);
        return build_connectors_body(mode, state, actions);
    }

    match kind {
        PanelKind::Leader => build_agent_terminal_body(Role::Leader, ws, mode, state, actions),
        PanelKind::DeskWorker => {
            if st.is_example_mode() {
                build_desk_worker_example_body(ws, mode, actions)
            } else {
                let box_v = gtk::Box::new(gtk::Orientation::Vertical, 6);
                box_v.add_css_class("pw-panel-body");
                box_v.set_valign(gtk::Align::Center);
                box_v.set_vexpand(true);
                let msg = gtk::Label::new(Some("Merged into the unified Workers board."));
                msg.add_css_class("pw-muted-text");
                msg.set_wrap(true);
                msg.set_justify(gtk::Justification::Center);
                box_v.append(&msg);
                box_v.upcast()
            }
        }
        PanelKind::SkillsTools => build_skills_body(ws, mode, state, actions),
        PanelKind::Pit => {
            if st.is_example_mode() {
                build_pit_body(ws, mode, state, actions)
            } else {
                build_bridge_maker_body(ws, mode, state, actions)
            }
        }
        PanelKind::WorkSurface => build_work_surface_body(ws, mode, state, actions),
        PanelKind::AppBridges => build_bridges_body(ws, mode, state, actions),
        PanelKind::MainWorker => {
            if st.is_example_mode() {
                build_main_worker_example_body(ws, mode, state, actions)
            } else {
                unreachable!("handled above after releasing RefCell borrow")
            }
        }
        PanelKind::WorkLog => build_work_log_body(ws, mode, state, actions, scroll_positions),
        PanelKind::AppStage => unreachable!("handled above after releasing RefCell borrow"),
        PanelKind::Connectors => unreachable!("handled above after releasing RefCell borrow"),
    }
}

fn make_seat_header_row(seat: &Seat) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let name_lbl = gtk::Label::new(Some(&seat.display_name));
    name_lbl.add_css_class("pw-hero-name");
    name_lbl.set_halign(gtk::Align::Start);
    name_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);

    let backend_text = match &seat.model_label {
        Some(m) if !m.trim().is_empty() => format!("{} · {}", seat.backend_label, m),
        _ => seat.backend_label.clone(),
    };
    let backend_lbl = gtk::Label::new(Some(&backend_text));
    backend_lbl.add_css_class("pw-mono");
    backend_lbl.set_valign(gtk::Align::Baseline);
    backend_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);

    row.append(&name_lbl);
    row.append(&backend_lbl);
    row
}

fn make_footer_bar(left: Option<gtk::Widget>, right: Option<gtk::Widget>) -> gtk::Box {
    let footer = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    footer.add_css_class("pw-panel-footer");
    if let Some(l) = left {
        footer.append(&l);
    }
    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    footer.append(&spacer);
    if let Some(r) = right {
        footer.append(&r);
    }
    footer
}

fn make_link_button(label: &str) -> gtk::Button {
    let btn = gtk::Button::with_label(label);
    btn.add_css_class("pw-link-btn");
    btn
}

fn make_artifact_row_button(artifact: &Artifact) -> gtk::Button {
    let btn = gtk::Button::new();
    btn.add_css_class("pw-link-btn");
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let icon = gtk::Label::new(Some("□"));
    icon.add_css_class("pw-mono");
    let name = gtk::Label::new(Some(&artifact.display_name));
    name.add_css_class("pw-mono");
    name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    name.set_halign(gtk::Align::Start);
    row.append(&icon);
    row.append(&name);
    btn.set_child(Some(&row));
    btn
}

fn make_term_chip(label: &str) -> gtk::Button {
    make_role_chip(label, label)
}

fn make_role_chip(visible: &str, a11y_label: &str) -> gtk::Button {
    let lbl = gtk::Label::new(Some(visible));
    let btn = gtk::Button::new();
    btn.set_child(Some(&lbl));
    btn.add_css_class("pw-term-chip");
    btn.set_has_frame(false);
    btn.update_property(&[gtk::accessible::Property::Label(a11y_label)]);
    btn
}

fn build_agent_terminal_body(
    role: Role,
    ws: &WorkspaceData,
    mode: ViewMode,
    state: &SharedState,
    actions: &AppActions,
) -> gtk::Widget {
    let is_example = state.borrow().is_example_mode();
    let seat = ws.seat_for_role(role);
    let assigned = seat.is_some_and(Seat::is_assigned);
    let panel_id = role.panel_id();
    let role_label = role.label();

    if is_example {
        let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
        outer.set_vexpand(true);
        let body = gtk::Box::new(gtk::Orientation::Vertical, 6);
        body.add_css_class("pw-panel-body");
        body.set_vexpand(true);
        if let Some(s) = seat
            && assigned
        {
            body.append(&make_seat_header_row(s));
            let status_lbl = gtk::Label::new(Some("Passed two references to the main worker."));
            status_lbl.add_css_class("pw-muted-text");
            status_lbl.set_wrap(true);
            status_lbl.set_halign(gtk::Align::Start);
            status_lbl.set_xalign(0.0);
            body.append(&status_lbl);
        }
        outer.append(&body);
        if mode == ViewMode::Compact {
            let rules_btn = make_link_button(&format!("Rules ({})", ws.rules.len()));
            let focus_rules = Rc::clone(&actions.focus_panel);
            rules_btn.connect_clicked(move |_| focus_rules(panel_id.to_string()));
            let right_btn = make_link_button("View handoff ↗");
            let focus_h = Rc::clone(&actions.focus_panel);
            right_btn.connect_clicked(move |_| focus_h(panel_id.to_string()));
            outer.append(&make_footer_bar(
                Some(rules_btn.upcast()),
                Some(right_btn.upcast()),
            ));
        }
        return outer.upcast();
    }

    let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    outer.set_vexpand(true);

    let is_compact = mode == ViewMode::Compact;
    let body = gtk::Box::new(gtk::Orientation::Vertical, if is_compact { 4 } else { 6 });
    body.add_css_class("pw-panel-body");
    if is_compact {
        body.add_css_class("pw-panel-body-compact");
    }
    body.set_vexpand(true);

    // Flat borderless container (card perimeter itself carries status glow!)
    let layer_frame = gtk::Box::new(gtk::Orientation::Vertical, if is_compact { 4 } else { 6 });
    layer_frame.add_css_class("pw-leader-layer");
    layer_frame.set_vexpand(true);

    let narrow_compact = is_compact && role == Role::DeskWorker;

    let (is_live, auto_greet, session) = {
        let s = state.borrow();
        (
            s.live_harness(role).is_some(),
            s.auto_greet,
            s.session(role).clone(),
        )
    };

    // Show quick-launch CLI chips cleanly when shell is idle or in Full focus view.
    // Once a harness is live in Compact mode, chips tuck cleanly into the card menu
    // so the terminal breathes without chrome noise.
    if !is_live || !is_compact {
        let chips_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        let harnesses: &[&str] = if mode == ViewMode::Full {
            &["agy", "codex", "claude", "opencode"]
        } else {
            &["agy", "codex", "claude"]
        };
        for &cli in harnesses {
            let chip = make_role_chip(cli, &format!("{role_label} {cli}"));
            if is_compact {
                chip.add_css_class("pw-term-chip-compact");
            }
            let sess_c = session.clone();
            let st_c = Rc::clone(state);
            let cli_s = cli.to_string();
            let sync_log = Rc::clone(&actions.sync_work_log);
            let pid_s = panel_id.to_string();
            let rlbl = role_label.to_string();
            chip.connect_clicked(move |_| {
                sess_c.send_command(&cli_s);
                {
                    let mut s = st_c.borrow_mut();
                    s.emit_beam(&pid_s, "work-log", SignalTone::Info);
                    let eid = format!("evt-{pid_s}-launch-{}", s.active_ws().events.len() + 1);
                    s.active_ws_mut().push_event_dedup(Event {
                        event_id: eid,
                        request_id: format!("req-{pid_s}-pty"),
                        from_panel_id: Some(pid_s.clone()),
                        to_panel_id: Some("work-log".to_string()),
                        connection_id: Some(format!("conn-{pid_s}-log")),
                        from_label: rlbl.clone(),
                        to_label: "Work log".to_string(),
                        kind: EventKind::LocalAction,
                        summary: format!("Started {cli_s} in {rlbl} terminal"),
                        timestamp: local_hhmm_now(),
                        source: "pty".to_string(),
                        artifact_ids: Vec::new(),
                        action_used: Some(cli_s.clone()),
                    });
                }
                sync_log();
            });
            chips_row.append(&chip);
        }

        if mode == ViewMode::Full {
            let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            spacer.set_hexpand(true);
            chips_row.append(&spacer);

            let greet_btn = make_term_chip(if auto_greet {
                "Auto-greet: on"
            } else {
                "Auto-greet: off"
            });
            if auto_greet {
                greet_btn.add_css_class("pw-term-chip-active");
            }
            let st_g = Rc::clone(state);
            let sync_chrome = Rc::clone(&actions.sync_leader_chrome);
            let gb_ref = greet_btn.clone();
            greet_btn.connect_clicked(move |_| {
                let next = {
                    let mut s = st_g.borrow_mut();
                    s.auto_greet = !s.auto_greet;
                    s.auto_greet
                };
                gb_ref.set_label(if next {
                    "Auto-greet: on"
                } else {
                    "Auto-greet: off"
                });
                if next {
                    gb_ref.add_css_class("pw-term-chip-active");
                } else {
                    gb_ref.remove_css_class("pw-term-chip-active");
                }
                sync_chrome();
            });
            chips_row.append(&greet_btn);

            let ctrl_c_btn = make_term_chip("^C");
            let sess_cc = session.clone();
            ctrl_c_btn.connect_clicked(move |_| sess_cc.send_ctrl_c());
            chips_row.append(&ctrl_c_btn);

            let restart_btn = make_term_chip("Reset shell");
            let sess_rs = session.clone();
            restart_btn.connect_clicked(move |_| sess_rs.restart_shell());
            chips_row.append(&restart_btn);

            let seat_btn = make_term_chip("Seat…");
            let assign_cb = Rc::clone(&actions.open_assign_seat_dialog);
            seat_btn.connect_clicked(move |_| assign_cb(role));
            chips_row.append(&seat_btn);
        }

        layer_frame.append(&chips_row);
    }

    if role != Role::Leader
        && let Some(h) = role_specific_handoff(ws, role)
    {
        let brief_lbl = gtk::Label::new(Some(&format!("{}: {}", h.state.label(), h.brief)));
        brief_lbl.add_css_class("pw-worker-brief");
        if matches!(
            h.state,
            crate::model::HandoffState::Returned | crate::model::HandoffState::Delivered
        ) {
            brief_lbl.add_css_class("pw-brief-returned");
        }
        brief_lbl.set_halign(gtk::Align::Start);
        brief_lbl.set_xalign(0.0);
        if is_compact {
            brief_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
        } else {
            brief_lbl.set_wrap(true);
        }
        layer_frame.append(&brief_lbl);
    }

    // Recessed borderless-feeling terminal well
    let term_well = gtk::Box::new(gtk::Orientation::Vertical, 0);
    term_well.add_css_class("pw-term-well");
    term_well.set_vexpand(true);
    term_well.set_hexpand(true);
    term_well.set_overflow(gtk::Overflow::Hidden);

    let term_view = TerminalView::new(&session, is_compact);
    term_view.set_vexpand(true);
    term_view.set_hexpand(true);
    if mode == ViewMode::Full {
        term_view.set_size_request(-1, 250);
    } else if role == Role::Leader {
        term_view.set_size_request(-1, 32);
    } else {
        term_view.set_size_request(-1, 64);
    }
    term_well.append(&term_view);
    layer_frame.append(&term_well);

    // Unified embedded composer bar (single pill border + crisp arrow send icon)
    let chat_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    chat_row.add_css_class("pw-composer-row");
    let chat_entry = gtk::Entry::new();
    chat_entry.update_property(&[gtk::accessible::Property::Label(&format!(
        "{role_label} command prompt"
    ))]);
    chat_entry.add_css_class("pw-chat-entry");
    if is_compact {
        chat_entry.add_css_class("pw-chat-entry-compact");
    }
    chat_entry.set_width_chars(6);
    chat_entry.set_hexpand(true);
    chat_entry.set_placeholder_text(Some(if narrow_compact {
        "Prompt or command…"
    } else {
        "Command or prompt…"
    }));

    let send_btn = gtk::Button::new();
    send_btn.add_css_class("pw-send-icon-btn");
    send_btn.set_has_frame(false);
    send_btn.update_property(&[gtk::accessible::Property::Label(&format!(
        "{role_label} Send"
    ))]);
    let send_icon = gtk::Image::from_icon_name("go-up-symbolic");
    send_icon.set_pixel_size(13);
    send_btn.set_child(Some(&send_icon));

    let send_action: Rc<dyn Fn()> = {
        let ce = chat_entry.clone();
        let sess_send = session.clone();
        let st_send = Rc::clone(state);
        let tv = term_view.clone();
        let sync_log = Rc::clone(&actions.sync_work_log);
        let pid_s = panel_id.to_string();
        let rlbl = role_label.to_string();
        Rc::new(move || {
            let txt = ce.text().trim().to_string();
            if txt.is_empty() {
                return;
            }
            sess_send.send_command(&txt);
            ce.set_text("");
            {
                let mut s = st_send.borrow_mut();
                s.emit_beam(&pid_s, "work-log", SignalTone::Info);
                let eid = format!("evt-{pid_s}-chat-{}", s.active_ws().events.len() + 1);
                let preview: String = txt.chars().take(52).collect();
                s.active_ws_mut().push_event_dedup(Event {
                    event_id: eid,
                    request_id: format!("req-{pid_s}-pty"),
                    from_panel_id: Some(pid_s.clone()),
                    to_panel_id: Some("work-log".to_string()),
                    connection_id: Some(format!("conn-{pid_s}-log")),
                    from_label: rlbl.clone(),
                    to_label: "Work log".to_string(),
                    kind: EventKind::LocalAction,
                    summary: format!("{rlbl} > {preview}"),
                    timestamp: local_hhmm_now(),
                    source: "pty".to_string(),
                    artifact_ids: Vec::new(),
                    action_used: None,
                });
            }
            tv.queue_draw();
            sync_log();
        })
    };
    {
        let sa = Rc::clone(&send_action);
        chat_entry.connect_activate(move |_| sa());
    }
    {
        let sa = Rc::clone(&send_action);
        send_btn.connect_clicked(move |_| sa());
    }
    chat_row.append(&chat_entry);
    chat_row.append(&send_btn);
    layer_frame.append(&chat_row);
    body.append(&layer_frame);

    if mode == ViewMode::Full {
        if role == Role::Leader {
            let rules_scroll = gtk::ScrolledWindow::new();
            rules_scroll.set_min_content_height(100);
            rules_scroll.set_max_content_height(170);
            let full_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
            full_box.set_margin_top(4);

            let rules_hdr =
                gtk::Label::new(Some(&format!("Standing leader rules ({})", ws.rules.len())));
            rules_hdr.add_css_class("pw-section-label");
            rules_hdr.set_halign(gtk::Align::Start);
            full_box.append(&rules_hdr);

            for rule in &ws.rules {
                let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
                row.add_css_class("pw-row-item");
                let toggle = gtk::CheckButton::new();
                toggle.set_active(rule.enabled);
                let rid = rule.id.clone();
                let st_toggle = Rc::clone(state);
                let save_cb = Rc::clone(&actions.save_and_sync);
                toggle.connect_toggled(move |btn| {
                    {
                        let mut s = st_toggle.borrow_mut();
                        if let Some(r) = s.active_ws_mut().rules.iter_mut().find(|r| r.id == rid) {
                            r.enabled = btn.is_active();
                        }
                    }
                    save_cb();
                });

                let txt = gtk::Label::new(Some(&format!(
                    "#{} [{}] {}",
                    rule.order, rule.recipient_scope, rule.text
                )));
                txt.add_css_class("pw-body-text");
                txt.set_wrap(true);
                txt.set_hexpand(true);
                txt.set_halign(gtk::Align::Start);
                txt.set_xalign(0.0);

                let del_btn = gtk::Button::with_label("Remove");
                del_btn.add_css_class("pw-link-btn");
                let rid_del = rule.id.clone();
                let st_del = Rc::clone(state);
                let save_del = Rc::clone(&actions.save_and_sync);
                del_btn.connect_clicked(move |_| {
                    {
                        let mut s = st_del.borrow_mut();
                        s.active_ws_mut().rules.retain(|r| r.id != rid_del);
                    }
                    save_del();
                });

                row.append(&toggle);
                row.append(&txt);
                row.append(&del_btn);
                full_box.append(&row);
            }

            let composer = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let scope_entry = gtk::Entry::new();
            scope_entry.add_css_class("pw-text-input");
            scope_entry.set_text("Astra → Sol");
            scope_entry.set_width_chars(12);

            let text_entry = gtk::Entry::new();
            text_entry.add_css_class("pw-text-input");
            text_entry.set_hexpand(true);
            text_entry.set_placeholder_text(Some("Add standing rule…"));

            let add_btn = gtk::Button::with_label("Save rule");
            add_btn.add_css_class("pw-action-btn");
            let st_add = Rc::clone(state);
            let save_add = Rc::clone(&actions.save_and_sync);
            let se_c = scope_entry.clone();
            let te_c = text_entry.clone();
            add_btn.connect_clicked(move |_| {
                let txt = te_c.text().trim().to_string();
                if txt.is_empty() {
                    return;
                }
                let scope = se_c.text().trim().to_string();
                let scope = if scope.is_empty() {
                    "All".to_string()
                } else {
                    scope
                };
                {
                    let mut s = st_add.borrow_mut();
                    let ws = s.active_ws_mut();
                    let next_order = (ws.rules.len() as u32) + 1;
                    ws.rules.push(LeaderRule {
                        id: format!("rule-{next_order}"),
                        author: "Farhat".to_string(),
                        recipient_scope: scope,
                        order: next_order,
                        text: txt,
                        enabled: true,
                    });
                }
                save_add();
            });

            composer.append(&scope_entry);
            composer.append(&text_entry);
            composer.append(&add_btn);
            full_box.append(&composer);

            rules_scroll.set_child(Some(&full_box));
            body.append(&rules_scroll);
        } else if let Some(h) = role_specific_handoff(ws, role) {
            let task_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
            task_box.set_margin_top(4);
            let hdr = gtk::Label::new(Some("Leader task & outputs"));
            hdr.add_css_class("pw-section-label");
            hdr.set_halign(gtk::Align::Start);
            task_box.append(&hdr);

            for aid in &h.returned_artifact_ids {
                if let Some(art) = ws.artifact(aid) {
                    let btn = make_artifact_row_button(art);
                    let aid_c = aid.clone();
                    let open_cb = Rc::clone(&actions.select_artifact_on_work_surface);
                    btn.connect_clicked(move |_| open_cb(aid_c.clone()));
                    task_box.append(&btn);
                }
            }
            if h.returned_artifact_ids.is_empty() {
                let note = gtk::Label::new(Some(
                    "Controlled directly by Leader (pf_dispatch_task / pf_read_worker_screen / pf_send_worker).",
                ));
                note.add_css_class("pw-muted-text");
                note.set_halign(gtk::Align::Start);
                task_box.append(&note);
            }
            body.append(&task_box);
        }
    }

    outer.append(&body);

    if mode == ViewMode::Compact {
        let left_label = if role == Role::Leader {
            format!("Rules ({})", ws.rules.len())
        } else {
            let count = ws
                .handoffs
                .iter()
                .filter(|h| matches_role_handoff(ws, role, h))
                .count();
            format!("Tasks ({count})")
        };
        let left_btn = make_link_button(&left_label);
        let focus_left = Rc::clone(&actions.focus_panel);
        let pid_left = panel_id.to_string();
        left_btn.connect_clicked(move |_| focus_left(pid_left.clone()));

        let focus_btn = make_link_button("Focus");
        let focus_cb = Rc::clone(&actions.focus_panel);
        let pid_foc = panel_id.to_string();
        focus_btn.connect_clicked(move |_| focus_cb(pid_foc.clone()));

        let right_box = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        if !assigned {
            let assign_btn = make_link_button("Assign…");
            let cb = Rc::clone(&actions.open_assign_seat_dialog);
            assign_btn.connect_clicked(move |_| cb(role));
            right_box.append(&assign_btn);
        }
        right_box.append(&focus_btn);

        let footer = make_footer_bar(Some(left_btn.upcast()), Some(right_box.upcast()));
        footer.add_css_class("pw-panel-footer-compact");
        outer.append(&footer);
    }
    outer.upcast()
}

fn matches_role_handoff(ws: &WorkspaceData, role: Role, h: &crate::model::Handoff) -> bool {
    let target = match role {
        Role::DeskWorker => "seat-desk-worker",
        Role::MainWorker => "seat-main-worker",
        Role::Leader => "leader",
    };
    let short = match role {
        Role::DeskWorker => "desk",
        Role::MainWorker => "main",
        Role::Leader => "leader",
    };
    let role_seat_id = ws.seat_for_role(role).map(|s| s.instance_id.as_str());
    h.assigned_seat_id == target
        || h.assigned_seat_id == short
        || role_seat_id == Some(h.assigned_seat_id.as_str())
}

fn role_specific_handoff(ws: &WorkspaceData, role: Role) -> Option<&crate::model::Handoff> {
    ws.handoffs
        .iter()
        .rev()
        .find(|h| matches_role_handoff(ws, role, h))
}

fn latest_handoff_for_role(ws: &WorkspaceData, role: Role) -> Option<&crate::model::Handoff> {
    role_specific_handoff(ws, role).or_else(|| ws.handoffs.first())
}

fn build_desk_worker_example_body(
    ws: &WorkspaceData,
    mode: ViewMode,
    actions: &AppActions,
) -> gtk::Widget {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    outer.set_vexpand(true);

    let body = gtk::Box::new(gtk::Orientation::Vertical, 4);
    body.add_css_class("pw-panel-body");
    if mode == ViewMode::Compact {
        body.add_css_class("pw-panel-body-compact");
    }
    body.set_vexpand(true);

    let seat = ws.seat_for_role(Role::DeskWorker);
    let assigned = seat.is_some_and(Seat::is_assigned);

    if let Some(s) = seat
        && assigned
    {
        body.append(&make_seat_header_row(s));
        let handoff = latest_handoff_for_role(ws, Role::DeskWorker);
        let brief = if let Some(h) = handoff {
            match h.state {
                crate::model::HandoffState::Returned | crate::model::HandoffState::Delivered => {
                    "Found two side views of the sill joint."
                }
                crate::model::HandoffState::Assigned => &h.brief,
                _ => "Standing by for assigned research or app tasks.",
            }
        } else {
            "Standing by for tasks across apps or web references."
        };
        let brief_lbl = gtk::Label::new(Some(brief));
        brief_lbl.add_css_class("pw-muted-text");
        brief_lbl.set_wrap(true);
        brief_lbl.set_halign(gtk::Align::Start);
        brief_lbl.set_xalign(0.0);
        body.append(&brief_lbl);

        if let Some(h) = handoff
            && !h.returned_artifact_ids.is_empty()
        {
            let ret_hdr = gtk::Label::new(Some("Returned files"));
            ret_hdr.add_css_class("pw-section-label");
            ret_hdr.set_halign(gtk::Align::Start);
            ret_hdr.set_margin_top(4);
            body.append(&ret_hdr);

            for aid in &h.returned_artifact_ids {
                if let Some(art) = ws.artifact(aid) {
                    let btn = make_artifact_row_button(art);
                    let aid_c = aid.clone();
                    let open_cb = Rc::clone(&actions.select_artifact_on_work_surface);
                    btn.connect_clicked(move |_| open_cb(aid_c.clone()));
                    body.append(&btn);
                }
            }
        }
    } else {
        let empty = gtk::Label::new(Some("Unassigned helper seat."));
        empty.add_css_class("pw-muted-text");
        empty.set_wrap(true);
        empty.set_halign(gtk::Align::Start);
        empty.set_xalign(0.0);
        body.append(&empty);

        if let Some(h) = ws.handoffs.iter().rev().find(|h| {
            h.assigned_seat_id == "seat-desk-worker"
                || h.assigned_seat_id == "desk"
                || ws
                    .seat_for_role(Role::DeskWorker)
                    .is_some_and(|s| s.instance_id == h.assigned_seat_id)
        }) {
            let task_lbl = gtk::Label::new(Some(&h.brief));
            task_lbl.add_css_class("pw-body-text");
            task_lbl.set_wrap(true);
            task_lbl.set_halign(gtk::Align::Start);
            task_lbl.set_xalign(0.0);
            body.append(&task_lbl);
        }
    }

    if mode == ViewMode::Full {
        let scroll = gtk::ScrolledWindow::new();
        scroll.set_vexpand(true);
        let full_box = gtk::Box::new(gtk::Orientation::Vertical, 10);
        full_box.set_margin_top(6);

        let change_btn = gtk::Button::with_label(if assigned {
            "Change seat…"
        } else {
            "Assign seat…"
        });
        change_btn.add_css_class("pw-action-btn");
        change_btn.set_halign(gtk::Align::Start);
        let cb = Rc::clone(&actions.open_assign_seat_dialog);
        change_btn.connect_clicked(move |_| cb(Role::DeskWorker));
        full_box.append(&change_btn);

        if let Some(h) = latest_handoff_for_role(ws, Role::DeskWorker) {
            let ask_lbl = gtk::Label::new(Some(&format!(
                "Original ask: {}\nDelivery state: {}",
                h.brief,
                h.state.label()
            )));
            ask_lbl.add_css_class("pw-body-text");
            ask_lbl.set_wrap(true);
            ask_lbl.set_halign(gtk::Align::Start);
            ask_lbl.set_xalign(0.0);
            full_box.append(&ask_lbl);

            for aid in &h.returned_artifact_ids {
                if let Some(art) = ws.artifact(aid) {
                    let preview =
                        ArtifactPreviewWidget::new(150, Rc::clone(&actions.locate_artifact));
                    preview.load_artifact(art);
                    full_box.append(&preview.root);
                    if let Some(src) = &art.source_url {
                        let src_lbl = gtk::Label::new(Some(&format!("Source: {src}")));
                        src_lbl.add_css_class("pw-mono");
                        src_lbl.set_halign(gtk::Align::Start);
                        src_lbl.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
                        full_box.append(&src_lbl);
                    }
                }
            }
        }

        let future_lbl = gtk::Label::new(Some(
            "Desktop preview: reserved for live worker graphical session in the next milestone.",
        ));
        future_lbl.add_css_class("pw-muted-text");
        future_lbl.set_wrap(true);
        future_lbl.set_halign(gtk::Align::Start);
        future_lbl.set_xalign(0.0);
        full_box.append(&future_lbl);

        scroll.set_child(Some(&full_box));
        body.append(&scroll);
    }

    outer.append(&body);

    if mode == ViewMode::Compact {
        let right = if assigned {
            let b = make_link_button("View handoff ↗");
            let focus = Rc::clone(&actions.focus_panel);
            b.connect_clicked(move |_| focus("desk-worker".to_string()));
            b
        } else {
            let b = make_link_button("Assign…");
            let cb = Rc::clone(&actions.open_assign_seat_dialog);
            b.connect_clicked(move |_| cb(Role::DeskWorker));
            b
        };
        outer.append(&make_footer_bar(None, Some(right.upcast())));
    }
    outer.upcast()
}

fn build_skills_body(
    ws: &WorkspaceData,
    mode: ViewMode,
    _state: &SharedState,
    actions: &AppActions,
) -> gtk::Widget {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    outer.set_vexpand(true);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);

    let is_compact = mode == ViewMode::Compact;
    let body = gtk::Box::new(gtk::Orientation::Vertical, if is_compact { 3 } else { 6 });
    body.add_css_class("pw-panel-body");
    if is_compact {
        body.add_css_class("pw-panel-body-compact");
    }

    let used: Vec<_> = ws.skills.iter().filter(|s| s.event_id.is_some()).collect();
    if !used.is_empty() {
        let hdr = gtk::Label::new(Some("Used in this handoff"));
        hdr.add_css_class("pw-section-label");
        hdr.set_halign(gtk::Align::Start);
        body.append(&hdr);

        for sk in used {
            let btn = gtk::Button::new();
            btn.add_css_class("pw-row-item");
            btn.set_has_frame(false);
            let lbl = gtk::Label::new(Some(&sk.name));
            lbl.add_css_class("pw-body-text");
            lbl.set_halign(gtk::Align::Start);
            btn.set_child(Some(&lbl));
            if let Some(eid) = &sk.event_id {
                let eid_c = eid.clone();
                let sel_cb = Rc::clone(&actions.select_event);
                btn.connect_clicked(move |_| sel_cb(eid_c.clone()));
            }
            body.append(&btn);
        }
    }

    let local_hdr = gtk::Label::new(Some("QUICK ACTIONS"));
    local_hdr.add_css_class("pw-section-label");
    local_hdr.set_halign(gtk::Align::Start);
    local_hdr.set_margin_top(4);
    body.append(&local_hdr);

    for sk in ws.skills.iter().filter(|s| s.available_locally) {
        let btn = gtk::Button::new();
        btn.add_css_class("pw-row-item");
        btn.set_has_frame(false);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let icon_name = match sk.id.as_str() {
            "skill-attach" => "mail-attachment-symbolic",
            "skill-pin" => "bookmark-new-symbolic",
            "skill-preview" => "view-reveal-symbolic",
            "skill-open-app" => "applications-system-symbolic",
            _ => "utilities-terminal-symbolic",
        };
        let icon = gtk::Image::from_icon_name(icon_name);
        icon.set_pixel_size(14);
        icon.add_css_class("pw-row-icon");
        icon.set_valign(gtk::Align::Start);
        icon.set_margin_top(2);

        let col = gtk::Box::new(gtk::Orientation::Vertical, 1);
        let lbl = gtk::Label::new(Some(&sk.name));
        lbl.add_css_class("pw-body-text");
        lbl.set_halign(gtk::Align::Start);
        col.append(&lbl);
        if mode == ViewMode::Full {
            let desc = gtk::Label::new(Some(&sk.description));
            desc.add_css_class("pw-muted-text");
            desc.set_wrap(true);
            desc.set_halign(gtk::Align::Start);
            desc.set_xalign(0.0);
            col.append(&desc);
        }
        row.append(&icon);
        row.append(&col);
        btn.set_child(Some(&row));
        match sk.id.as_str() {
            "skill-attach" => {
                let cb = Rc::clone(&actions.open_file_for_work_surface);
                btn.connect_clicked(move |_| cb());
            }
            "skill-pin" => {
                let cb = Rc::clone(&actions.open_pin_dialog);
                btn.connect_clicked(move |_| cb());
            }
            "skill-preview" => {
                let cb = Rc::clone(&actions.focus_panel);
                btn.connect_clicked(move |_| cb("work-surface".to_string()));
            }
            "skill-open-app" => {
                let cb = Rc::clone(&actions.focus_panel);
                btn.connect_clicked(move |_| cb("app-bridges".to_string()));
            }
            _ => {}
        }
        body.append(&btn);
    }

    // Fill the tall Skills rail with useful recent artifacts quick-jumps
    if !ws.artifacts.is_empty() {
        let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
        sep.set_margin_top(6);
        sep.set_margin_bottom(2);
        body.append(&sep);

        let art_hdr = gtk::Label::new(Some("RECENT FILES"));
        art_hdr.add_css_class("pw-section-label");
        art_hdr.set_halign(gtk::Align::Start);
        art_hdr.set_margin_top(2);
        body.append(&art_hdr);

        let limit = if mode == ViewMode::Full { 16 } else { 4 };
        for art in ws.artifacts.iter().rev().take(limit) {
            let is_active = ws.active_work_artifact_id.as_deref() == Some(art.id.as_str());
            let btn = gtk::Button::new();
            btn.add_css_class("pw-row-item");
            if is_active {
                btn.add_css_class("pw-row-selected");
            }
            btn.set_has_frame(false);
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 7);
            let icon_name = match art.preview_type {
                crate::model::PreviewType::Image => "image-x-generic-symbolic",
                crate::model::PreviewType::Text => "text-x-generic-symbolic",
                crate::model::PreviewType::Other => "document-open-symbolic",
            };
            let icon = gtk::Image::from_icon_name(icon_name);
            icon.set_pixel_size(13);
            icon.add_css_class("pw-row-icon");
            let name = gtk::Label::new(Some(&art.display_name));
            name.add_css_class(if is_active {
                "pw-mono-accent"
            } else {
                "pw-mono"
            });
            name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
            name.set_halign(gtk::Align::Start);
            name.set_hexpand(true);
            row.append(&icon);
            row.append(&name);
            btn.set_child(Some(&row));
            let aid_c = art.id.clone();
            let sel_cb = Rc::clone(&actions.select_artifact_on_work_surface);
            btn.connect_clicked(move |_| sel_cb(aid_c.clone()));
            body.append(&btn);
        }
    }

    scroll.set_child(Some(&body));
    outer.append(&scroll);

    if mode == ViewMode::Compact {
        let link = make_link_button("View all");
        let focus = Rc::clone(&actions.focus_panel);
        link.connect_clicked(move |_| focus("skills-tools".to_string()));
        outer.append(&make_footer_bar(Some(link.upcast()), None));
    }
    outer.upcast()
}

fn build_pit_body(
    ws: &WorkspaceData,
    mode: ViewMode,
    state: &SharedState,
    actions: &AppActions,
) -> gtk::Widget {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    outer.set_vexpand(true);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);

    let is_compact = mode == ViewMode::Compact;
    let body = gtk::Box::new(gtk::Orientation::Vertical, if is_compact { 3 } else { 6 });
    body.add_css_class("pw-panel-body");
    if is_compact {
        body.add_css_class("pw-panel-body-compact");
    }

    if mode == ViewMode::Full {
        let title_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let lbl = gtk::Label::new(Some("Panel title:"));
        lbl.add_css_class("pw-muted-text");
        let title_entry = gtk::Entry::new();
        title_entry.add_css_class("pw-text-input");
        title_entry.set_hexpand(true);
        if let Some(p) = ws.panel("pit") {
            title_entry.set_text(&p.title);
        }
        let save_title_btn = gtk::Button::with_label("Rename");
        save_title_btn.add_css_class("pw-action-btn");
        let st_ren = Rc::clone(state);
        let save_ren = Rc::clone(&actions.save_and_sync);
        let te_c = title_entry.clone();
        save_title_btn.connect_clicked(move |_| {
            let next_title = te_c.text().trim().to_string();
            if next_title.is_empty() {
                return;
            }
            {
                let mut s = st_ren.borrow_mut();
                if let Some(p) = s.active_ws_mut().panel_mut("pit") {
                    p.title = next_title;
                }
            }
            save_ren();
        });
        title_row.append(&lbl);
        title_row.append(&title_entry);
        title_row.append(&save_title_btn);
        body.append(&title_row);
    }

    if ws.pins.is_empty() {
        let empty = gtk::Label::new(Some("Pin a quick note or reference file here."));
        empty.add_css_class("pw-muted-text");
        empty.set_wrap(true);
        empty.set_halign(gtk::Align::Start);
        empty.set_xalign(0.0);
        body.append(&empty);
    } else {
        for pin in &ws.pins {
            if !pin.note.trim().is_empty() {
                let note_lbl = gtk::Label::new(Some(&pin.note));
                note_lbl.add_css_class("pw-pin-quote");
                note_lbl.add_css_class("pw-body-text");
                note_lbl.set_wrap(true);
                note_lbl.set_halign(gtk::Align::Start);
                note_lbl.set_xalign(0.0);
                body.append(&note_lbl);
            }
            if let Some(aid) = &pin.artifact_id
                && let Some(art) = ws.artifact(aid)
            {
                let btn = make_artifact_row_button(art);
                let aid_c = aid.clone();
                let open_cb = Rc::clone(&actions.select_artifact_on_work_surface);
                btn.connect_clicked(move |_| open_cb(aid_c.clone()));
                body.append(&btn);

                if mode == ViewMode::Full {
                    let preview =
                        ArtifactPreviewWidget::new(140, Rc::clone(&actions.locate_artifact));
                    preview.load_artifact(art);
                    body.append(&preview.root);
                }
            }
            if mode == ViewMode::Full {
                let del_btn = gtk::Button::with_label("Unpin");
                del_btn.add_css_class("pw-link-btn");
                del_btn.set_halign(gtk::Align::Start);
                let pid = pin.id.clone();
                let st_del = Rc::clone(state);
                let save_del = Rc::clone(&actions.save_and_sync);
                del_btn.connect_clicked(move |_| {
                    {
                        let mut s = st_del.borrow_mut();
                        s.active_ws_mut().pins.retain(|p| p.id != pid);
                    }
                    save_del();
                });
                body.append(&del_btn);
            }
        }
    }

    scroll.set_child(Some(&body));
    outer.append(&scroll);

    let pin_footer_btn = make_link_button("Pin note or file…");
    let cb = Rc::clone(&actions.open_pin_dialog);
    pin_footer_btn.connect_clicked(move |_| cb());
    outer.append(&make_footer_bar(Some(pin_footer_btn.upcast()), None));
    outer.upcast()
}

fn spawn_bridge_action_bg(
    slug: String,
    action: String,
    args_json: Option<String>,
    state: SharedState,
    actions: AppActions,
) {
    let state_root = state.borrow().store.root_dir().to_path_buf();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let parsed = args_json
            .as_deref()
            .and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
            .unwrap_or_else(|| serde_json::json!({}));
        let res = invoke_bridge_action(&state_root, &slug, &action, &parsed);
        let _ = tx.send((slug, action, res));
    });
    gtk::glib::timeout_add_local(std::time::Duration::from_millis(80), move || {
        let Ok((slug, action, res)) = rx.try_recv() else {
            return gtk::glib::ControlFlow::Continue;
        };
        {
            let mut s = state.borrow_mut();
            let is_ex = s.is_example_mode();
            match res {
                Ok(val) => {
                    let mut artifact_ids = Vec::new();
                    if let Some(ap) = val.get("artifact_path").and_then(serde_json::Value::as_str)
                        && !ap.is_empty()
                    {
                        let aid = add_local_artifact(s.active_ws_mut(), Path::new(ap));
                        s.active_ws_mut().active_work_artifact_id = Some(aid.clone());
                        artifact_ids.push(aid);
                    }
                    let summary = val
                        .get("summary")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("Bridge action completed")
                        .to_string();
                    let ws = s.active_ws_mut();
                    let eid = format!("evt-bcall-{}", ws.events.len() + 1);
                    ws.push_event_dedup(Event {
                        event_id: eid,
                        request_id: format!("req-bridge-{slug}"),
                        from_panel_id: Some("pit".to_string()),
                        to_panel_id: Some(if artifact_ids.is_empty() {
                            "work-log".to_string()
                        } else {
                            "work-surface".to_string()
                        }),
                        connection_id: None,
                        from_label: format!("Bridge:{slug}"),
                        to_label: if artifact_ids.is_empty() {
                            "Work log".to_string()
                        } else {
                            "Work surface".to_string()
                        },
                        kind: EventKind::Delivered,
                        summary,
                        timestamp: "now".to_string(),
                        source: "bridge-maker".to_string(),
                        artifact_ids,
                        action_used: Some(action),
                    });
                }
                Err(err) => {
                    let ws = s.active_ws_mut();
                    let eid = format!("evt-bcall-err-{}", ws.events.len() + 1);
                    let short_e: String = err.chars().take(90).collect();
                    ws.push_event_dedup(Event {
                        event_id: eid,
                        request_id: format!("req-bridge-{slug}"),
                        from_panel_id: Some("pit".to_string()),
                        to_panel_id: Some("work-log".to_string()),
                        connection_id: None,
                        from_label: format!("Bridge:{slug}"),
                        to_label: "Work log".to_string(),
                        kind: EventKind::LocalAction,
                        summary: format!("{slug}.{action} failed: {short_e}"),
                        timestamp: "now".to_string(),
                        source: "bridge-maker".to_string(),
                        artifact_ids: Vec::new(),
                        action_used: Some(action),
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

fn build_bridge_maker_body(
    ws: &WorkspaceData,
    mode: ViewMode,
    state: &SharedState,
    actions: &AppActions,
) -> gtk::Widget {
    let leader_live = state.borrow().is_leader_live();

    if mode == ViewMode::Compact {
        let bridges = state.borrow().bridge_registry.bridges.clone();
        let ready_count = bridges
            .iter()
            .filter(|b| b.status == BridgeBuildState::Ready)
            .count();

        let center = gtk::Box::new(gtk::Orientation::Vertical, 5);
        center.add_css_class("pw-panel-body");
        center.add_css_class("pw-panel-body-compact");
        center.set_vexpand(true);
        center.set_valign(gtk::Align::Center);
        center.set_halign(gtk::Align::Center);

        if leader_live {
            let plus_btn = gtk::Button::with_label("+");
            plus_btn.add_css_class("pw-bridger-plus-btn");
            plus_btn.set_halign(gtk::Align::Center);
            plus_btn.update_property(&[gtk::accessible::Property::Label("Connect apps")]);
            plus_btn.set_tooltip_text(Some("Connect an installed app via Leader"));
            {
                let cb = Rc::clone(&actions.open_add_app_bridge_dialog);
                let st_btn = Rc::clone(state);
                plus_btn.connect_clicked(move |_| {
                    if st_btn.borrow().is_leader_live() {
                        cb();
                    }
                });
            }

            let lbl = gtk::Label::new(Some("Connect apps"));
            lbl.add_css_class("pw-bridger-connect-lbl");
            lbl.set_halign(gtk::Align::Center);

            let meta = gtk::Label::new(Some(&format!("{ready_count} ready")));
            meta.add_css_class("pw-count-badge");
            meta.set_halign(gtk::Align::Center);

            center.append(&plus_btn);
            center.append(&lbl);
            center.append(&meta);
        } else {
            let lock_icon = gtk::Image::from_icon_name("changes-prevent-symbolic");
            lock_icon.set_pixel_size(18);
            lock_icon.set_opacity(0.60);

            let lbl = gtk::Label::new(Some("Bridger on standby"));
            lbl.add_css_class("pw-bridger-connect-lbl");
            lbl.add_css_class("pw-bridger-locked-lbl");
            lbl.set_halign(gtk::Align::Center);

            let start_btn = gtk::Button::with_label("Start Leader");
            start_btn.add_css_class("pw-action-btn");
            start_btn.add_css_class("pw-primary");
            start_btn.set_halign(gtk::Align::Center);
            start_btn.set_tooltip_text(Some("Launch the assigned Leader CLI to unlock Bridger"));
            {
                let cb = Rc::clone(&actions.start_default_leader);
                start_btn.connect_clicked(move |_| cb());
            }

            let hint = gtk::Label::new(Some(&format!("{ready_count} bridges installed")));
            hint.add_css_class("pw-mono");
            hint.set_halign(gtk::Align::Center);

            center.append(&lock_icon);
            center.append(&lbl);
            center.append(&start_btn);
            center.append(&hint);
        }

        return center.upcast();
    }

    let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    outer.set_vexpand(true);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);

    let body = gtk::Box::new(gtk::Orientation::Vertical, 8);
    body.add_css_class("pw-panel-body");

    let top_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let add_btn = gtk::Button::with_label("+ Connect app");
    add_btn.add_css_class("pw-add-app-btn");
    add_btn.set_sensitive(leader_live);
    {
        let cb = Rc::clone(&actions.open_add_app_bridge_dialog);
        let st_btn = Rc::clone(state);
        add_btn.connect_clicked(move |_| {
            if st_btn.borrow().is_leader_live() {
                cb();
            }
        });
    }

    let bridges = state.borrow().bridge_registry.bridges.clone();
    let ready_count = bridges
        .iter()
        .filter(|b| b.status == BridgeBuildState::Ready)
        .count();
    let status_lbl = gtk::Label::new(Some(&if !leader_live {
        "Locked · start Leader to connect apps".to_string()
    } else if bridges.is_empty() {
        "Ready · click + Connect app".to_string()
    } else {
        format!("{ready_count}/{} bridges ready", bridges.len())
    }));
    status_lbl.add_css_class("pw-mono");
    status_lbl.set_hexpand(true);
    status_lbl.set_halign(gtk::Align::End);
    top_row.append(&add_btn);
    top_row.append(&status_lbl);
    body.append(&top_row);

    for br in &bridges {
        let card = gtk::Box::new(gtk::Orientation::Vertical, 4);
        card.add_css_class("pw-bridge-card");

        let hdr = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let name_lbl = gtk::Label::new(Some(&br.name));
        name_lbl.add_css_class("pw-body-text");
        name_lbl.set_hexpand(true);
        name_lbl.set_halign(gtk::Align::Start);

        let st_lbl = gtk::Label::new(Some(br.status.label()));
        st_lbl.add_css_class(match br.status {
            BridgeBuildState::Ready => "pw-bridge-ready",
            BridgeBuildState::Failed => "pw-bridge-fail",
            _ => "pw-bridge-pending",
        });
        hdr.append(&name_lbl);
        hdr.append(&st_lbl);
        card.append(&hdr);

        let path_lbl = gtk::Label::new(Some(&format!("Crate: {}", br.crate_dir)));
        path_lbl.add_css_class("pw-mono");
        path_lbl.set_halign(gtk::Align::Start);
        path_lbl.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        card.append(&path_lbl);

        if br.status == BridgeBuildState::Ready {
            let act_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            let probe_btn = make_term_chip("Probe");
            {
                let slug = br.slug.clone();
                let st_c = Rc::clone(state);
                let act_c = actions.clone();
                probe_btn.connect_clicked(move |_| {
                    spawn_bridge_action_bg(
                        slug.clone(),
                        "probe".to_string(),
                        None,
                        Rc::clone(&st_c),
                        act_c.clone(),
                    );
                });
            }
            act_row.append(&probe_btn);

            let rebuild_btn = make_term_chip("Rebuild");
            {
                let slug = br.slug.clone();
                let st_b = Rc::clone(state);
                let act_b = actions.clone();
                rebuild_btn.connect_clicked(move |_| {
                    spawn_background_bridge_build(slug.clone(), Rc::clone(&st_b), act_b.clone());
                });
            }
            act_row.append(&rebuild_btn);
            card.append(&act_row);
        }
        body.append(&card);
    }

    if !ws.pins.is_empty() {
        let pin_hdr = gtk::Label::new(Some(&format!("Notes & pins ({})", ws.pins.len())));
        pin_hdr.add_css_class("pw-section-label");
        pin_hdr.set_halign(gtk::Align::Start);
        body.append(&pin_hdr);
        for pin in &ws.pins {
            if !pin.note.trim().is_empty() {
                let note_lbl = gtk::Label::new(Some(&pin.note));
                note_lbl.add_css_class("pw-pin-quote");
                note_lbl.add_css_class("pw-body-text");
                note_lbl.set_wrap(true);
                note_lbl.set_halign(gtk::Align::Start);
                note_lbl.set_xalign(0.0);
                body.append(&note_lbl);
            }
        }
    }

    scroll.set_child(Some(&body));
    outer.append(&scroll);
    outer.upcast()
}

fn build_work_surface_body(
    ws: &WorkspaceData,
    mode: ViewMode,
    state: &SharedState,
    actions: &AppActions,
) -> gtk::Widget {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    outer.set_vexpand(true);

    let body = gtk::Box::new(gtk::Orientation::Vertical, 4);
    body.add_css_class("pw-panel-body");
    if mode == ViewMode::Compact {
        body.add_css_class("pw-panel-body-compact");
    }
    body.set_vexpand(true);

    // Drag-and-drop local files directly onto Work surface
    let drop = gtk::DropTarget::new(gio::File::static_type(), gdk::DragAction::COPY);
    let st_drop = Rc::clone(state);
    let save_drop = Rc::clone(&actions.save_and_sync);
    drop.connect_drop(move |_, value, _, _| {
        if let Ok(file) = value.get::<gio::File>()
            && let Some(path) = file.path()
        {
            {
                let mut s = st_drop.borrow_mut();
                s.emit_beam("work-surface", "work-log", SignalTone::Info);
                let aid = add_local_artifact(s.active_ws_mut(), &path);
                s.active_ws_mut().active_work_artifact_id = Some(aid.clone());
                let name = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("file")
                    .to_string();
                let eid = format!("evt-drop-{}", s.active_ws().events.len() + 1);
                s.active_ws_mut().push_event_dedup(Event {
                    event_id: eid,
                    request_id: "req-local".to_string(),
                    from_panel_id: Some("work-surface".to_string()),
                    to_panel_id: Some("work-log".to_string()),
                    connection_id: None,
                    from_label: "Work surface".to_string(),
                    to_label: "Work log".to_string(),
                    kind: EventKind::LocalAction,
                    summary: format!("Opened {name} on Work surface"),
                    timestamp: "now".to_string(),
                    source: "local".to_string(),
                    artifact_ids: vec![aid],
                    action_used: Some("Attach file".to_string()),
                });
            }
            save_drop();
            return true;
        }
        false
    });
    body.add_controller(drop);

    let min_h = if mode == ViewMode::Full { 260 } else { 96 };
    let preview = ArtifactPreviewWidget::new(min_h, Rc::clone(&actions.locate_artifact));

    if let Some(aid) = &ws.active_work_artifact_id
        && let Some(art) = ws.artifact(aid)
    {
        preview.load_artifact(art);
        body.append(&preview.root);
    } else if let Some(first) = ws.artifacts.first() {
        preview.load_artifact(first);
        body.append(&preview.root);
    } else {
        preview.show_empty("Drop a local image, note, or project file here.");
        body.append(&preview.root);
    }

    if mode == ViewMode::Full {
        let btn_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let open_btn = gtk::Button::with_label("Open file…");
        open_btn.add_css_class("pw-action-btn");
        let open_cb = Rc::clone(&actions.open_file_for_work_surface);
        open_btn.connect_clicked(move |_| open_cb());
        btn_row.append(&open_btn);

        if ws.artifacts.len() > 1 {
            for art in &ws.artifacts {
                let switch_btn = gtk::Button::with_label(&art.display_name);
                switch_btn.add_css_class("pw-link-btn");
                let aid_c = art.id.clone();
                let sel_cb = Rc::clone(&actions.select_artifact_on_work_surface);
                switch_btn.connect_clicked(move |_| sel_cb(aid_c.clone()));
                btn_row.append(&switch_btn);
            }
        }
        body.append(&btn_row);
    }

    outer.append(&body);
    if mode == ViewMode::Compact {
        let open_link = make_link_button("Open file…");
        let open_cb = Rc::clone(&actions.open_file_for_work_surface);
        open_link.connect_clicked(move |_| open_cb());

        let focus_link = make_link_button("Focus");
        let focus_cb = Rc::clone(&actions.focus_panel);
        focus_link.connect_clicked(move |_| focus_cb("work-surface".to_string()));

        outer.append(&make_footer_bar(
            Some(open_link.upcast()),
            Some(focus_link.upcast()),
        ));
    }
    outer.upcast()
}

fn build_bridges_body(
    ws: &WorkspaceData,
    mode: ViewMode,
    state: &SharedState,
    actions: &AppActions,
) -> gtk::Widget {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    outer.set_vexpand(true);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);

    let body = gtk::Box::new(gtk::Orientation::Vertical, 2);
    body.add_css_class("pw-panel-body");
    if mode == ViewMode::Compact {
        body.add_css_class("pw-panel-body-compact");
    }

    for br in &ws.bridges {
        let is_selected = ws
            .selected_bridge_id
            .as_deref()
            .is_some_and(|id| id == br.id);
        let btn = gtk::Button::new();
        btn.set_has_frame(false);
        btn.add_css_class("pw-row-item");
        if is_selected {
            btn.add_css_class("pw-row-selected");
        }
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 7);

        let led = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        led.add_css_class("pw-led");
        led.add_css_class(match br.status {
            BridgeStatus::Local | BridgeStatus::Connected => "pw-led-live",
            BridgeStatus::Example => "pw-led-working",
            BridgeStatus::Unconfigured => "pw-led-unconfigured",
        });
        led.set_valign(gtk::Align::Center);

        let lower = br.name.to_ascii_lowercase();
        let icon_name = if lower.contains("blender") {
            "applications-graphics-symbolic"
        } else if lower.contains("chrome") || lower.contains("browser") {
            "web-browser-symbolic"
        } else if lower.contains("ide") || lower.contains("antigravity") {
            "applications-engineering-symbolic"
        } else {
            "folder-symbolic"
        };
        let icon = gtk::Image::from_icon_name(icon_name);
        icon.set_pixel_size(13);
        icon.add_css_class("pw-row-icon");

        let name = gtk::Label::new(Some(&br.name));
        name.add_css_class("pw-body-text");
        name.set_hexpand(true);
        name.set_halign(gtk::Align::Start);
        name.set_ellipsize(gtk::pango::EllipsizeMode::End);

        row.append(&led);
        row.append(&icon);
        row.append(&name);

        if br.status == BridgeStatus::Unconfigured {
            let st_lbl = gtk::Label::new(Some("off"));
            st_lbl.add_css_class("pw-mono");
            row.append(&st_lbl);
        } else {
            let ops = gtk::Label::new(Some(&format!("{}", br.actions.len())));
            ops.add_css_class("pw-count-badge");
            ops.set_tooltip_text(Some(&format!("{} actions ready", br.actions.len())));
            row.append(&ops);
        }
        btn.set_child(Some(&row));

        let bid = br.id.clone();
        let st_sel = Rc::clone(state);
        let sync = Rc::clone(&actions.sync_all);
        btn.connect_clicked(move |_| {
            {
                let mut s = st_sel.borrow_mut();
                s.active_ws_mut().selected_bridge_id = Some(bid.clone());
            }
            sync();
        });
        body.append(&btn);
    }

    if mode == ViewMode::Full {
        let selected_bridge = ws
            .selected_bridge_id
            .as_deref()
            .and_then(|id| ws.bridges.iter().find(|b| b.id == id))
            .or_else(|| ws.bridges.first());
        if let Some(br) = selected_bridge {
            let hdr = gtk::Label::new(Some(&format!(
                "{} actions ({})",
                br.name,
                br.status.label()
            )));
            hdr.add_css_class("pw-section-label");
            hdr.set_halign(gtk::Align::Start);
            hdr.set_margin_top(6);
            body.append(&hdr);

            let slug_opt = br.id.strip_prefix("bridge-").map(ToString::to_string);
            if let Some(slug) = slug_opt
                && let Some(meta) = state.borrow().bridge_registry.get(&slug).cloned()
            {
                let act_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
                let rebuild_btn = make_term_chip("Rebuild");
                {
                    let s_c = slug.clone();
                    let st_b = Rc::clone(state);
                    let act_b = actions.clone();
                    rebuild_btn.connect_clicked(move |_| {
                        spawn_background_bridge_build(s_c.clone(), Rc::clone(&st_b), act_b.clone());
                    });
                }
                act_row.append(&rebuild_btn);

                if meta.status == BridgeBuildState::Ready {
                    let verbs: &[(&str, &str)] = if meta.uses_blender_rpc {
                        &[
                            ("Probe", "probe"),
                            ("Status", "status"),
                            ("Start RPC", "start_rpc"),
                            ("Screenshot", "screenshot"),
                        ]
                    } else {
                        &[
                            ("Probe", "probe"),
                            ("Status", "status"),
                            ("Launch", "launch"),
                            ("Screenshot", "screenshot"),
                        ]
                    };
                    for &(lbl, verb) in verbs {
                        let b = make_term_chip(lbl);
                        let s_c = slug.clone();
                        let v_s = verb.to_string();
                        let st_c = Rc::clone(state);
                        let act_c = actions.clone();
                        b.connect_clicked(move |_| {
                            spawn_bridge_action_bg(
                                s_c.clone(),
                                v_s.clone(),
                                None,
                                Rc::clone(&st_c),
                                act_c.clone(),
                            );
                        });
                        act_row.append(&b);
                    }
                }
                body.append(&act_row);
            }

            for act in &br.actions {
                let card = gtk::Box::new(gtk::Orientation::Vertical, 2);
                card.add_css_class("pw-preview-frame");
                card.set_margin_top(4);
                let title = gtk::Label::new(Some(&act.name));
                title.add_css_class("pw-body-text");
                title.set_halign(gtk::Align::Start);
                title.set_margin_start(8);
                title.set_margin_top(6);

                let detail = gtk::Label::new(Some(&format!(
                    "Inputs: {}\nExpected output: {}",
                    act.inputs, act.expected_output
                )));
                detail.add_css_class("pw-muted-text");
                detail.set_wrap(true);
                detail.set_halign(gtk::Align::Start);
                detail.set_xalign(0.0);
                detail.set_margin_start(8);
                detail.set_margin_end(8);
                detail.set_margin_bottom(6);

                card.append(&title);
                card.append(&detail);
                body.append(&card);
            }
        }
    }

    scroll.set_child(Some(&body));
    outer.append(&scroll);

    if mode == ViewMode::Compact {
        let inspect = make_link_button("Inspect bridge");
        let focus = Rc::clone(&actions.focus_panel);
        inspect.connect_clicked(move |_| focus("app-bridges".to_string()));
        outer.append(&make_footer_bar(Some(inspect.upcast()), None));
    }
    outer.upcast()
}

fn build_main_worker_example_body(
    ws: &WorkspaceData,
    mode: ViewMode,
    state: &SharedState,
    actions: &AppActions,
) -> gtk::Widget {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    outer.set_vexpand(true);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);

    let is_compact = mode == ViewMode::Compact;
    let body = gtk::Box::new(gtk::Orientation::Vertical, if is_compact { 3 } else { 6 });
    body.add_css_class("pw-panel-body");
    if is_compact {
        body.add_css_class("pw-panel-body-compact");
    }

    let seat = ws.seat_for_role(Role::MainWorker);
    let assigned = seat.is_some_and(Seat::is_assigned);

    if let Some(s) = seat
        && assigned
    {
        body.append(&make_seat_header_row(s));
    } else {
        let empty = gtk::Label::new(Some("Unassigned main worker."));
        empty.add_css_class("pw-muted-text");
        empty.set_halign(gtk::Align::Start);
        body.append(&empty);
    }

    let active_handoff = latest_handoff_for_role(ws, Role::MainWorker);
    if let Some(h) = active_handoff {
        let req_hdr = gtk::Label::new(Some("Current request"));
        req_hdr.add_css_class("pw-section-label");
        req_hdr.set_halign(gtk::Align::Start);
        body.append(&req_hdr);

        let brief = gtk::Label::new(Some(&h.brief));
        brief.add_css_class("pw-body-text");
        brief.set_wrap(true);
        brief.set_halign(gtk::Align::Start);
        brief.set_xalign(0.0);
        body.append(&brief);

        if let Some(follow_up) = &h.follow_up_note {
            let fu_lbl = gtk::Label::new(Some(&format!("Follow-up: {follow_up}")));
            fu_lbl.add_css_class("pw-mono-accent");
            fu_lbl.set_wrap(true);
            fu_lbl.set_halign(gtk::Align::Start);
            fu_lbl.set_xalign(0.0);
            body.append(&fu_lbl);
        }

        if !h.returned_artifact_ids.is_empty() {
            let rec_lbl = gtk::Label::new(Some("Received from Sol via Astra"));
            rec_lbl.add_css_class("pw-section-label");
            rec_lbl.set_halign(gtk::Align::Start);
            rec_lbl.set_margin_top(4);
            body.append(&rec_lbl);

            for aid in &h.returned_artifact_ids {
                if let Some(art) = ws.artifact(aid) {
                    let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                    let btn = make_artifact_row_button(art);
                    let aid_c = aid.clone();
                    let open_cb = Rc::clone(&actions.select_artifact_on_work_surface);
                    btn.connect_clicked(move |_| open_cb(aid_c.clone()));
                    row.append(&btn);

                    if h.chosen_artifact_id.as_deref() == Some(aid.as_str()) {
                        let chosen = gtk::Label::new(Some("Selected"));
                        chosen.add_css_class("pw-mono-accent");
                        row.append(&chosen);
                    }
                    body.append(&row);

                    if mode == ViewMode::Full {
                        let preview =
                            ArtifactPreviewWidget::new(150, Rc::clone(&actions.locate_artifact));
                        preview.load_artifact(art);
                        body.append(&preview.root);

                        if state.borrow().is_example_mode() {
                            let use_btn = gtk::Button::with_label("Use this");
                            use_btn.add_css_class("pw-action-btn");
                            use_btn.add_css_class("pw-primary");
                            use_btn.set_halign(gtk::Align::Start);
                            let aid_u = aid.clone();
                            let choose_cb = Rc::clone(&actions.choose_example_artifact);
                            use_btn.connect_clicked(move |_| choose_cb(aid_u.clone()));
                            body.append(&use_btn);
                        }
                    }
                }
            }

            if mode == ViewMode::Full && state.borrow().is_example_mode() {
                let fu_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                fu_box.set_margin_top(6);
                let fu_entry = gtk::Entry::new();
                fu_entry.add_css_class("pw-text-input");
                fu_entry.set_hexpand(true);
                fu_entry
                    .set_placeholder_text(Some("Ask for another angle (keeps original request)…"));
                let ask_btn = gtk::Button::with_label("Ask for another");
                ask_btn.add_css_class("pw-action-btn");
                let ask_cb = Rc::clone(&actions.ask_for_another_example);
                let fe_c = fu_entry.clone();
                ask_btn.connect_clicked(move |_| {
                    ask_cb(fe_c.text().to_string());
                });
                fu_box.append(&fu_entry);
                fu_box.append(&ask_btn);
                body.append(&fu_box);
            }
        }
    } else if mode == ViewMode::Full {
        let change_btn = gtk::Button::with_label(if assigned {
            "Change seat…"
        } else {
            "Assign seat…"
        });
        change_btn.add_css_class("pw-action-btn");
        change_btn.set_halign(gtk::Align::Start);
        let cb = Rc::clone(&actions.open_assign_seat_dialog);
        change_btn.connect_clicked(move |_| cb(Role::MainWorker));
        body.append(&change_btn);
    }

    scroll.set_child(Some(&body));
    outer.append(&scroll);

    if mode == ViewMode::Compact {
        let right = if ws
            .handoffs
            .first()
            .is_some_and(|h| !h.returned_artifact_ids.is_empty())
        {
            let b = make_link_button("Open reference ↗");
            let focus = Rc::clone(&actions.focus_panel);
            b.connect_clicked(move |_| focus("main-worker".to_string()));
            b
        } else if !assigned {
            let b = make_link_button("Assign…");
            let cb = Rc::clone(&actions.open_assign_seat_dialog);
            b.connect_clicked(move |_| cb(Role::MainWorker));
            b
        } else {
            let b = make_link_button("Focus ↗");
            let focus = Rc::clone(&actions.focus_panel);
            b.connect_clicked(move |_| focus("main-worker".to_string()));
            b
        };
        outer.append(&make_footer_bar(Some(right.upcast()), None));
    }
    outer.upcast()
}

fn build_work_log_body(
    ws: &WorkspaceData,
    mode: ViewMode,
    _state: &SharedState,
    actions: &AppActions,
    scroll_positions: &Rc<std::cell::RefCell<std::collections::HashMap<String, f64>>>,
) -> gtk::Widget {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    outer.set_vexpand(true);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);

    let list = gtk::Box::new(gtk::Orientation::Vertical, 2);
    list.add_css_class("pw-panel-body");
    if mode == ViewMode::Compact {
        list.add_css_class("pw-panel-body-compact");
    }

    if ws.events.is_empty() {
        let empty = gtk::Label::new(Some("No events logged yet."));
        empty.add_css_class("pw-muted-text");
        empty.set_halign(gtk::Align::Start);
        list.append(&empty);
    } else {
        for (rev_idx, evt) in ws.events.iter().rev().enumerate() {
            let is_selected = ws
                .selected_event_id
                .as_deref()
                .is_some_and(|id| id == evt.event_id);

            let btn = gtk::Button::new();
            btn.set_has_frame(false);
            btn.add_css_class("pw-log-row");
            if is_selected {
                btn.add_css_class("pw-row-selected");
            }

            let row = gtk::Box::new(gtk::Orientation::Horizontal, 7);
            let upper = evt.summary.to_ascii_uppercase();
            let from_low = evt.from_label.to_ascii_lowercase();

            let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            dot.add_css_class("pw-log-dot");
            dot.set_valign(gtk::Align::Start);
            let actor_class = if evt.source == "turn-watcher" && upper.contains("QUOTA") {
                "pw-actor-quota"
            } else if from_low.contains("main") {
                "pw-actor-main"
            } else if from_low.contains("desk") {
                "pw-actor-desk"
            } else if from_low.contains("bridge") || from_low.contains("pf") {
                "pw-actor-bridge"
            } else {
                "pw-actor-leader"
            };
            dot.add_css_class(actor_class);

            let tag_opt: Option<(&str, &str)> =
                if evt.source == "turn-watcher" && upper.contains("QUOTA") {
                    Some(("QUOTA", "pw-tag-quota"))
                } else if upper.starts_with("FAILOVER ") {
                    Some(("FAILOVER", "pw-tag-failover"))
                } else if upper.contains("BLOCKED:") {
                    Some(("BLOCKED", "pw-tag-quota"))
                } else if mode == ViewMode::Full && upper.starts_with("PF WIRED ") {
                    Some(("WIRED", "pw-tag-failover"))
                } else if mode == ViewMode::Full && evt.kind == EventKind::Delivered {
                    Some(("DONE", "pw-tag-returned"))
                } else if mode == ViewMode::Full && evt.kind == EventKind::Requested {
                    Some(("TASK", "pw-tag-assigned"))
                } else {
                    None
                };

            let display_summary = evt
                .summary
                .strip_prefix("PF wired ")
                .map(|rest| format!("Wired {rest}"))
                .unwrap_or_else(|| {
                    evt.summary
                        .strip_prefix("Leader → Desk worker: ")
                        .or_else(|| evt.summary.strip_prefix("Leader → Main worker: "))
                        .or_else(|| evt.summary.strip_prefix("Main worker → Leader: "))
                        .or_else(|| evt.summary.strip_prefix("Desk worker → Leader: "))
                        .unwrap_or(&evt.summary)
                        .to_string()
                });

            let col = gtk::Box::new(gtk::Orientation::Vertical, 1);
            col.set_hexpand(true);

            let msg = gtk::Label::new(Some(&display_summary));
            msg.add_css_class(if is_selected {
                "pw-mono-accent"
            } else {
                "pw-body-text"
            });
            msg.set_wrap(mode == ViewMode::Full);
            msg.set_ellipsize(if mode == ViewMode::Compact {
                gtk::pango::EllipsizeMode::End
            } else {
                gtk::pango::EllipsizeMode::None
            });
            msg.set_halign(gtk::Align::Start);
            msg.set_xalign(0.0);
            col.append(&msg);

            row.append(&dot);
            if let Some((tag_txt, tag_cls)) = tag_opt {
                let tag = gtk::Label::new(Some(tag_txt));
                tag.add_css_class("pw-log-tag");
                tag.add_css_class(tag_cls);
                tag.set_valign(gtk::Align::Start);
                row.append(&tag);
            }
            row.append(&col);

            // Avoid repeating "now" on every historical entry — show seq index when legacy timestamp is "now".
            let ts_str = if evt.timestamp == "now" && rev_idx > 0 {
                format!("#{}", ws.events.len().saturating_sub(rev_idx))
            } else {
                evt.timestamp.clone()
            };
            let ts = gtk::Label::new(Some(&ts_str));
            ts.add_css_class("pw-mono");
            ts.set_valign(gtk::Align::Start);
            row.append(&ts);

            btn.set_child(Some(&row));

            let eid = evt.event_id.clone();
            let sel_cb = Rc::clone(&actions.select_event);
            btn.connect_clicked(move |_| sel_cb(eid.clone()));
            list.append(&btn);
        }
    }

    // Preserve vertical scroll reading position across re-renders
    let scroll_key = match mode {
        ViewMode::Compact => "work-log-compact".to_string(),
        ViewMode::Full => "work-log-full".to_string(),
    };
    let vadj = scroll.vadjustment();
    let saved_val = scroll_positions.borrow().get(&scroll_key).copied();
    if let Some(val) = saved_val {
        let vadj_restore = vadj.clone();
        gtk::glib::idle_add_local_once(move || {
            let max_val = (vadj_restore.upper() - vadj_restore.page_size()).max(0.0);
            vadj_restore.set_value(val.min(max_val));
        });
    }
    let sp_map = Rc::clone(scroll_positions);
    let sk_clone = scroll_key;
    vadj.connect_value_changed(move |adj| {
        sp_map.borrow_mut().insert(sk_clone.clone(), adj.value());
    });

    scroll.set_child(Some(&list));
    outer.append(&scroll);

    if mode == ViewMode::Compact {
        let btn = make_link_button("Inspect handoff");
        let focus = Rc::clone(&actions.focus_panel);
        btn.connect_clicked(move |_| focus("work-log".to_string()));
        outer.append(&make_footer_bar(Some(btn.upcast()), None));
    }
    outer.upcast()
}

fn make_app_icon_image(icon: &str, size: i32) -> gtk::Image {
    let img = if let Some(path) = icon_file_path(icon) {
        gtk::Image::from_file(path)
    } else if !icon.trim().is_empty() {
        gtk::Image::from_icon_name(icon.trim())
    } else {
        gtk::Image::from_icon_name("application-x-executable-symbolic")
    };
    img.set_pixel_size(size);
    img
}

fn build_app_stage_body(mode: ViewMode, state: &SharedState, actions: &AppActions) -> gtk::Widget {
    let is_compact = mode == ViewMode::Compact;
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    outer.set_vexpand(true);
    outer.set_hexpand(true);

    let (
        focused_stage,
        is_detached,
        tabs,
        active_tab_id,
        show_home,
        show_picker,
        status_msg,
        server_err,
        query_initial,
        all_apps,
        saved_fav_ids,
        dmabuf_badge,
    ) = {
        let mut s = state.borrow_mut();
        let focused = s.focused_panel_id.as_deref() == Some("app-stage");
        let detached = s.detached_panels.get("app-stage").copied().unwrap_or(false);
        let tabs = s.app_stage.stage_tabs();
        let active_tab_id = s.app_stage.active_tab_id;
        let show_home = s.app_stage.show_home || active_tab_id.is_none();
        let show_picker = s.app_stage.show_picker;
        let status_msg = s.app_stage.status_message.clone();
        let server_err = s.app_stage.server_error.clone();
        let q = s.app_stage.search_query.clone();
        let dmabuf_badge = match &s.app_stage.server {
            Some(srv) if srv.dmabuf_enabled => "Wayland · DMA-BUF",
            Some(_) => "Wayland · SHM",
            None => "Wayland",
        };
        let saved_fav_ids = s.active_ws().stage_favorites.clone();
        let all_apps = s.app_stage.installed_apps().to_vec();
        (
            focused,
            detached,
            tabs,
            active_tab_id,
            show_home,
            show_picker,
            status_msg,
            server_err,
            q,
            all_apps,
            saved_fav_ids,
            dmabuf_badge,
        )
    };

    // Never steal the live embedded widget from Focus or Pop-out view.
    if is_compact && (focused_stage || is_detached) {
        let ph_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        ph_box.set_valign(gtk::Align::Center);
        ph_box.set_halign(gtk::Align::Center);
        ph_box.set_vexpand(true);
        let lbl = gtk::Label::new(Some(if focused_stage {
            "Active in Focus view (Esc to return)"
        } else {
            "Open in detached window"
        }));
        lbl.add_css_class("pw-muted-text");
        ph_box.append(&lbl);
        outer.append(&ph_box);
        return outer.upcast();
    }

    let fav_apps = resolve_favorite_apps(&all_apps, &saved_fav_ids);

    // Helper: ensure embedded Wayland server is running, then spawn app inside it.
    let launch_embedded = {
        let st_c = Rc::clone(state);
        let refresh = Rc::clone(&actions.refresh_app_stage);
        let sync_st = Rc::clone(&actions.sync_app_stage);
        Rc::new(
            move |desktop_id: String,
                  label: String,
                  icon: String,
                  slug: String,
                  exec_cmd: String| {
                // If an app with the same desktop_id is already running, just switch straight to it.
                {
                    let mut s = st_c.borrow_mut();
                    if let Some(existing_id) = s.app_stage.tab_id_for_desktop(&desktop_id) {
                        s.app_stage.active_tab_id = Some(existing_id);
                        s.app_stage.show_home = false;
                        s.app_stage.show_picker = false;
                        s.app_stage.status_message = None;
                        if let Some(tl_id) = s.app_stage.active_tab().and_then(|t| t.toplevel_id)
                            && let Some(srv) = &s.app_stage.server
                        {
                            srv.send(EmbedCommand::SetActive {
                                toplevel_id: Some(tl_id),
                            });
                        }
                        drop(s);
                        refresh();
                        sync_st();
                        return;
                    }
                }

                // Start embedded compositor lazily on first app launch.
                let dmabuf_fmts = crate::ui::stage_view::query_host_dmabuf_formats();
                let (socket_name, state_root) = {
                    let mut s = st_c.borrow_mut();
                    let root = s.store.root_dir().to_path_buf();
                    match s.app_stage.ensure_server(dmabuf_fmts) {
                        Ok(srv) => (srv.socket_name.clone(), root),
                        Err(err) => {
                            s.app_stage.status_message = Some(err);
                            drop(s);
                            refresh();
                            return;
                        }
                    }
                };
                // Attach the zero-polling fd watcher right away before spawning.
                sync_st();

                let Some(spec) =
                    build_embedded_launch_spec(&exec_cmd, &slug, &socket_name, &state_root)
                else {
                    st_c.borrow_mut().app_stage.status_message =
                        Some("Invalid launch command".to_string());
                    refresh();
                    return;
                };

                match spawn_embedded_app(&spec) {
                    Ok(child) => {
                        let pid = child.id();
                        let mut s = st_c.borrow_mut();
                        let tab_id = s.app_stage.alloc_tab_id();
                        s.app_stage.tabs.push(EmbeddedAppTab {
                            tab_id,
                            toplevel_id: None,
                            owner: TabOwner::AppStage,
                            desktop_id,
                            label,
                            icon,
                            title: String::new(),
                            app_id: slug,
                            pid: Some(pid),
                            started_at: std::time::Instant::now(),
                            last_frame: None,
                            exited_early: false,
                        });
                        s.app_stage.children.push((tab_id, child));
                        s.app_stage.active_tab_id = Some(tab_id);
                        s.app_stage.show_home = false;
                        s.app_stage.show_picker = false;
                        s.app_stage.status_message = None;
                    }
                    Err(err) => {
                        st_c.borrow_mut().app_stage.status_message = Some(err);
                    }
                }
                refresh();
                sync_st();
            },
        )
    };

    // Helper: toggle pin/unpin a desktop_id in workspace favorites (auto-seeded on first mutation).
    let toggle_favorite = {
        let st_c = Rc::clone(state);
        let refresh = Rc::clone(&actions.refresh_app_stage);
        let save = Rc::clone(&actions.schedule_autosave);
        let current_default_ids: Vec<String> =
            fav_apps.iter().map(|a| a.desktop_id.clone()).collect();
        Rc::new(move |desktop_id: String| {
            {
                let mut s = st_c.borrow_mut();
                let favs = &mut s.active_ws_mut().stage_favorites;
                if favs.is_empty() {
                    *favs = current_default_ids.clone();
                }
                if let Some(pos) = favs.iter().position(|id| id == &desktop_id) {
                    favs.remove(pos);
                } else {
                    favs.push(desktop_id);
                }
            }
            save();
            refresh();
        })
    };

    // Slim top strip when apps are open OR when viewing picker while apps are running.
    if !tabs.is_empty() && (!show_home || !show_picker) {
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 3);
        bar.add_css_class("pw-stage-bar");
        bar.set_tooltip_text(Some(dmabuf_badge));

        // Home / favorites dock toggle
        let home_btn = gtk::Button::new();
        home_btn.set_has_frame(false);
        home_btn.add_css_class("pw-stage-icon-btn");
        if show_home && !show_picker {
            home_btn.add_css_class("pw-stage-icon-btn-active");
        }
        home_btn.set_tooltip_text(Some("Favorite apps"));
        home_btn.update_property(&[gtk::accessible::Property::Label("Favorite apps")]);
        let home_ico = gtk::Image::from_icon_name("view-grid-symbolic");
        home_ico.set_pixel_size(12);
        home_btn.set_child(Some(&home_ico));
        {
            let st_c = Rc::clone(state);
            let refresh = Rc::clone(&actions.refresh_app_stage);
            home_btn.connect_clicked(move |_| {
                {
                    let mut s = st_c.borrow_mut();
                    let next_home = !s.app_stage.show_home || s.app_stage.show_picker;
                    s.app_stage.show_home = next_home;
                    s.app_stage.show_picker = false;
                }
                refresh();
            });
        }
        bar.append(&home_btn);

        let tabs_scroll = gtk::ScrolledWindow::new();
        tabs_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
        tabs_scroll.set_hexpand(true);
        let tabs_row = gtk::Box::new(gtk::Orientation::Horizontal, 3);

        for tab in &tabs {
            let is_active = !show_home && !show_picker && active_tab_id == Some(tab.tab_id);
            let pill = gtk::Box::new(gtk::Orientation::Horizontal, 2);
            pill.add_css_class("pw-stage-tab");
            if is_active {
                pill.add_css_class("pw-stage-tab-active");
            }

            let sel_btn = gtk::Button::new();
            sel_btn.set_has_frame(false);
            sel_btn.add_css_class("pw-stage-tab-btn");
            let sel_inner = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            if !tab.icon.trim().is_empty() {
                sel_inner.append(&make_app_icon_image(&tab.icon, 12));
            }
            let lbl = gtk::Label::new(Some(&tab.short_label()));
            lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
            lbl.set_max_width_chars(12);
            sel_inner.append(&lbl);
            sel_btn.set_child(Some(&sel_inner));
            sel_btn.set_tooltip_text(Some(&tab.display_title()));
            {
                let st_c = Rc::clone(state);
                let tid = tab.tab_id;
                let tl_id = tab.toplevel_id;
                let refresh = Rc::clone(&actions.refresh_app_stage);
                sel_btn.connect_clicked(move |_| {
                    {
                        let mut s = st_c.borrow_mut();
                        s.app_stage.active_tab_id = Some(tid);
                        s.app_stage.show_home = false;
                        s.app_stage.show_picker = false;
                        if let Some(srv) = &s.app_stage.server {
                            srv.send(EmbedCommand::SetActive { toplevel_id: tl_id });
                        }
                    }
                    refresh();
                });
            }

            let close_tab = gtk::Button::new();
            close_tab.set_has_frame(false);
            close_tab.add_css_class("pw-stage-tab-x");
            close_tab.set_tooltip_text(Some("Close app"));
            close_tab.update_property(&[gtk::accessible::Property::Label(&format!(
                "Close {}",
                tab.short_label()
            ))]);
            let x_icon = gtk::Image::from_icon_name("window-close-symbolic");
            x_icon.set_pixel_size(9);
            close_tab.set_child(Some(&x_icon));
            {
                let st_c = Rc::clone(state);
                let tid = tab.tab_id;
                let refresh = Rc::clone(&actions.refresh_app_stage);
                close_tab.connect_clicked(move |_| {
                    {
                        let mut s = st_c.borrow_mut();
                        if let Some(removed) = s.app_stage.remove_tab(tid)
                            && let Some(tl_id) = removed.toplevel_id
                        {
                            s.stage_views.remove(&tl_id);
                        }
                        if let Some(next_tl) = s.app_stage.active_tab().and_then(|t| t.toplevel_id)
                            && let Some(srv) = &s.app_stage.server
                        {
                            srv.send(EmbedCommand::SetActive {
                                toplevel_id: Some(next_tl),
                            });
                        }
                    }
                    refresh();
                });
            }

            pill.append(&sel_btn);
            pill.append(&close_tab);
            tabs_row.append(&pill);
        }
        tabs_scroll.set_child(Some(&tabs_row));
        bar.append(&tabs_scroll);

        // + button opens Add/Search app picker
        let plus_btn = gtk::Button::new();
        plus_btn.set_has_frame(false);
        plus_btn.add_css_class("pw-stage-icon-btn");
        plus_btn.set_tooltip_text(Some("Add or search apps"));
        plus_btn.update_property(&[gtk::accessible::Property::Label("Add or search apps")]);
        let plus_lbl = gtk::Label::new(Some(if show_picker { "‹" } else { "+" }));
        plus_btn.set_child(Some(&plus_lbl));
        {
            let st_c = Rc::clone(state);
            let refresh = Rc::clone(&actions.refresh_app_stage);
            plus_btn.connect_clicked(move |_| {
                {
                    let mut s = st_c.borrow_mut();
                    let next = !s.app_stage.show_picker;
                    s.app_stage.show_picker = next;
                    if next {
                        s.app_stage.show_home = false;
                    }
                }
                refresh();
            });
        }
        bar.append(&plus_btn);

        outer.append(&bar);
    }

    // ------------------------------------------------------------------------
    // Mode 1: Active embedded app fills the entire card edge-to-edge!
    // ------------------------------------------------------------------------
    if !show_home
        && !show_picker
        && let Some(active_id) = active_tab_id
        && let Some(tab) = tabs.iter().find(|t| t.tab_id == active_id)
    {
        let viewport = gtk::Box::new(gtk::Orientation::Vertical, 0);
        viewport.add_css_class("pw-stage-viewport");
        viewport.set_vexpand(true);
        viewport.set_hexpand(true);
        viewport.set_overflow(gtk::Overflow::Hidden);

        if let Some(tl_id) = tab.toplevel_id {
            let live_view = {
                let s = state.borrow();
                s.stage_views.get(&tl_id).cloned()
            };
            if let Some(view) = live_view {
                if let Some(parent) = view.parent()
                    && let Ok(prev_box) = parent.downcast::<gtk::Box>()
                {
                    prev_box.remove(&view);
                }
                view.set_corner_radius(if is_compact { 7.0 } else { 8.0 });
                view.reset_alloc_cache();
                if let Some(frame) = &tab.last_frame {
                    view.apply_frame(frame);
                }
                viewport.append(&view);
            } else {
                let wait_lbl = gtk::Label::new(Some(&format!("Connecting {}…", tab.short_label())));
                wait_lbl.add_css_class("pw-muted-text");
                wait_lbl.set_valign(gtk::Align::Center);
                wait_lbl.set_halign(gtk::Align::Center);
                wait_lbl.set_vexpand(true);
                viewport.append(&wait_lbl);
            }
        } else {
            let loading = gtk::Box::new(gtk::Orientation::Vertical, 10);
            loading.set_valign(gtk::Align::Center);
            loading.set_halign(gtk::Align::Center);
            loading.set_vexpand(true);

            let ico = make_app_icon_image(&tab.icon, if is_compact { 34 } else { 48 });
            loading.append(&ico);

            let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            row.set_halign(gtk::Align::Center);
            let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            dot.add_css_class("pw-led");
            dot.add_css_class("pw-led-working");
            dot.set_valign(gtk::Align::Center);
            let msg = gtk::Label::new(Some(&format!("Opening {}…", tab.short_label())));
            msg.add_css_class("pw-muted-text");
            row.append(&dot);
            row.append(&msg);
            loading.append(&row);

            let cancel_btn = make_link_button("Cancel");
            cancel_btn.set_halign(gtk::Align::Center);
            {
                let st_c = Rc::clone(state);
                let tid = tab.tab_id;
                let refresh = Rc::clone(&actions.refresh_app_stage);
                cancel_btn.connect_clicked(move |_| {
                    st_c.borrow_mut().app_stage.remove_tab(tid);
                    refresh();
                });
            }
            loading.append(&cancel_btn);
            viewport.append(&loading);
        }

        outer.append(&viewport);
        return outer.upcast();
    }

    // ------------------------------------------------------------------------
    // Mode 2: Add / Search picker (shown only when user clicks the + tile/btn)
    // ------------------------------------------------------------------------
    if show_picker {
        let body = gtk::Box::new(gtk::Orientation::Vertical, 6);
        body.add_css_class("pw-panel-body");
        if is_compact {
            body.add_css_class("pw-panel-body-compact");
        }
        body.set_vexpand(true);

        let top_row = gtk::Box::new(gtk::Orientation::Horizontal, 5);
        let back_btn = gtk::Button::new();
        back_btn.set_has_frame(false);
        back_btn.add_css_class("pw-stage-icon-btn");
        back_btn.set_tooltip_text(Some("Back to favorites"));
        back_btn.update_property(&[gtk::accessible::Property::Label("Back to favorites")]);
        let back_lbl = gtk::Label::new(Some("‹"));
        back_btn.set_child(Some(&back_lbl));
        {
            let st_c = Rc::clone(state);
            let refresh = Rc::clone(&actions.refresh_app_stage);
            back_btn.connect_clicked(move |_| {
                {
                    let mut s = st_c.borrow_mut();
                    s.app_stage.show_picker = false;
                    s.app_stage.show_home = true;
                }
                refresh();
            });
        }
        top_row.append(&back_btn);

        let search_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        search_row.add_css_class("pw-composer-row");
        search_row.set_hexpand(true);
        let search_ico = gtk::Image::from_icon_name("system-search-symbolic");
        search_ico.set_pixel_size(12);
        search_ico.add_css_class("pw-row-icon");
        search_ico.set_margin_start(2);
        let search_entry = gtk::Entry::new();
        search_entry.add_css_class("pw-chat-entry");
        if is_compact {
            search_entry.add_css_class("pw-chat-entry-compact");
        }
        search_entry.set_hexpand(true);
        search_entry.set_text(&query_initial);
        search_entry.set_placeholder_text(Some("Find app or command…"));
        search_row.append(&search_ico);
        search_row.append(&search_entry);
        top_row.append(&search_row);
        body.append(&top_row);

        let scroll = gtk::ScrolledWindow::new();
        scroll.set_vexpand(true);
        let list_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let fav_set: std::collections::HashSet<String> =
            fav_apps.iter().map(|a| a.desktop_id.clone()).collect();

        let populate_picker: Rc<dyn Fn(&str)> = {
            let lb = list_box.clone();
            let apps = all_apps.clone();
            let favs = fav_set.clone();
            let launch = Rc::clone(&launch_embedded);
            let toggle = Rc::clone(&toggle_favorite);
            Rc::new(move |raw_q: &str| {
                while let Some(c) = lb.first_child() {
                    lb.remove(&c);
                }
                let q = raw_q.trim().to_ascii_lowercase();
                let matches: Vec<_> = apps
                    .iter()
                    .filter(|a| {
                        let nl = a.name.to_ascii_lowercase();
                        !nl.contains("url handler")
                            && (q.is_empty()
                                || nl.contains(&q)
                                || a.slug.to_ascii_lowercase().contains(&q)
                                || a.wm_class.to_ascii_lowercase().contains(&q))
                    })
                    .take(if is_compact { 24 } else { 60 })
                    .collect();

                for app in matches {
                    let row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
                    let open_btn = gtk::Button::new();
                    open_btn.set_has_frame(false);
                    open_btn.add_css_class("pw-row-item");
                    open_btn.set_hexpand(true);
                    let inner = gtk::Box::new(gtk::Orientation::Horizontal, 7);
                    inner.append(&make_app_icon_image(&app.icon, 16));
                    let lbl = gtk::Label::new(Some(&app.name));
                    lbl.add_css_class("pw-body-text");
                    lbl.set_hexpand(true);
                    lbl.set_halign(gtk::Align::Start);
                    lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
                    inner.append(&lbl);
                    open_btn.set_child(Some(&inner));
                    {
                        let did = app.desktop_id.clone();
                        let name = app.name.clone();
                        let icon = app.icon.clone();
                        let slug = app.slug.clone();
                        let exec = app.exec.clone();
                        let lcb = Rc::clone(&launch);
                        open_btn.connect_clicked(move |_| {
                            lcb(
                                did.clone(),
                                name.clone(),
                                icon.clone(),
                                slug.clone(),
                                exec.clone(),
                            );
                        });
                    }

                    let is_pinned = favs.contains(&app.desktop_id);
                    let pin_btn =
                        gtk::Button::with_label(if is_pinned { "Pinned" } else { "+ Pin" });
                    pin_btn.set_has_frame(false);
                    pin_btn.add_css_class("pw-stage-pin-btn");
                    if is_pinned {
                        pin_btn.add_css_class("pw-stage-pin-btn-on");
                    }
                    {
                        let did = app.desktop_id.clone();
                        let tcb = Rc::clone(&toggle);
                        pin_btn.connect_clicked(move |_| tcb(did.clone()));
                    }

                    row.append(&open_btn);
                    row.append(&pin_btn);
                    lb.append(&row);
                }

                if !q.is_empty() {
                    let run_btn = gtk::Button::new();
                    run_btn.set_has_frame(false);
                    run_btn.add_css_class("pw-row-item");
                    let lbl = gtk::Label::new(Some(&format!("Run embedded: {}", raw_q.trim())));
                    lbl.add_css_class("pw-mono-accent");
                    lbl.set_halign(gtk::Align::Start);
                    run_btn.set_child(Some(&lbl));
                    let cmd_c = raw_q.trim().to_string();
                    let lcb = Rc::clone(&launch);
                    run_btn.connect_clicked(move |_| {
                        lcb(
                            String::new(),
                            cmd_c.clone(),
                            String::new(),
                            cmd_c.clone(),
                            cmd_c.clone(),
                        );
                    });
                    lb.append(&run_btn);
                }
            })
        };

        populate_picker(&query_initial);
        {
            let st_c = Rc::clone(state);
            let pop = Rc::clone(&populate_picker);
            search_entry.connect_changed(move |e| {
                let txt = e.text().to_string();
                st_c.borrow_mut().app_stage.search_query = txt.clone();
                pop(&txt);
            });
        }
        {
            let apps_act = all_apps;
            let lcb = Rc::clone(&launch_embedded);
            search_entry.connect_activate(move |e| {
                let raw = e.text().trim().to_string();
                if raw.is_empty() {
                    return;
                }
                let q = raw.to_ascii_lowercase();
                if let Some(first) = apps_act.iter().find(|a| {
                    a.name.to_ascii_lowercase().contains(&q)
                        || a.slug.to_ascii_lowercase().contains(&q)
                }) {
                    lcb(
                        first.desktop_id.clone(),
                        first.name.clone(),
                        first.icon.clone(),
                        first.slug.clone(),
                        first.exec.clone(),
                    );
                } else {
                    lcb(String::new(), raw.clone(), String::new(), raw.clone(), raw);
                }
            });
        }
        scroll.set_child(Some(&list_box));
        body.append(&scroll);
        outer.append(&body);
        return outer.upcast();
    }

    // ------------------------------------------------------------------------
    // Mode 3: Clean Favorite Apps Dock / Home Screen Grid (default state!)
    // ------------------------------------------------------------------------
    let home = gtk::Box::new(gtk::Orientation::Vertical, 6);
    home.add_css_class("pw-stage-home");
    home.set_vexpand(true);
    home.set_hexpand(true);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    scroll.set_vexpand(true);
    scroll.set_hexpand(true);

    let center = gtk::Box::new(gtk::Orientation::Vertical, 0);
    center.set_valign(gtk::Align::Center);
    center.set_halign(gtk::Align::Center);
    center.set_vexpand(true);

    let grid = gtk::FlowBox::new();
    grid.add_css_class("pw-stage-fav-grid");
    grid.set_selection_mode(gtk::SelectionMode::None);
    grid.set_homogeneous(true);
    grid.set_row_spacing(if is_compact { 8 } else { 14 });
    grid.set_column_spacing(if is_compact { 8 } else { 14 });
    grid.set_min_children_per_line(if is_compact { 3 } else { 4 });
    grid.set_max_children_per_line(if is_compact { 4 } else { 6 });
    grid.set_halign(gtk::Align::Center);
    grid.set_valign(gtk::Align::Center);

    let icon_px = if is_compact { 30 } else { 44 };
    for app in &fav_apps {
        let is_running = tabs.iter().any(|t| t.desktop_id == app.desktop_id);

        let tile_overlay = gtk::Overlay::new();
        tile_overlay.add_css_class("pw-stage-fav-wrap");

        let tile_btn = gtk::Button::new();
        tile_btn.set_has_frame(false);
        tile_btn.add_css_class("pw-stage-fav-tile");
        if is_compact {
            tile_btn.add_css_class("pw-stage-fav-tile-compact");
        }
        if is_running {
            tile_btn.add_css_class("pw-stage-fav-tile-running");
        }
        tile_btn.set_tooltip_text(Some(&app.name));

        let col = gtk::Box::new(gtk::Orientation::Vertical, if is_compact { 4 } else { 6 });
        col.set_halign(gtk::Align::Center);
        col.set_valign(gtk::Align::Center);
        col.append(&make_app_icon_image(&app.icon, icon_px));

        let short_name: String = app
            .name
            .replace(" 4.2 LTS", "")
            .replace("Google ", "")
            .replace(" IDE", "");
        let name_lbl = gtk::Label::new(Some(&short_name));
        name_lbl.add_css_class("pw-stage-fav-label");
        name_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
        name_lbl.set_max_width_chars(10);
        name_lbl.set_justify(gtk::Justification::Center);
        col.append(&name_lbl);

        let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        dot.add_css_class("pw-stage-running-dot");
        dot.set_halign(gtk::Align::Center);
        dot.set_opacity(if is_running { 1.0 } else { 0.0 });
        col.append(&dot);

        tile_btn.set_child(Some(&col));
        {
            let did = app.desktop_id.clone();
            let name = app.name.clone();
            let icon = app.icon.clone();
            let slug = app.slug.clone();
            let exec = app.exec.clone();
            let lcb = Rc::clone(&launch_embedded);
            tile_btn.connect_clicked(move |_| {
                lcb(
                    did.clone(),
                    name.clone(),
                    icon.clone(),
                    slug.clone(),
                    exec.clone(),
                );
            });
        }
        tile_overlay.set_child(Some(&tile_btn));

        // Subtle unpin button shown on tile hover
        let unpin_btn = gtk::Button::new();
        unpin_btn.set_has_frame(false);
        unpin_btn.add_css_class("pw-stage-fav-unpin");
        unpin_btn.set_halign(gtk::Align::End);
        unpin_btn.set_valign(gtk::Align::Start);
        unpin_btn.set_tooltip_text(Some("Unpin from favorites"));
        unpin_btn.update_property(&[gtk::accessible::Property::Label(&format!(
            "Unpin {}",
            app.name
        ))]);
        let x_ico = gtk::Image::from_icon_name("window-close-symbolic");
        x_ico.set_pixel_size(9);
        unpin_btn.set_child(Some(&x_ico));
        {
            let did = app.desktop_id.clone();
            let tcb = Rc::clone(&toggle_favorite);
            unpin_btn.connect_clicked(move |_| tcb(did.clone()));
        }
        tile_overlay.add_overlay(&unpin_btn);

        grid.insert(&tile_overlay, -1);
    }

    // Minimal + tile to add/search more apps
    let add_btn = gtk::Button::new();
    add_btn.set_has_frame(false);
    add_btn.add_css_class("pw-stage-fav-tile");
    add_btn.add_css_class("pw-stage-fav-add");
    if is_compact {
        add_btn.add_css_class("pw-stage-fav-tile-compact");
    }
    add_btn.set_tooltip_text(Some("Add favorite or open any app"));
    let add_col = gtk::Box::new(gtk::Orientation::Vertical, if is_compact { 4 } else { 6 });
    add_col.set_halign(gtk::Align::Center);
    add_col.set_valign(gtk::Align::Center);
    let add_ico = gtk::Image::from_icon_name("list-add-symbolic");
    add_ico.set_pixel_size(if is_compact { 22 } else { 28 });
    add_ico.add_css_class("pw-stage-fav-add-icon");
    let add_lbl = gtk::Label::new(Some("Add"));
    add_lbl.add_css_class("pw-stage-fav-label");
    add_col.append(&add_ico);
    add_col.append(&add_lbl);
    add_btn.set_child(Some(&add_col));
    {
        let st_c = Rc::clone(state);
        let refresh = Rc::clone(&actions.refresh_app_stage);
        add_btn.connect_clicked(move |_| {
            {
                let mut s = st_c.borrow_mut();
                s.app_stage.show_picker = true;
                s.app_stage.show_home = false;
            }
            refresh();
        });
    }
    grid.insert(&add_btn, -1);

    center.append(&grid);
    scroll.set_child(Some(&center));
    home.append(&scroll);

    if let Some(err_txt) = status_msg.or(server_err) {
        let banner = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        banner.add_css_class("pw-stage-status");
        banner.set_margin_start(8);
        banner.set_margin_end(8);
        banner.set_margin_bottom(6);
        let msg = gtk::Label::new(Some(&err_txt));
        msg.add_css_class("pw-mono");
        msg.set_hexpand(true);
        msg.set_halign(gtk::Align::Start);
        msg.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let ok_btn = make_link_button("Dismiss");
        {
            let st_c = Rc::clone(state);
            let refresh = Rc::clone(&actions.refresh_app_stage);
            ok_btn.connect_clicked(move |_| {
                let mut s = st_c.borrow_mut();
                s.app_stage.status_message = None;
                s.app_stage.server_error = None;
                drop(s);
                refresh();
            });
        }
        banner.append(&msg);
        banner.append(&ok_btn);
        home.append(&banner);
    }

    outer.append(&home);
    outer.upcast()
}

fn worker_dot_css(status: crate::model::WorkerLifecycle) -> &'static str {
    use crate::model::WorkerLifecycle;
    match status {
        WorkerLifecycle::PendingSetup => "pw-worker-dot-pending",
        WorkerLifecycle::Idle => "pw-worker-dot-idle",
        WorkerLifecycle::Working => "pw-worker-dot-working",
        WorkerLifecycle::Done => "pw-worker-dot-done",
        WorkerLifecycle::Blocked | WorkerLifecycle::Quota | WorkerLifecycle::Error => {
            "pw-worker-dot-alert"
        }
    }
}

fn open_worker_peek_window(
    worker_id: String,
    worker_name: String,
    state: SharedState,
    refresh: Rc<dyn Fn()>,
) {
    let win = gtk::Window::builder()
        .title(format!("Peek · {worker_name} ({worker_id})"))
        .default_width(680)
        .default_height(420)
        .build();

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    bar.add_css_class("pw-workers-bar");

    let title = gtk::Label::new(Some(&format!("{worker_name} · live headless output")));
    title.add_css_class("pw-worker-name");
    title.set_hexpand(true);
    title.set_halign(gtk::Align::Start);

    let int_btn = gtk::Button::with_label("Ctrl+C");
    int_btn.set_has_frame(false);
    int_btn.add_css_class("pw-worker-mini-btn");
    {
        let st = Rc::clone(&state);
        let wid = worker_id.clone();
        int_btn.connect_clicked(move |_| {
            if let Some(sess) = st.borrow().worker_sessions.get(&wid) {
                sess.send_ctrl_c();
            }
        });
    }

    let restart_btn = gtk::Button::with_label("Restart");
    restart_btn.set_has_frame(false);
    restart_btn.add_css_class("pw-worker-mini-btn");
    {
        let st = Rc::clone(&state);
        let wid = worker_id.clone();
        let ref_cb = Rc::clone(&refresh);
        restart_btn.connect_clicked(move |_| {
            {
                let mut s = st.borrow_mut();
                let bin_path = std::env::current_exe()
                    .unwrap_or_else(|_| std::path::PathBuf::from("productivity-workspace"));
                let worker_opt = s.active_ws().find_worker(&wid).cloned();
                let ws_snap = s.active_ws().clone();
                let flags = s.active_ws().worker_cli_flags.clone();
                if let Some(worker) = worker_opt
                    && let Some(sess) = s.worker_sessions.get_mut(&wid)
                {
                    let _ = sess.restart_shell();
                    if worker.is_configured() {
                        let _ = sess.launch_configured(&worker, &ws_snap, &bin_path, &flags);
                    }
                }
            }
            ref_cb();
        });
    }

    let close_btn = gtk::Button::with_label("Close");
    close_btn.set_has_frame(false);
    close_btn.add_css_class("pw-worker-mini-btn");
    {
        let w_c = win.clone();
        close_btn.connect_clicked(move |_| w_c.close());
    }

    bar.append(&title);
    bar.append(&int_btn);
    bar.append(&restart_btn);
    bar.append(&close_btn);
    root.append(&bar);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);
    let tv = gtk::TextView::new();
    tv.set_editable(false);
    tv.set_cursor_visible(false);
    tv.set_monospace(true);
    tv.set_wrap_mode(gtk::WrapMode::Char);
    tv.add_css_class("pw-worker-peek-view");
    let buf = tv.buffer();

    let read_tail = |st: &SharedState, wid: &str| -> String {
        let s = st.borrow();
        if let Some(sess) = s.worker_sessions.get(wid) {
            let txt = sess.read_screen_text(180);
            if txt.trim().is_empty() {
                "(no output yet — waiting for CLI)".to_string()
            } else {
                txt
            }
        } else {
            "(headless process not started yet — waiting for Leader setup)".to_string()
        }
    };
    buf.set_text(&read_tail(&state, &worker_id));
    scroll.set_child(Some(&tv));
    root.append(&scroll);
    win.set_child(Some(&root));

    let alive = Rc::new(std::cell::Cell::new(true));
    {
        let a = Rc::clone(&alive);
        win.connect_close_request(move |_| {
            a.set(false);
            gtk::glib::Propagation::Proceed
        });
    }
    {
        let st_t = Rc::clone(&state);
        let wid_t = worker_id;
        let buf_t = buf;
        let alive_t = Rc::clone(&alive);
        gtk::glib::timeout_add_local(std::time::Duration::from_millis(600), move || {
            if !alive_t.get() {
                return gtk::glib::ControlFlow::Break;
            }
            let s = st_t.borrow();
            let txt = if let Some(sess) = s.worker_sessions.get(&wid_t) {
                let raw = sess.read_screen_text(180);
                if raw.trim().is_empty() {
                    "(no output yet — waiting for CLI)".to_string()
                } else {
                    raw
                }
            } else {
                "(headless process not started yet — waiting for Leader setup)".to_string()
            };
            buf_t.set_text(&txt);
            gtk::glib::ControlFlow::Continue
        });
    }

    win.present();
}

fn build_workers_board_body(
    mode: ViewMode,
    state: &SharedState,
    actions: &AppActions,
) -> gtk::Widget {
    use crate::model::{WorkerCreator, WorkerLifecycle};
    let is_compact = mode == ViewMode::Compact;
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    outer.set_vexpand(true);
    outer.set_hexpand(true);

    let (workers, auto_mode, add_open, leader_live) = {
        let s = state.borrow();
        let ws = s.active_ws();
        (
            ws.workers.clone(),
            ws.auto_worker_mode,
            s.worker_add_open,
            s.is_leader_live(),
        )
    };

    // Slim header toolbar: count + Auto toggle + Add button
    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    bar.add_css_class("pw-workers-bar");

    let count_txt = if workers.len() == 1 {
        "1 worker".to_string()
    } else {
        format!("{} workers", workers.len())
    };
    let count_lbl = gtk::Label::new(Some(&count_txt));
    count_lbl.add_css_class("pw-workers-count");
    count_lbl.set_hexpand(true);
    count_lbl.set_halign(gtk::Align::Start);

    let auto_btn = gtk::Button::with_label(if auto_mode { "Auto ON" } else { "Auto" });
    auto_btn.set_has_frame(false);
    auto_btn.add_css_class("pw-workers-auto-pill");
    if auto_mode {
        auto_btn.add_css_class("pw-workers-auto-on");
    }
    auto_btn.set_tooltip_text(Some(
        "Allow Leader to create named workers automatically (Leader still asks you once for CLI + model)",
    ));
    {
        let st_c = Rc::clone(state);
        let save = Rc::clone(&actions.schedule_autosave);
        let ref_w = Rc::clone(&actions.refresh_workers);
        auto_btn.connect_clicked(move |_| {
            {
                let mut s = st_c.borrow_mut();
                let next = !s.active_ws().auto_worker_mode;
                s.active_ws_mut().auto_worker_mode = next;
                let msg = format!(
                    "[PF] Auto-worker mode is now {}.{}",
                    if next { "ON" } else { "OFF" },
                    if next {
                        " You may add named workers via worker-add, but still ask the user once for each new worker's CLI and model before worker-setup."
                    } else {
                        ""
                    }
                );
                if s.is_leader_live() {
                    let leader = s.session(Role::Leader).clone();
                    drop(s);
                    leader.send_input(&msg, true);
                }
            }
            save();
            ref_w();
        });
    }

    let add_btn = gtk::Button::with_label("+ Add");
    add_btn.set_has_frame(false);
    add_btn.add_css_class("pw-workers-add-btn");
    add_btn.set_tooltip_text(Some(
        "Add a worker by name — Leader configures CLI, model, and rules",
    ));
    {
        let st_c = Rc::clone(state);
        let ref_w = Rc::clone(&actions.refresh_workers);
        add_btn.connect_clicked(move |_| {
            let mut s = st_c.borrow_mut();
            s.worker_add_open = !s.worker_add_open;
            drop(s);
            ref_w();
        });
    }

    bar.append(&count_lbl);
    bar.append(&auto_btn);
    bar.append(&add_btn);
    outer.append(&bar);

    // Inline single-field Add Worker row (Name ONLY — Leader asks CLI/model/rules in chat!)
    if add_open {
        let add_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        add_row.add_css_class("pw-workers-add-row");

        let name_entry = gtk::Entry::new();
        name_entry.add_css_class("pw-chat-entry");
        name_entry.set_hexpand(true);
        name_entry.set_placeholder_text(Some("Worker name… (e.g. Nova)"));

        let submit_btn = gtk::Button::with_label("Add");
        submit_btn.set_has_frame(false);
        submit_btn.add_css_class("pw-workers-add-btn");

        let commit_add: Rc<dyn Fn(&gtk::Entry)> = {
            let st_c = Rc::clone(state);
            let ref_w = Rc::clone(&actions.refresh_workers);
            let sync_log = Rc::clone(&actions.sync_work_log);
            let save = Rc::clone(&actions.schedule_autosave);
            Rc::new(move |entry: &gtk::Entry| {
                let raw = entry.text().trim().to_string();
                if raw.is_empty() {
                    return;
                }
                let bin_path = std::env::current_exe()
                    .unwrap_or_else(|_| std::path::PathBuf::from("productivity-workspace"));
                let (leader_opt, prompt) = {
                    let mut s = st_c.borrow_mut();
                    let rec = s
                        .active_ws_mut()
                        .add_worker(raw.clone(), WorkerCreator::User);
                    s.worker_add_open = false;
                    let eid = format!("evt-worker-add-{}", s.active_ws().events.len() + 1);
                    let worker_name = rec.name.clone();
                    let worker_id = rec.id.clone();
                    let summary =
                        format!("Added worker {worker_name} ({worker_id}) — awaiting Leader setup");
                    s.active_ws_mut().push_event_dedup(Event {
                        event_id: eid,
                        request_id: format!("req-setup-{worker_id}"),
                        from_panel_id: Some("main-worker".to_string()),
                        to_panel_id: Some("leader".to_string()),
                        connection_id: None,
                        from_label: "Workers".to_string(),
                        to_label: "Leader".to_string(),
                        kind: EventKind::Requested,
                        summary,
                        timestamp: local_hhmm_now(),
                        source: "local".to_string(),
                        artifact_ids: Vec::new(),
                        action_used: None,
                    });
                    s.emit_beam("main-worker", "leader", SignalTone::Call);
                    s.emit_beam_delayed("leader", "work-log", SignalTone::Info, 0.25);
                    let prompt = crate::workers::build_worker_onboarding_prompt(&rec, &bin_path);
                    let leader = s.is_leader_live().then(|| s.session(Role::Leader).clone());
                    if leader.is_none()
                        && let Some(w) = s.active_ws_mut().find_worker_mut(&worker_id)
                    {
                        w.status_note = Some("Start Leader to finish setup".to_string());
                    }
                    (leader, prompt)
                };
                if let Some(leader) = leader_opt {
                    leader.send_input(&prompt, true);
                }
                save();
                ref_w();
                sync_log();
            })
        };

        {
            let cb = Rc::clone(&commit_add);
            name_entry.connect_activate(move |e| cb(e));
        }
        {
            let cb = Rc::clone(&commit_add);
            let e_c = name_entry.clone();
            submit_btn.connect_clicked(move |_| cb(&e_c));
        }

        add_row.append(&name_entry);
        add_row.append(&submit_btn);
        outer.append(&add_row);
        let e_focus = name_entry.clone();
        gtk::glib::idle_add_local_once(move || {
            let _ = e_focus.grab_focus();
        });
    }

    if workers.is_empty() {
        let empty = gtk::Box::new(gtk::Orientation::Vertical, 8);
        empty.set_valign(gtk::Align::Center);
        empty.set_halign(gtk::Align::Center);
        empty.set_vexpand(true);
        empty.set_margin_start(16);
        empty.set_margin_end(16);

        let title = gtk::Label::new(Some("No workers yet"));
        title.add_css_class("pw-worker-name");
        let hint = gtk::Label::new(Some(
            "Click + Add with just a name.\nLeader asks which CLI, model, and rules to use.",
        ));
        hint.add_css_class("pw-muted-text");
        hint.set_justify(gtk::Justification::Center);
        hint.set_wrap(true);

        let cta = gtk::Button::with_label("+ Add worker");
        cta.set_has_frame(false);
        cta.add_css_class("pw-workers-add-btn");
        cta.set_halign(gtk::Align::Center);
        {
            let st_c = Rc::clone(state);
            let ref_w = Rc::clone(&actions.refresh_workers);
            cta.connect_clicked(move |_| {
                st_c.borrow_mut().worker_add_open = true;
                ref_w();
            });
        }

        empty.append(&title);
        empty.append(&hint);
        empty.append(&cta);
        outer.append(&empty);
    } else {
        let scroll = gtk::ScrolledWindow::new();
        scroll.set_vexpand(true);
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);

        let list = gtk::Box::new(gtk::Orientation::Vertical, 7);
        list.set_margin_top(8);
        list.set_margin_bottom(8);
        list.set_margin_start(8);
        list.set_margin_end(8);

        for w in &workers {
            let tile = gtk::Box::new(gtk::Orientation::Vertical, 5);
            tile.add_css_class("pw-worker-tile");
            match w.status {
                WorkerLifecycle::Working => tile.add_css_class("pw-worker-tile-working"),
                WorkerLifecycle::Blocked | WorkerLifecycle::Quota | WorkerLifecycle::Error => {
                    tile.add_css_class("pw-worker-tile-alert")
                }
                _ => {}
            }

            // Header row: status dot + Name + done pill + Expand/Peek/Remove
            let hdr = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            dot.add_css_class("pw-worker-status-dot");
            dot.add_css_class(worker_dot_css(w.status));
            dot.set_valign(gtk::Align::Center);
            dot.set_tooltip_text(Some(w.status.label()));

            let name_lbl = gtk::Label::new(Some(&w.name));
            name_lbl.add_css_class("pw-worker-name");
            name_lbl.set_halign(gtk::Align::Start);
            name_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
            name_lbl.set_hexpand(true);

            hdr.append(&dot);
            hdr.append(&name_lbl);

            let done_n = w.done_count();
            if done_n > 0 {
                let dp = gtk::Label::new(Some(&format!("{done_n} done")));
                dp.add_css_class("pw-worker-done-pill");
                hdr.append(&dp);
            }

            let expand_btn = gtk::Button::with_label(if w.expanded { "▾" } else { "▸" });
            expand_btn.set_has_frame(false);
            expand_btn.add_css_class("pw-worker-mini-btn");
            expand_btn.set_tooltip_text(Some("Show assigned & completed tasks"));
            {
                let st_c = Rc::clone(state);
                let wid = w.id.clone();
                let save = Rc::clone(&actions.schedule_autosave);
                let ref_w = Rc::clone(&actions.refresh_workers);
                expand_btn.connect_clicked(move |_| {
                    if let Some(wr) = st_c.borrow_mut().active_ws_mut().find_worker_mut(&wid) {
                        wr.expanded = !wr.expanded;
                    }
                    save();
                    ref_w();
                });
            }
            hdr.append(&expand_btn);

            let peek_btn = gtk::Button::with_label("Peek");
            peek_btn.set_has_frame(false);
            peek_btn.add_css_class("pw-worker-mini-btn");
            peek_btn.set_tooltip_text(Some("Open live read-only output log"));
            {
                let st_c = Rc::clone(state);
                let wid = w.id.clone();
                let wname = w.name.clone();
                let ref_w = Rc::clone(&actions.refresh_workers);
                peek_btn.connect_clicked(move |_| {
                    open_worker_peek_window(
                        wid.clone(),
                        wname.clone(),
                        Rc::clone(&st_c),
                        Rc::clone(&ref_w),
                    );
                });
            }
            hdr.append(&peek_btn);

            let rm_btn = gtk::Button::with_label("×");
            rm_btn.set_has_frame(false);
            rm_btn.add_css_class("pw-worker-mini-btn");
            rm_btn.set_tooltip_text(Some("Stop and remove worker"));
            {
                let st_c = Rc::clone(state);
                let wid = w.id.clone();
                let save = Rc::clone(&actions.schedule_autosave);
                let ref_w = Rc::clone(&actions.refresh_workers);
                rm_btn.connect_clicked(move |_| {
                    {
                        let mut s = st_c.borrow_mut();
                        if let Some(mut sess) = s.worker_sessions.remove(&wid) {
                            sess.shutdown();
                        }
                        s.worker_alert_dedup.remove(&wid);
                        s.active_ws_mut().remove_worker(&wid);
                    }
                    save();
                    ref_w();
                });
            }
            hdr.append(&rm_btn);
            tile.append(&hdr);

            // Backend pill / status note
            let sub_txt = if !w.is_configured() {
                if leader_live {
                    "Waiting for Leader setup (answer in Leader chat)".to_string()
                } else {
                    "Start Leader to configure CLI & model".to_string()
                }
            } else if let Some(note) = w.status_note.as_deref().filter(|s| !s.trim().is_empty()) {
                format!("{} · {note}", w.backend_pill())
            } else {
                format!("{} · {}", w.backend_pill(), w.status.label())
            };
            let sub_lbl = gtk::Label::new(Some(&sub_txt));
            sub_lbl.add_css_class("pw-worker-backend");
            sub_lbl.set_halign(gtk::Align::Start);
            sub_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
            tile.append(&sub_lbl);

            // Current brief preview (compact, crisp)
            if let Some(active) = w.active_task() {
                let brief_lbl = gtk::Label::new(Some(&active.brief));
                brief_lbl.add_css_class("pw-worker-brief");
                brief_lbl.set_halign(gtk::Align::Start);
                brief_lbl.set_wrap(true);
                brief_lbl.set_lines(2);
                brief_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
                tile.append(&brief_lbl);
            } else if w.is_configured() && !w.expanded {
                let idle_lbl = gtk::Label::new(Some("Ready for work"));
                idle_lbl.add_css_class("pw-muted-text");
                idle_lbl.set_halign(gtk::Align::Start);
                tile.append(&idle_lbl);
            }

            // Expanded task board & rules (or always shown in Focus mode)
            if w.expanded || !is_compact {
                if !w.rules.is_empty() {
                    let r_lbl = gtk::Label::new(Some(&format!("Rules: {}", w.rules.join(" · "))));
                    r_lbl.add_css_class("pw-worker-backend");
                    r_lbl.set_halign(gtk::Align::Start);
                    r_lbl.set_wrap(true);
                    tile.append(&r_lbl);
                }
                if w.tasks.is_empty() {
                    let t_empty = gtk::Label::new(Some("No tasks assigned yet."));
                    t_empty.add_css_class("pw-muted-text");
                    t_empty.set_halign(gtk::Align::Start);
                    tile.append(&t_empty);
                } else {
                    for task in w.tasks.iter().rev().take(if is_compact { 6 } else { 30 }) {
                        let trow = gtk::Box::new(gtk::Orientation::Horizontal, 6);
                        trow.add_css_class("pw-worker-task-row");
                        let badge = gtk::Label::new(Some(task.state.label()));
                        badge.add_css_class("pw-mono");
                        badge.set_valign(gtk::Align::Start);
                        let body = gtk::Box::new(gtk::Orientation::Vertical, 2);
                        body.set_hexpand(true);
                        let tb = gtk::Label::new(Some(&task.brief));
                        tb.add_css_class("pw-worker-brief");
                        tb.set_halign(gtk::Align::Start);
                        tb.set_wrap(true);
                        body.append(&tb);
                        if let Some(sum) = task.summary.as_deref().filter(|s| !s.trim().is_empty())
                        {
                            let sl = gtk::Label::new(Some(sum));
                            sl.add_css_class("pw-muted-text");
                            sl.set_halign(gtk::Align::Start);
                            sl.set_wrap(true);
                            body.append(&sl);
                        }
                        let ts = gtk::Label::new(Some(
                            task.completed_at.as_deref().unwrap_or(&task.created_at),
                        ));
                        ts.add_css_class("pw-mono");
                        ts.set_valign(gtk::Align::Start);
                        trow.append(&badge);
                        trow.append(&body);
                        trow.append(&ts);
                        tile.append(&trow);
                    }
                }
            }

            list.append(&tile);
        }

        scroll.set_child(Some(&list));
        outer.append(&scroll);
    }

    if is_compact {
        let focus_btn = make_link_button("Focus");
        let focus_cb = Rc::clone(&actions.focus_panel);
        focus_btn.connect_clicked(move |_| focus_cb("main-worker".to_string()));
        let hint_lbl = gtk::Label::new(Some(if leader_live {
            "Leader ready"
        } else {
            "Headless"
        }));
        hint_lbl.add_css_class("pw-mono");
        let footer = make_footer_bar(Some(hint_lbl.upcast()), Some(focus_btn.upcast()));
        footer.add_css_class("pw-panel-footer-compact");
        outer.append(&footer);
    }

    outer.upcast()
}

/// Shared Chrome-style top tab strip (`[ ● Leader ] [ ◈ ChatGPT ] [ + ]   [ Auto ] [ Fwd ]`).
/// Mounted directly inside the `Leader` card's single top header bar in board view (`inline=true`)
/// and at the top of the body in Focus view (`inline=false`).
pub fn build_leader_tab_bar(inline: bool, state: &SharedState, actions: &AppActions) -> gtk::Box {
    let (
        tabs,
        active_tab_id,
        auto_mode,
        auto_fwd,
        max_rounds,
        rounds_used,
        boss_busy,
        show_picker,
        leader_css_state,
    ) = {
        let s = state.borrow();
        let ws = s.active_ws();
        let tabs = if ws.leader_tabs.is_empty() {
            crate::model::default_leader_tabs()
        } else {
            ws.leader_tabs.clone()
        };
        let active_id = ws
            .leader_active_tab_id
            .clone()
            .filter(|id| tabs.iter().any(|t| t.id == *id))
            .unwrap_or_else(|| tabs[0].id.clone());
        let leader_dot = match s.turn_state(Role::Leader).state {
            crate::harness_layer::AgentTurnState::Working => "pw-led-working",
            crate::harness_layer::AgentTurnState::Blocked => "pw-led-blocked",
            crate::harness_layer::AgentTurnState::RateLimited => "pw-led-quota",
            _ if s.is_leader_live() => "pw-led-live",
            _ => "pw-led-idle",
        };
        (
            tabs,
            active_id,
            ws.boss_auto_mode,
            ws.boss_auto_forward_direct,
            ws.boss_max_rounds.max(1),
            s.boss_rounds_used,
            s.boss_busy,
            s.boss_show_picker,
            leader_dot,
        )
    };

    let active_tab = tabs
        .iter()
        .find(|t| t.id == active_tab_id)
        .cloned()
        .unwrap_or_else(|| tabs[0].clone());

    let bar = gtk::Box::new(gtk::Orientation::Horizontal, 3);
    bar.add_css_class("pw-leader-tabbar");
    if inline {
        bar.add_css_class("pw-leader-tabbar-inline");
        bar.set_hexpand(true);
    }

    let tabs_scroll = gtk::ScrolledWindow::new();
    tabs_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
    tabs_scroll.set_hexpand(true);
    let tabs_row = gtk::Box::new(gtk::Orientation::Horizontal, 3);
    tabs_row.set_valign(gtk::Align::End);

    for tab in &tabs {
        let is_active = tab.id == active_tab.id;
        let pill = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        pill.add_css_class("pw-leader-tab");
        if is_active {
            pill.add_css_class("pw-leader-tab-active");
        }

        let sel_btn = gtk::Button::new();
        sel_btn.set_has_frame(false);
        sel_btn.add_css_class("pw-leader-tab-btn");
        let inner = gtk::Box::new(gtk::Orientation::Horizontal, 5);
        if tab.kind == LeaderTabKind::Cli {
            let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            dot.add_css_class("pw-led");
            dot.add_css_class(leader_css_state);
            dot.set_valign(gtk::Align::Center);
            inner.append(&dot);
        }
        let sel_lbl = match tab.kind {
            LeaderTabKind::Cli => tab.label.clone(),
            LeaderTabKind::Boss => format!("◈ {}", tab.label),
        };
        let lbl = gtk::Label::new(Some(&sel_lbl));
        lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
        lbl.set_max_width_chars(12);
        inner.append(&lbl);
        sel_btn.set_child(Some(&inner));
        sel_btn.update_property(&[gtk::accessible::Property::Label(&format!(
            "Leader tab: {}",
            tab.label
        ))]);
        {
            let st_c = Rc::clone(state);
            let tid = tab.id.clone();
            let refresh_l = Rc::clone(&actions.refresh_leader);
            let save = Rc::clone(&actions.schedule_autosave);
            sel_btn.connect_clicked(move |_| {
                {
                    let mut s = st_c.borrow_mut();
                    s.active_ws_mut().leader_active_tab_id = Some(tid.clone());
                    s.boss_show_picker = false;
                    s.app_stage.last_boss_sent_size = None;
                }
                save();
                refresh_l();
            });
        }
        pill.append(&sel_btn);

        // Allow closing extra Boss tabs (keep primary CLI tab and at least one Boss tab)
        if tab.kind == LeaderTabKind::Boss
            && tabs
                .iter()
                .filter(|t| t.kind == LeaderTabKind::Boss)
                .count()
                > 1
        {
            let x_btn = gtk::Button::new();
            x_btn.set_has_frame(false);
            x_btn.add_css_class("pw-stage-tab-x");
            x_btn.set_tooltip_text(Some("Close tab"));
            let x_ico = gtk::Image::from_icon_name("window-close-symbolic");
            x_ico.set_pixel_size(9);
            x_btn.set_child(Some(&x_ico));
            let st_x = Rc::clone(state);
            let tid_x = tab.id.clone();
            let refresh_l = Rc::clone(&actions.refresh_leader);
            let save = Rc::clone(&actions.schedule_autosave);
            x_btn.connect_clicked(move |_| {
                {
                    let mut s = st_x.borrow_mut();
                    for removed in s.app_stage.remove_boss_tab(&tid_x) {
                        if let Some(tl) = removed.toplevel_id {
                            s.stage_views.remove(&tl);
                        }
                    }
                    s.active_ws_mut().leader_tabs.retain(|t| t.id != tid_x);
                    if s.active_ws().leader_active_tab_id.as_deref() == Some(tid_x.as_str()) {
                        s.active_ws_mut().leader_active_tab_id = Some("leader-cli".to_string());
                    }
                }
                save();
                refresh_l();
            });
            pill.append(&x_btn);
        }

        tabs_row.append(&pill);
    }

    // + button toggles preset Web AI URL picker
    let plus_btn = gtk::Button::new();
    plus_btn.set_has_frame(false);
    plus_btn.add_css_class("pw-leader-plus-btn");
    plus_btn.set_tooltip_text(Some("Open Web AI site in Boss tab"));
    plus_btn.update_property(&[gtk::accessible::Property::Label("Add Boss Web AI tab")]);
    let plus_lbl = gtk::Label::new(Some(if show_picker { "×" } else { "+" }));
    plus_btn.set_child(Some(&plus_lbl));
    {
        let st_p = Rc::clone(state);
        let refresh_l = Rc::clone(&actions.refresh_leader);
        plus_btn.connect_clicked(move |_| {
            let mut s = st_p.borrow_mut();
            s.boss_show_picker = !s.boss_show_picker;
            drop(s);
            refresh_l();
        });
    }
    tabs_row.append(&plus_btn);

    tabs_scroll.set_child(Some(&tabs_row));
    bar.append(&tabs_scroll);

    // Right side: Auto toggle or live Stop button
    if boss_busy {
        let stop_btn = gtk::Button::with_label(&format!("Stop ({rounds_used}/{max_rounds})"));
        stop_btn.set_has_frame(false);
        stop_btn.add_css_class("pw-boss-stop-btn");
        stop_btn.set_valign(gtk::Align::Center);
        let st_s = Rc::clone(state);
        let refresh_l = Rc::clone(&actions.refresh_leader);
        stop_btn.connect_clicked(move |_| {
            {
                let mut s = st_s.borrow_mut();
                s.boss_cancel
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                s.boss_rounds_used = 0;
                s.boss_last_status = Some("Stopped".to_string());
            }
            refresh_l();
        });
        bar.append(&stop_btn);
    } else {
        let auto_lbl = if auto_mode {
            if rounds_used > 0 {
                format!("Auto {rounds_used}/{max_rounds}")
            } else {
                "Auto".to_string()
            }
        } else {
            "Paused".to_string()
        };
        let auto_btn = gtk::Button::with_label(&auto_lbl);
        auto_btn.set_has_frame(false);
        auto_btn.add_css_class("pw-workers-auto-pill");
        if auto_mode {
            auto_btn.add_css_class("pw-workers-auto-on");
        }
        auto_btn.set_valign(gtk::Align::Center);
        auto_btn.set_tooltip_text(Some(
            "Auto ON: Leader talks to Boss automatically without click-to-send (capped rounds)",
        ));
        {
            let st_a = Rc::clone(state);
            let save = Rc::clone(&actions.schedule_autosave);
            let refresh_l = Rc::clone(&actions.refresh_leader);
            auto_btn.connect_clicked(move |_| {
                {
                    let mut s = st_a.borrow_mut();
                    let next = !s.active_ws().boss_auto_mode;
                    s.active_ws_mut().boss_auto_mode = next;
                    if next {
                        s.boss_rounds_used = 0;
                    }
                }
                save();
                refresh_l();
            });
        }
        bar.append(&auto_btn);
    }

    // Small direct-chat forward toggle
    let fwd_btn = gtk::Button::with_label("Fwd");
    fwd_btn.set_has_frame(false);
    fwd_btn.add_css_class("pw-worker-mini-btn");
    if auto_fwd {
        fwd_btn.add_css_class("pw-workers-auto-on");
    }
    fwd_btn.set_valign(gtk::Align::Center);
    fwd_btn.set_tooltip_text(Some(
        "When ON, direct replies you get in Boss also forward to Leader automatically",
    ));
    {
        let st_f = Rc::clone(state);
        let save = Rc::clone(&actions.schedule_autosave);
        let refresh_l = Rc::clone(&actions.refresh_leader);
        fwd_btn.connect_clicked(move |_| {
            {
                let mut s = st_f.borrow_mut();
                let next = !s.active_ws().boss_auto_forward_direct;
                s.active_ws_mut().boss_auto_forward_direct = next;
            }
            save();
            refresh_l();
        });
    }
    bar.append(&fwd_btn);

    bar
}

/// Leader card body. In board view (`Compact`), Chrome-style tabs live directly inside
/// `PanelCardView`'s single top header bar so there is zero wasted double header.
fn build_leader_card_body(
    mode: ViewMode,
    state: &SharedState,
    actions: &AppActions,
) -> gtk::Widget {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    outer.set_vexpand(true);
    outer.set_hexpand(true);

    let (tabs, active_tab_id, boss_status, show_picker, focused_leader, detached_leader) = {
        let s = state.borrow();
        let ws = s.active_ws();
        let tabs = if ws.leader_tabs.is_empty() {
            crate::model::default_leader_tabs()
        } else {
            ws.leader_tabs.clone()
        };
        let active_id = ws
            .leader_active_tab_id
            .clone()
            .filter(|id| tabs.iter().any(|t| t.id == *id))
            .unwrap_or_else(|| tabs[0].id.clone());
        (
            tabs,
            active_id,
            s.boss_last_status.clone(),
            s.boss_show_picker,
            s.focused_panel_id.as_deref() == Some("leader"),
            s.detached_panels.get("leader").copied().unwrap_or(false),
        )
    };

    let active_tab = tabs
        .iter()
        .find(|t| t.id == active_tab_id)
        .cloned()
        .unwrap_or_else(|| tabs[0].clone());

    // Focus view has no PanelCardView header bar, so render the shared tab bar at the top here.
    if mode == ViewMode::Full {
        outer.append(&build_leader_tab_bar(false, state, actions));
    }

    // Optional inline preset / custom URL bar when user clicks `+`
    if show_picker {
        let picker = gtk::Box::new(gtk::Orientation::Vertical, 6);
        picker.add_css_class("pw-workers-add-row");

        let chips = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        for preset in BOSS_PRESETS {
            let b = make_term_chip(preset.label);
            let open_cb = Rc::clone(&actions.open_boss_tab);
            let st_p = Rc::clone(state);
            let url_s = preset.url.to_string();
            b.connect_clicked(move |_| {
                st_p.borrow_mut().boss_show_picker = false;
                open_cb(url_s.clone());
            });
            chips.append(&b);
        }
        picker.append(&chips);

        let custom_row = gtk::Box::new(gtk::Orientation::Horizontal, 5);
        let entry = gtk::Entry::new();
        entry.add_css_class("pw-chat-entry");
        entry.set_hexpand(true);
        entry.set_placeholder_text(Some("Search any AI chat or paste https:// URL…"));
        let go_btn = gtk::Button::with_label("Go");
        go_btn.set_has_frame(false);
        go_btn.add_css_class("pw-workers-add-btn");
        let open_custom: Rc<dyn Fn(&gtk::Entry)> = {
            let open_cb = Rc::clone(&actions.open_boss_tab);
            let st_p = Rc::clone(state);
            Rc::new(move |e: &gtk::Entry| {
                let raw = e.text().trim().to_string();
                if crate::cdp::resolve_boss_target_or_search(&raw).is_some() {
                    st_p.borrow_mut().boss_show_picker = false;
                    open_cb(raw);
                }
            })
        };
        {
            let cb = Rc::clone(&open_custom);
            entry.connect_activate(move |e| cb(e));
        }
        {
            let cb = Rc::clone(&open_custom);
            let e_c = entry.clone();
            go_btn.connect_clicked(move |_| cb(&e_c));
        }
        custom_row.append(&entry);
        custom_row.append(&go_btn);
        picker.append(&custom_row);

        outer.append(&picker);
    }

    // Active tab body
    if active_tab.kind == LeaderTabKind::Cli {
        let ws = state.borrow().active_ws().clone();
        let cli_body = build_agent_terminal_body(Role::Leader, &ws, mode, state, actions);
        outer.append(&cli_body);
        return outer.upcast();
    }

    // Active tab is a Web AI Boss tab — never steal live StageSurfaceView from Focus/Popout.
    if mode == ViewMode::Compact && (focused_leader || detached_leader) {
        let ph = gtk::Box::new(gtk::Orientation::Vertical, 6);
        ph.set_valign(gtk::Align::Center);
        ph.set_halign(gtk::Align::Center);
        ph.set_vexpand(true);
        let lbl = gtk::Label::new(Some(if focused_leader {
            "Boss active in Focus view (Esc to return)"
        } else {
            "Boss open in detached window"
        }));
        lbl.add_css_class("pw-muted-text");
        ph.append(&lbl);
        outer.append(&ph);
        return outer.upcast();
    }

    let url = active_tab
        .url
        .clone()
        .unwrap_or_else(|| "https://gemini.google.com/app".to_string());
    let embedded_opt = state.borrow().app_stage.boss_tab(&active_tab.id).cloned();

    if let Some(emb) = embedded_opt {
        let viewport = gtk::Box::new(gtk::Orientation::Vertical, 0);
        viewport.add_css_class("pw-stage-viewport");
        viewport.set_vexpand(true);
        viewport.set_hexpand(true);
        viewport.set_overflow(gtk::Overflow::Hidden);

        if let Some(tl_id) = emb.toplevel_id {
            let live_view = state.borrow().stage_views.get(&tl_id).cloned();
            if let Some(view) = live_view {
                if let Some(parent) = view.parent()
                    && let Ok(prev_box) = parent.downcast::<gtk::Box>()
                {
                    prev_box.remove(&view);
                }
                view.set_corner_radius(if mode == ViewMode::Compact { 6.0 } else { 8.0 });
                view.reset_alloc_cache();
                if let Some(frame) = &emb.last_frame {
                    view.apply_frame(frame);
                }
                viewport.append(&view);
            } else {
                let lbl = gtk::Label::new(Some(&format!("Attaching {}…", active_tab.label)));
                lbl.add_css_class("pw-muted-text");
                lbl.set_valign(gtk::Align::Center);
                lbl.set_halign(gtk::Align::Center);
                lbl.set_vexpand(true);
                viewport.append(&lbl);
            }
        } else {
            let loading = gtk::Box::new(gtk::Orientation::Vertical, 8);
            loading.set_valign(gtk::Align::Center);
            loading.set_halign(gtk::Align::Center);
            loading.set_vexpand(true);
            let msg = gtk::Label::new(Some(&format!(
                "Opening {} in embedded Chrome…",
                active_tab.label
            )));
            msg.add_css_class("pw-muted-text");
            let cancel_btn = make_link_button("Cancel");
            cancel_btn.set_halign(gtk::Align::Center);
            {
                let st_c = Rc::clone(state);
                let tid = active_tab.id.clone();
                let refresh_l = Rc::clone(&actions.refresh_leader);
                cancel_btn.connect_clicked(move |_| {
                    st_c.borrow_mut().app_stage.remove_boss_tab(&tid);
                    refresh_l();
                });
            }
            loading.append(&msg);
            loading.append(&cancel_btn);
            viewport.append(&loading);
        }
        outer.append(&viewport);

        // Compact bottom bar with live CDP status, Reload, Focus, and Close
        let sbar = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        sbar.add_css_class("pw-boss-status-bar");
        let is_warn = boss_status.as_deref().is_some_and(|s| {
            let l = s.to_ascii_lowercase();
            l.contains("sign in")
                || l.contains("challenge")
                || l.contains("error")
                || l.contains("stopped")
        });
        if is_warn {
            sbar.add_css_class("pw-boss-status-warn");
        }
        let (cdp_opt_in, last_verdict_tag, fsm_label) = {
            let s = state.borrow();
            let fsm_l = s
                .boss_tab_states
                .get(&active_tab.id)
                .map(|rt| rt.fsm.label().to_string())
                .unwrap_or_else(|| "Detached".to_string());
            (
                s.boss_cdp_opt_in,
                s.boss_last_verdict
                    .as_ref()
                    .map(|v| v.decision.label().to_string()),
                fsm_l,
            )
        };
        let st_txt = boss_status.unwrap_or_else(|| {
            if cdp_opt_in {
                if let Some(port) = discover_embedded_cdp_port(&state.borrow().boss_profile_dir()) {
                    format!("{} · {fsm_label} · CDP :{port}", active_tab.label)
                } else {
                    format!("{} · {fsm_label}", active_tab.label)
                }
            } else if let Some(vt) = last_verdict_tag {
                format!("{} · {vt}", active_tab.label)
            } else {
                format!("{} · Clean browser", active_tab.label)
            }
        });
        let st_lbl = gtk::Label::new(Some(&st_txt));
        st_lbl.add_css_class("pw-mono");
        st_lbl.set_hexpand(true);
        st_lbl.set_halign(gtk::Align::Start);
        st_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
        sbar.append(&st_lbl);

        // One-time setup manual (docs/boss-manual.md) separated from compact per-turn Copy Packet.
        let copy_manual_btn = gtk::Button::with_label("Copy Manual");
        copy_manual_btn.set_has_frame(false);
        copy_manual_btn.add_css_class("pw-worker-mini-btn");
        copy_manual_btn.set_tooltip_text(Some(
            "Copy docs/boss-manual.md for one-time Gemini Gem / Claude Project / Custom GPT setup",
        ));
        {
            let st_cm = Rc::clone(state);
            let refresh_l = Rc::clone(&actions.refresh_leader);
            copy_manual_btn.connect_clicked(move |btn| {
                let manual = {
                    let s = st_cm.borrow();
                    let proj = crate::ui::board::infer_workspace_project_dir_pub(s.active_ws());
                    proj.map(|d| d.join("docs/boss-manual.md"))
                        .and_then(|p| std::fs::read_to_string(p).ok())
                        .unwrap_or_else(|| crate::cdp::BOSS_MANUAL_MD.to_string())
                };
                btn.clipboard().set_text(&manual);
                st_cm.borrow_mut().boss_last_status =
                    Some("Copied Boss Manual (paste in Gem/Project)".to_string());
                refresh_l();
            });
        }
        sbar.append(&copy_manual_btn);

        // Clipboard Bridge (default v0.1): lean [PF::PACKET] only (~15-20 lines).
        let copy_pkt_btn = gtk::Button::with_label("Copy Packet");
        copy_pkt_btn.set_has_frame(false);
        copy_pkt_btn.add_css_class("pw-worker-mini-btn");
        copy_pkt_btn.set_tooltip_text(Some(
            "Copy lean [PF::PACKET] live state, diff stat & concise test signals (~15-20 lines)",
        ));
        {
            let st_cp = Rc::clone(state);
            let refresh_l = Rc::clone(&actions.refresh_leader);
            copy_pkt_btn.connect_clicked(move |btn| {
                let packet = {
                    let s = st_cp.borrow();
                    let proj = crate::ui::board::infer_workspace_project_dir_pub(s.active_ws());
                    crate::cdp::build_evidence_packet(s.active_ws(), proj.as_deref(), false)
                };
                btn.clipboard().set_text(&packet);
                st_cp.borrow_mut().boss_last_status =
                    Some("Copied lean [PF::PACKET] (Ctrl+V)".to_string());
                refresh_l();
            });
        }
        sbar.append(&copy_pkt_btn);

        // Cross-distro internal GTK4 screenshot capture (WidgetPaintable -> PNG -> Clipboard).
        let shot_btn = gtk::Button::with_label("Shot");
        shot_btn.set_has_frame(false);
        shot_btn.add_css_class("pw-worker-mini-btn");
        shot_btn.set_tooltip_text(Some(
            "Capture Productivity Workspace internally via GTK4, save to evidence/boss-shot-*.png & load clipboard for Ctrl+V",
        ));
        {
            let st_sh = Rc::clone(state);
            let refresh_l = Rc::clone(&actions.refresh_leader);
            shot_btn.connect_clicked(move |btn| {
                let save_path = {
                    let s = st_sh.borrow();
                    let base = crate::ui::board::infer_workspace_project_dir_pub(s.active_ws())
                        .unwrap_or_else(|| s.store.root_dir().to_path_buf());
                    let ts = std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs())
                        .unwrap_or(0);
                    base.join("evidence").join(format!("boss-shot-{ts}.png"))
                };
                match crate::ui::board::capture_widget_to_png_and_clipboard(
                    btn.upcast_ref::<gtk::Widget>(),
                    &save_path,
                ) {
                    Ok(_) => {
                        st_sh.borrow_mut().boss_last_status =
                            Some("Screenshot ready — press Ctrl+V in Boss".to_string());
                    }
                    Err(err) => {
                        st_sh.borrow_mut().boss_last_status = Some(format!("Shot error: {err}"));
                    }
                }
                refresh_l();
            });
        }
        sbar.append(&shot_btn);

        let paste_btn = gtk::Button::with_label("Paste Verdict");
        paste_btn.set_has_frame(false);
        paste_btn.add_css_class("pw-worker-mini-btn");
        paste_btn.set_tooltip_text(Some(
            "Read Boss reply from clipboard, parse VERDICT (NEED_INFO/APPROVE/REVISE/STOP) & NEED:, auto-capture on NEED: SCREENSHOT, and send to Leader",
        ));
        {
            let st_pv = Rc::clone(state);
            let refresh_l = Rc::clone(&actions.refresh_leader);
            let sync_log = Rc::clone(&actions.sync_work_log);
            let tab_lbl = active_tab.label.clone();
            paste_btn.connect_clicked(move |btn| {
                let st_inner = Rc::clone(&st_pv);
                let ref_inner = Rc::clone(&refresh_l);
                let log_inner = Rc::clone(&sync_log);
                let tlabel = tab_lbl.clone();
                let widget_for_shot = btn.upcast_ref::<gtk::Widget>().clone();
                btn.clipboard()
                    .read_text_async(gtk::gio::Cancellable::NONE, move |res| {
                        let Ok(Some(gstr)) = res else {
                            st_inner.borrow_mut().boss_last_status =
                                Some("Clipboard empty — copy Boss reply first".to_string());
                            ref_inner();
                            return;
                        };
                        let reply = gstr.to_string();
                        if reply.trim().is_empty() {
                            st_inner.borrow_mut().boss_last_status =
                                Some("Clipboard empty — copy Boss reply first".to_string());
                            ref_inner();
                            return;
                        }
                        let verdict = crate::cdp::parse_boss_verdict(&reply);
                        let auto_shot_ok = if verdict.wants_screenshot() {
                            let save_path = {
                                let s = st_inner.borrow();
                                let base = crate::ui::board::infer_workspace_project_dir_pub(
                                    s.active_ws(),
                                )
                                .unwrap_or_else(|| s.store.root_dir().to_path_buf());
                                let ts = std::time::SystemTime::now()
                                    .duration_since(std::time::UNIX_EPOCH)
                                    .map(|d| d.as_secs())
                                    .unwrap_or(0);
                                base.join("evidence").join(format!("boss-shot-{ts}.png"))
                            };
                            crate::ui::board::capture_widget_to_png_and_clipboard(
                                &widget_for_shot,
                                &save_path,
                            )
                            .is_ok()
                        } else {
                            false
                        };
                        let mut fwd_to_leader = None;
                        {
                            let mut s = st_inner.borrow_mut();
                            s.boss_last_verdict = Some(verdict.clone());
                            let mut tone = crate::ui::state::SignalTone::Return;
                            match verdict.decision {
                                crate::cdp::BossDecision::Stop => {
                                    s.active_ws_mut().boss_auto_mode = false;
                                    s.boss_rounds_used = 0;
                                    tone = crate::ui::state::SignalTone::Alert;
                                    s.boss_last_status =
                                        Some("Pasted STOP · Auto paused".to_string());
                                }
                                crate::cdp::BossDecision::Approve => {
                                    s.boss_rounds_used = 0;
                                    s.boss_last_status =
                                        Some("Pasted APPROVE → Leader".to_string());
                                }
                                crate::cdp::BossDecision::NeedInfo => {
                                    s.boss_last_status = Some(if auto_shot_ok {
                                        "Screenshot ready — press Ctrl+V in Boss".to_string()
                                    } else {
                                        "Boss → Leader (fetching info…)".to_string()
                                    });
                                }
                                crate::cdp::BossDecision::Revise => {
                                    s.boss_last_status = Some(if auto_shot_ok {
                                        "Screenshot ready — press Ctrl+V in Boss".to_string()
                                    } else {
                                        "Pasted REVISE → Leader".to_string()
                                    });
                                }
                                crate::cdp::BossDecision::Unknown => {
                                    s.boss_last_status = Some(if auto_shot_ok {
                                        "Screenshot ready — press Ctrl+V in Boss".to_string()
                                    } else {
                                        "Pasted reply → Leader".to_string()
                                    });
                                }
                            }
                            let eid = format!("evt-boss-paste-{}", s.active_ws().events.len() + 1);
                            let preview = crate::cdp::truncate_line(&reply, 64);
                            s.active_ws_mut().push_event_dedup(crate::model::Event {
                                event_id: eid,
                                request_id: "req-boss-paste".to_string(),
                                from_panel_id: Some("leader".to_string()),
                                to_panel_id: Some("work-log".to_string()),
                                connection_id: Some("conn-leader-log".to_string()),
                                from_label: "Boss".to_string(),
                                to_label: "Leader".to_string(),
                                kind: crate::model::EventKind::Returned,
                                summary: format!(
                                    "Boss [{}] (clipboard): {preview}",
                                    verdict.decision.label()
                                ),
                                timestamp: local_hhmm_now(),
                                source: "boss".to_string(),
                                artifact_ids: Vec::new(),
                                action_used: Some("paste_verdict".to_string()),
                            });
                            s.emit_beam("leader", "work-log", tone);
                            if s.is_leader_live() {
                                let msg = format!(
                                    "[BOSS VERDICT ({}) from {tlabel}]\n{reply}\n[/BOSS VERDICT]",
                                    verdict.decision.label()
                                );
                                fwd_to_leader = Some((s.session(Role::Leader).clone(), msg));
                            }
                        }
                        if let Some((leader, msg)) = fwd_to_leader {
                            leader.send_input(&msg, true);
                        }
                        ref_inner();
                        log_inner();
                    });
            });
        }
        sbar.append(&paste_btn);

        let cdp_btn = gtk::Button::with_label(if cdp_opt_in { "CDP ON" } else { "CDP" });
        cdp_btn.set_has_frame(false);
        cdp_btn.add_css_class("pw-worker-mini-btn");
        if cdp_opt_in {
            cdp_btn.add_css_class("pw-workers-auto-on");
        }
        cdp_btn.set_tooltip_text(Some(
            "Opt-in CDP automation using isolated stage-profiles/boss (127.0.0.1 only; OFF by default so Google Sign-In works cleanly)",
        ));
        {
            let st_cdp = Rc::clone(state);
            let refresh_l = Rc::clone(&actions.refresh_leader);
            cdp_btn.connect_clicked(move |_| {
                {
                    let mut s = st_cdp.borrow_mut();
                    s.boss_cdp_opt_in = !s.boss_cdp_opt_in;
                    for rt in s.boss_tab_states.values_mut() {
                        rt.reset_manual_hold();
                    }
                    s.boss_last_status = Some(if s.boss_cdp_opt_in {
                        "CDP opt-in ON (Close & reopen tab)".to_string()
                    } else {
                        "CDP OFF · Clean browser (Close & reopen tab)".to_string()
                    });
                }
                refresh_l();
            });
        }
        sbar.append(&cdp_btn);

        if cdp_opt_in {
            let reload_btn = gtk::Button::with_label("Reload");
            reload_btn.set_has_frame(false);
            reload_btn.add_css_class("pw-worker-mini-btn");
            {
                let st_r = Rc::clone(state);
                let tid_r = active_tab.id.clone();
                let url_r = url.clone();
                reload_btn.connect_clicked(move |_| {
                    let pdir = {
                        let mut s = st_r.borrow_mut();
                        s.boss_tab_states
                            .entry(tid_r.clone())
                            .or_default()
                            .reset_manual_hold();
                        s.boss_profile_dir()
                    };
                    let u = url_r.clone();
                    std::thread::spawn(move || {
                        if let Some(port) = discover_embedded_cdp_port(&pdir)
                            && let Ok(t) = select_boss_page_target(port, Some(&u))
                        {
                            let _ = reload_target(&t.ws_url);
                        }
                    });
                });
            }
            sbar.append(&reload_btn);

            let brief_btn = gtk::Button::with_label("Brief");
            brief_btn.set_has_frame(false);
            brief_btn.add_css_class("pw-worker-mini-btn");
            brief_btn.set_tooltip_text(Some(
                "Send [PF::BRIEF] role, Leader identity, rules, workers & contract to this chat (CDP opt-in)",
            ));
            {
                let st_b = Rc::clone(state);
                let tid_b = active_tab.id.clone();
                let refresh_l = Rc::clone(&actions.refresh_leader);
                brief_btn.connect_clicked(move |_| {
                    {
                        let mut s = st_b.borrow_mut();
                        let rt = s.boss_tab_states.entry(tid_b.clone()).or_default();
                        rt.briefed = false;
                        rt.reset_manual_hold();
                        s.boss_brief_pending_key = Some(tid_b.clone());
                        s.boss_last_poll_at = None;
                        s.boss_last_status = Some("Queuing [PF::BRIEF]…".to_string());
                    }
                    refresh_l();
                });
            }
            sbar.append(&brief_btn);

            let council_btn = gtk::Button::with_label("Council");
            council_btn.set_has_frame(false);
            council_btn.add_css_class("pw-worker-mini-btn");
            council_btn.set_tooltip_text(Some(
                "Cross-check the latest evidence packet across open Boss tabs (CDP opt-in)",
            ));
            {
                let council_cb = Rc::clone(&actions.run_boss_council);
                council_btn.connect_clicked(move |_| {
                    council_cb(
                        "Review the live evidence packet and respond using VERDICT: NEED_INFO | APPROVE | REVISE | STOP, NEED:, ISSUES:, and NEXT (Leader):.".to_string(),
                    );
                });
            }
            sbar.append(&council_btn);
        }

        let close_btn = gtk::Button::with_label("Close");
        close_btn.set_has_frame(false);
        close_btn.add_css_class("pw-worker-mini-btn");
        {
            let st_x = Rc::clone(state);
            let tid_x = active_tab.id.clone();
            let refresh_l = Rc::clone(&actions.refresh_leader);
            close_btn.connect_clicked(move |_| {
                {
                    let mut s = st_x.borrow_mut();
                    for removed in s.app_stage.remove_boss_tab(&tid_x) {
                        if let Some(tl) = removed.toplevel_id {
                            s.stage_views.remove(&tl);
                        }
                    }
                    s.boss_last_status = None;
                    s.boss_tab_states.remove(&tid_x);
                }
                refresh_l();
            });
        }
        sbar.append(&close_btn);

        if mode == ViewMode::Compact {
            let foc_btn = make_link_button("Focus");
            let fcb = Rc::clone(&actions.focus_panel);
            foc_btn.connect_clicked(move |_| fcb("leader".to_string()));
            sbar.append(&foc_btn);
        }

        outer.append(&sbar);
    } else {
        // Not launched yet — crisp lazy-launch card so boot RAM stays minimal
        let wrap = gtk::Box::new(gtk::Orientation::Vertical, 10);
        wrap.set_vexpand(true);
        wrap.set_valign(gtk::Align::Center);
        wrap.set_halign(gtk::Align::Center);
        wrap.set_margin_start(14);
        wrap.set_margin_end(14);

        let card = gtk::Box::new(gtk::Orientation::Vertical, 8);
        card.add_css_class("pw-boss-launch-card");

        let title = gtk::Label::new(Some(&format!("Boss · {}", active_tab.label)));
        title.add_css_class("pw-hero-name");
        title.set_halign(gtk::Align::Start);
        card.append(&title);

        let desc = gtk::Label::new(Some(
            "Opens any Web AI chat in isolated stage-profiles/boss (no remote-debugging flag by default, so Google Sign-In works cleanly). \
             Use Copy Manual once, then Copy Packet, Shot & Paste Verdict — or opt into CDP inside the bar.",
        ));
        desc.add_css_class("pw-muted-text");
        desc.set_wrap(true);
        desc.set_halign(gtk::Align::Start);
        desc.set_xalign(0.0);
        card.append(&desc);

        if let Some(err) = boss_status {
            let el = gtk::Label::new(Some(&err));
            el.add_css_class("pw-bridge-pending");
            el.set_wrap(true);
            el.set_halign(gtk::Align::Start);
            card.append(&el);
        }

        let launch_btn = gtk::Button::with_label(&format!("Open {}", active_tab.label));
        launch_btn.add_css_class("pw-add-app-btn");
        launch_btn.set_halign(gtk::Align::Start);
        {
            let open_cb = Rc::clone(&actions.open_boss_tab);
            let u = url.clone();
            launch_btn.connect_clicked(move |_| open_cb(u.clone()));
        }
        card.append(&launch_btn);

        let presets_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
        for preset in BOSS_PRESETS {
            let chip = make_term_chip(preset.label);
            let open_cb = Rc::clone(&actions.open_boss_tab);
            let u = preset.url.to_string();
            chip.connect_clicked(move |_| open_cb(u.clone()));
            presets_row.append(&chip);
        }
        card.append(&presets_row);

        let url_lbl = gtk::Label::new(Some(&url));
        url_lbl.add_css_class("pw-mono");
        url_lbl.set_halign(gtk::Align::Start);
        url_lbl.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        card.append(&url_lbl);

        wrap.append(&card);
        outer.append(&wrap);
    }

    outer.upcast()
}

/// Slot 10 live MCP Connectors card with scope gates and outbound confirmation banner.
fn build_connectors_body(mode: ViewMode, state: &SharedState, actions: &AppActions) -> gtk::Widget {
    let outer = gtk::Box::new(gtk::Orientation::Vertical, 0);
    outer.set_vexpand(true);
    outer.set_hexpand(true);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);

    let body = gtk::Box::new(gtk::Orientation::Vertical, 6);
    body.add_css_class("pw-panel-body");
    if mode == ViewMode::Compact {
        body.add_css_class("pw-panel-body-compact");
    }

    let (entries, pending, enabled_cnt) = {
        let s = state.borrow();
        let rows: Vec<_> = s
            .connectors
            .entries
            .iter()
            .map(|e| (e.clone(), s.connectors.is_configured(e.id)))
            .collect();
        let pend = s.connectors.pending_confirmation.clone();
        let cnt = s.connectors.enabled_count();
        (rows, pend, cnt)
    };

    let hdr_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    let title = gtk::Label::new(Some("MCP connectors"));
    title.add_css_class("pw-worker-name");
    title.set_hexpand(true);
    title.set_halign(gtk::Align::Start);
    let badge = gtk::Label::new(Some(&format!("{enabled_cnt}/{} ON", entries.len())));
    badge.add_css_class("pw-connector-soon-pill");
    hdr_row.append(&title);
    hdr_row.append(&badge);
    body.append(&hdr_row);

    // Pending outbound confirmation banner (e.g., Telegram dump send gate)
    if let Some(pend) = pending {
        let card = gtk::Box::new(gtk::Orientation::Vertical, 5);
        card.add_css_class("pw-connector-row");
        let lbl = gtk::Label::new(Some(&format!("Confirm required: {}", pend.preview)));
        lbl.add_css_class("pw-body-text");
        lbl.set_wrap(true);
        lbl.set_halign(gtk::Align::Start);
        lbl.set_xalign(0.0);
        card.append(&lbl);

        let btns = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        let approve_btn = gtk::Button::with_label("Approve & Send");
        approve_btn.set_has_frame(false);
        approve_btn.add_css_class("pw-workers-auto-pill");
        approve_btn.add_css_class("pw-workers-auto-on");
        {
            let st_a = Rc::clone(state);
            let ref_c = Rc::clone(&actions.refresh_connectors);
            let sync_log = Rc::clone(&actions.sync_work_log);
            let p_clone = pend.clone();
            approve_btn.connect_clicked(move |_| {
                let parsed: serde_json::Value = serde_json::from_str(&p_clone.args_json)
                    .unwrap_or_else(|_| serde_json::json!({}));
                let res = {
                    let mut s = st_a.borrow_mut();
                    let root = s.store.root_dir().to_path_buf();
                    let out =
                        s.connectors
                            .invoke(p_clone.connector, &p_clone.tool, &parsed, true, None);
                    let _ = s.connectors.save(&root);
                    let eid = format!("evt-conn-ok-{}", s.active_ws().events.len() + 1);
                    s.active_ws_mut().push_event_dedup(crate::model::Event {
                        event_id: eid,
                        request_id: "req-conn".to_string(),
                        from_panel_id: Some("connectors".to_string()),
                        to_panel_id: Some("work-log".to_string()),
                        connection_id: None,
                        from_label: p_clone.connector.label().to_string(),
                        to_label: "Work log".to_string(),
                        kind: crate::model::EventKind::LocalAction,
                        summary: format!(
                            "Confirmed {} · {}",
                            p_clone.connector.label(),
                            p_clone.tool
                        ),
                        timestamp: local_hhmm_now(),
                        source: "connectors".to_string(),
                        artifact_ids: Vec::new(),
                        action_used: Some(p_clone.tool.clone()),
                    });
                    out
                };
                let _ = res;
                ref_c();
                sync_log();
            });
        }
        let cancel_btn = gtk::Button::with_label("Cancel");
        cancel_btn.set_has_frame(false);
        cancel_btn.add_css_class("pw-worker-mini-btn");
        {
            let st_x = Rc::clone(state);
            let ref_c = Rc::clone(&actions.refresh_connectors);
            cancel_btn.connect_clicked(move |_| {
                st_x.borrow_mut().connectors.pending_confirmation = None;
                ref_c();
            });
        }
        btns.append(&approve_btn);
        btns.append(&cancel_btn);
        card.append(&btns);
        body.append(&card);
    }

    for (entry, configured) in entries {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        row.add_css_class("pw-connector-row");
        let col = gtk::Box::new(gtk::Orientation::Vertical, 1);
        col.set_hexpand(true);
        let nl = gtk::Label::new(Some(&format!(
            "{} · {}",
            entry.id.label(),
            entry.scope.label()
        )));
        nl.add_css_class("pw-body-text");
        nl.set_halign(gtk::Align::Start);
        let sub_txt = entry.last_status.clone().unwrap_or_else(|| {
            if configured {
                entry.id.summary().to_string()
            } else {
                "Not configured yet".to_string()
            }
        });
        let dl = gtk::Label::new(Some(&sub_txt));
        dl.add_css_class("pw-muted-text");
        dl.set_halign(gtk::Align::Start);
        dl.set_ellipsize(gtk::pango::EllipsizeMode::End);
        col.append(&nl);
        col.append(&dl);

        let toggle_btn = gtk::Button::with_label(if entry.enabled { "ON" } else { "OFF" });
        toggle_btn.set_has_frame(false);
        toggle_btn.add_css_class("pw-workers-auto-pill");
        if entry.enabled {
            toggle_btn.add_css_class("pw-workers-auto-on");
        }
        toggle_btn.set_valign(gtk::Align::Center);
        {
            let st_t = Rc::clone(state);
            let ref_c = Rc::clone(&actions.refresh_connectors);
            let cid = entry.id;
            toggle_btn.connect_clicked(move |_| {
                {
                    let mut s = st_t.borrow_mut();
                    if let Some(e) = s.connectors.entry_mut(cid) {
                        e.enabled = !e.enabled;
                    }
                    let root = s.store.root_dir().to_path_buf();
                    let _ = s.connectors.save(&root);
                }
                ref_c();
            });
        }
        row.append(&col);
        row.append(&toggle_btn);
        body.append(&row);
    }

    scroll.set_child(Some(&body));
    outer.append(&scroll);

    if mode == ViewMode::Compact {
        let foot_lbl = gtk::Label::new(Some("Gmail drafts-only · TG confirm"));
        foot_lbl.add_css_class("pw-mono");
        let layers_btn = make_link_button("Layers");
        let open_l = Rc::clone(&actions.open_layers_dialog);
        layers_btn.connect_clicked(move |_| open_l());
        let footer = make_footer_bar(Some(foot_lbl.upcast()), Some(layers_btn.upcast()));
        footer.add_css_class("pw-panel-footer-compact");
        outer.append(&footer);
    }

    outer.upcast()
}
