use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;
use serde_json::{Value, json};

use crate::assets::ensure_example_assets;
use crate::bridge_maker::{
    build_and_register_bridge, invoke_bridge_action, scaffold_rust_bridge,
    scan_installed_desktop_apps, sync_built_bridge_into_ws,
};
use crate::example::{ExampleSession, ReplayPlayback};
use crate::failover::{FailoverProfile, FleetTargetKind, build_pty_launch_command, unix_now_secs};
use crate::files::{
    add_local_artifact, detect_unmounted_disk_label, local_hhmm_now, repair_artifact_location,
};
use crate::geometry::{BoardTransform, clamp_move_rect, clamp_resize_rect};
use crate::harness_layer::{
    AgentTurnState, CliHarnessKind, DetectedHarness, LaunchContext, TurnStateReport,
    UserHarnessConfigs, build_role_system_prompt, classify_turn_state, normalize_effort,
    parse_model_and_effort, parse_role_str, prepare_harness_launch, scan_proc_active_harness,
    write_launch_artifacts,
};
use crate::model::{
    AppliedRuleSnapshot, BoardRect, CanvasSurface, Event, EventKind, Handoff, HandoffState,
    LeaderRule, PanelKind, Pin, PortAnchor, Role, RunnerKind, Seat, Side,
};
use crate::persistence::StateStore;
use crate::pf_ipc::{PendingIpcCall, PfIpcServer, PfRequest, PfResponse};
use crate::routing::route_all;
use crate::ui::actions::{AppActions, ViewMode};
use crate::ui::board_layout::{BoardContainer, BoardLayout, SizeWatcher};
use crate::ui::card_beam::CardVisualMode;
use crate::ui::dialogs::{
    activate_failover_profile, show_add_app_bridge_dialog, show_assign_seat_dialog,
    show_connections_dialog, show_failover_dialog, show_pin_dialog,
};
use crate::ui::palette::show_command_palette;
use crate::ui::panel_card::PanelCardView;
use crate::ui::panel_content::build_panel_body;
use crate::ui::popout::{
    apply_window_surface_class, close_all_popouts, close_and_dock_popout, open_or_raise_popout,
    refresh_popout_contents,
};
use crate::ui::state::{
    AGENT_ROLES, AppState, KeyboardOp, KeyboardOpKind, PendingWorkerWait, SharedState, SignalTone,
};
use crate::ui::wire_canvas::{ActiveBeamPulse, WireCanvas};
use crate::wayland_embed::{EmbedCommand, EmbedEvent};

type CallbackSlot = Rc<RefCell<Option<Rc<dyn Fn()>>>>;
type StringCallbackSlot = Rc<RefCell<Option<Rc<dyn Fn(String)>>>>;

thread_local! {
    static STAGE_EVENT_HOOK: RefCell<Option<Rc<dyn Fn()>>> = const { RefCell::new(None) };
}

fn notify_stage_events() {
    STAGE_EVENT_HOOK.with(|slot| {
        if let Some(cb) = slot.borrow().as_ref() {
            cb();
        }
    });
}

pub fn build_and_present(
    app: &gtk::Application,
    start_example: bool,
    existing_win: &Rc<RefCell<Option<BoardHandle>>>,
) {
    if let Some(handle) = existing_win.borrow().as_ref() {
        if start_example {
            handle.start_example_replay();
        }
        handle.main_win.present();
        return;
    }

    let store = StateStore::from_env_or_xdg();
    let mut personal = match store.load_workspace("personal") {
        Ok(ws) => ws,
        Err(_) => crate::geometry::default_personal_workspace("personal"),
    };
    let load_err = store
        .load_workspace("personal")
        .err()
        .map(|e| e.to_string());
    if !start_example
        && personal
            .seat_for_role(Role::Leader)
            .is_none_or(|s| !s.is_assigned())
    {
        let detected = UserHarnessConfigs::from_env().detect_default_preferred();
        upsert_seat_in_ws(&mut personal, detected.to_seat_for_role(Role::Leader));
    }
    let asset_paths =
        ensure_example_assets().unwrap_or_else(|_| crate::assets::ExampleAssetPaths {
            window_section: std::path::PathBuf::new(),
            sill_side_a: std::path::PathBuf::new(),
            sill_side_b: std::path::PathBuf::new(),
        });

    let (ipc_tx, ipc_rx) = mpsc::channel::<PendingIpcCall>();
    let ipc_server = PfIpcServer::start(ipc_tx).ok();

    let mut app_state = AppState::new(store, personal, asset_paths);
    app_state.save_error = load_err;
    if let Some(srv) = ipc_server {
        for role in AGENT_ROLES {
            app_state
                .session(role)
                .configure_layer(srv.sock_path.clone(), srv.ctx_dir.clone());
        }
        app_state.ipc_server = Some(srv);
    }
    let state: SharedState = Rc::new(RefCell::new(app_state));

    let main_win = gtk::ApplicationWindow::builder()
        .application(app)
        .title("Productivity Workspace")
        .default_width(1440)
        .default_height(860)
        .build();
    main_win.maximize();

    let root_vbox = gtk::Box::new(gtk::Orientation::Vertical, 0);

    // Top bar (becomes a sleek floating glass capsule in Transparent mode)
    let topbar = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    topbar.add_css_class("pw-topbar");

    let brand_dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    brand_dot.add_css_class("pw-brand-dot");
    brand_dot.set_valign(gtk::Align::Center);
    brand_dot.set_margin_start(6);
    brand_dot.set_margin_end(2);

    let ws_menu_btn = gtk::MenuButton::new();
    ws_menu_btn.add_css_class("pw-topbar-btn");
    ws_menu_btn.set_has_frame(false);
    let ws_popover = gtk::Popover::new();
    ws_menu_btn.set_popover(Some(&ws_popover));

    let sep_a = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    sep_a.add_css_class("pw-topbar-sep");

    let panels_menu_btn = gtk::MenuButton::new();
    panels_menu_btn.set_label("Panels");
    panels_menu_btn.add_css_class("pw-topbar-btn");
    panels_menu_btn.set_has_frame(false);
    let panels_popover = gtk::Popover::new();
    panels_menu_btn.set_popover(Some(&panels_popover));

    let fit_btn = gtk::ToggleButton::with_label("Fit");
    fit_btn.add_css_class("pw-topbar-btn");
    fit_btn.set_active(state.borrow().active_ws().prefs.fit_to_window);
    fit_btn.set_tooltip_text(Some("Scale board to fit window"));

    let tidy_btn = gtk::Button::with_label("Tidy");
    tidy_btn.add_css_class("pw-topbar-btn");
    tidy_btn.set_tooltip_text(Some("Arrange all 10 panels in an aligned 4-column grid"));

    let fleet_led = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    fleet_led.add_css_class("pw-led");
    fleet_led.add_css_class("pw-led-idle");
    fleet_led.set_valign(gtk::Align::Center);

    let fleet_lbl = gtk::Label::new(Some("Fleet"));
    let fleet_inner = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    fleet_inner.append(&fleet_led);
    fleet_inner.append(&fleet_lbl);

    let fleet_btn = gtk::Button::new();
    fleet_btn.set_child(Some(&fleet_inner));
    fleet_btn.add_css_class("pw-topbar-btn");
    fleet_btn.set_tooltip_text(Some("Fleet accounts, SSH nodes, and quota failover"));

    let layers_btn = gtk::Button::with_label("Layers");
    layers_btn.add_css_class("pw-topbar-btn");
    layers_btn.set_tooltip_text(Some("Live 6-layer architecture health & Work log replay"));

    let palette_btn = gtk::Button::new();
    palette_btn.add_css_class("pw-topbar-btn");
    let pal_inner = gtk::Box::new(gtk::Orientation::Horizontal, 5);
    let pal_icon = gtk::Image::from_icon_name("system-search-symbolic");
    pal_icon.set_pixel_size(13);
    let pal_kbd = gtk::Label::new(Some("Ctrl+K"));
    pal_kbd.add_css_class("pw-kbd-hint");
    pal_inner.append(&pal_icon);
    pal_inner.append(&pal_kbd);
    palette_btn.set_child(Some(&pal_inner));
    palette_btn.set_tooltip_text(Some("Command palette (Ctrl+K)"));
    palette_btn.update_property(&[gtk::accessible::Property::Label("Command palette")]);

    let sep_b = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    sep_b.add_css_class("pw-topbar-sep");

    let kbd_banner = gtk::Label::new(None);
    kbd_banner.add_css_class("pw-banner-kbd");
    kbd_banner.set_visible(false);

    let top_spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    top_spacer.set_hexpand(true);

    // Right status controls (Save retry / Example replay)
    let save_err_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    save_err_box.set_visible(false);
    let save_err_lbl = gtk::Label::new(Some("Changes unsaved"));
    save_err_lbl.add_css_class("pw-badge-error");
    let retry_save_btn = gtk::Button::with_label("Retry");
    retry_save_btn.add_css_class("pw-action-btn");
    save_err_box.append(&save_err_lbl);
    save_err_box.append(&retry_save_btn);

    let example_box = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    example_box.set_visible(false);
    let example_badge = gtk::Label::new(Some("Example paused"));
    example_badge.add_css_class("pw-badge-example");
    let ex_play_btn = gtk::Button::with_label("Play");
    ex_play_btn.add_css_class("pw-topbar-btn");
    let ex_step_btn = gtk::Button::with_label("Step");
    ex_step_btn.add_css_class("pw-topbar-btn");
    let ex_restart_btn = gtk::Button::with_label("Replay");
    ex_restart_btn.add_css_class("pw-topbar-btn");
    let ex_exit_btn = gtk::Button::with_label("Return to personal");
    ex_exit_btn.add_css_class("pw-action-btn");
    example_box.append(&example_badge);
    example_box.append(&ex_play_btn);
    example_box.append(&ex_step_btn);
    example_box.append(&ex_restart_btn);
    example_box.append(&ex_exit_btn);

    let transparent_btn = gtk::ToggleButton::new();
    transparent_btn.add_css_class("pw-topbar-btn");
    let tr_inner = gtk::Box::new(gtk::Orientation::Horizontal, 5);
    let tr_icon = gtk::Image::from_icon_name("weather-clear-night-symbolic");
    tr_icon.set_pixel_size(13);
    let tr_lbl = gtk::Label::new(Some("Transparent"));
    tr_inner.append(&tr_icon);
    tr_inner.append(&tr_lbl);
    transparent_btn.set_child(Some(&tr_inner));
    transparent_btn.set_tooltip_text(Some(
        "Toggle clear see-through desktop canvas vs solid matte background",
    ));

    topbar.append(&brand_dot);
    topbar.append(&ws_menu_btn);
    topbar.append(&sep_a);
    topbar.append(&panels_menu_btn);
    topbar.append(&fit_btn);
    topbar.append(&tidy_btn);
    topbar.append(&fleet_btn);
    topbar.append(&layers_btn);
    topbar.append(&palette_btn);
    topbar.append(&kbd_banner);
    topbar.append(&top_spacer);
    topbar.append(&save_err_box);
    topbar.append(&example_box);
    topbar.append(&sep_b);
    topbar.append(&transparent_btn);

    // View stack: board | focus | narrow wrapped in SizeWatcher so resizing always recovers from narrow view
    let view_watcher = SizeWatcher::new();
    let view_stack = gtk::Stack::new();
    view_stack.set_vexpand(true);
    view_stack.set_hexpand(true);
    view_watcher.set_child(&view_stack);

    let board_scroll = gtk::ScrolledWindow::new();
    board_scroll.set_vexpand(true);
    board_scroll.set_hexpand(true);
    board_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);

    let board_container = BoardContainer::new();
    let board_layout = BoardLayout::new();
    let wire_canvas = WireCanvas::new();
    board_container.add_child(&wire_canvas, "wire-canvas");
    board_container.set_layout_manager(Some(board_layout.clone()));
    board_scroll.set_child(Some(&board_container));

    let focus_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    focus_page.set_vexpand(true);
    focus_page.set_hexpand(true);

    let narrow_page = gtk::Box::new(gtk::Orientation::Vertical, 0);
    narrow_page.set_vexpand(true);
    narrow_page.set_hexpand(true);

    view_stack.add_named(&board_scroll, Some("board"));
    view_stack.add_named(&focus_page, Some("focus"));
    view_stack.add_named(&narrow_page, Some("narrow"));

    // Bottom compact wire inspector bar (shown when a wire is clicked)
    let wire_bar = gtk::Box::new(gtk::Orientation::Horizontal, 10);
    wire_bar.add_css_class("pw-wire-bar");
    wire_bar.set_visible(false);

    root_vbox.append(&topbar);
    root_vbox.append(&view_watcher);
    root_vbox.append(&wire_bar);
    main_win.set_child(Some(&root_vbox));

    let transform_ref = Rc::new(Cell::new(BoardTransform::compute(1440.0, 860.0, true)));
    let scroll_positions = Rc::new(RefCell::new(HashMap::<String, f64>::new()));
    let cards: Rc<RefCell<HashMap<String, PanelCardView>>> = Rc::new(RefCell::new(HashMap::new()));
    let refreshing_guard = Rc::new(Cell::new(false));

    // Late-bound sync hooks so closures stay flat and avoid RefCell re-entrancy.
    let sync_all_slot: CallbackSlot = Rc::new(RefCell::new(None));
    let sync_layout_slot: CallbackSlot = Rc::new(RefCell::new(None));
    let sync_work_log_slot: CallbackSlot = Rc::new(RefCell::new(None));
    let sync_leader_chrome_slot: CallbackSlot = Rc::new(RefCell::new(None));
    let refresh_app_stage_slot: CallbackSlot = Rc::new(RefCell::new(None));
    let sync_app_stage_slot: CallbackSlot = Rc::new(RefCell::new(None));
    let refresh_leader_slot: CallbackSlot = Rc::new(RefCell::new(None));
    let open_boss_tab_slot: StringCallbackSlot = Rc::new(RefCell::new(None));
    let refresh_workers_slot: CallbackSlot = Rc::new(RefCell::new(None));
    let refresh_connectors_slot: CallbackSlot = Rc::new(RefCell::new(None));
    let open_layers_slot: CallbackSlot = Rc::new(RefCell::new(None));
    let run_boss_council_slot: StringCallbackSlot = Rc::new(RefCell::new(None));

    let call_sync_all: Rc<dyn Fn()> = {
        let slot = Rc::clone(&sync_all_slot);
        Rc::new(move || {
            if let Some(cb) = slot.borrow().as_ref() {
                cb();
            }
        })
    };
    let call_sync_layout: Rc<dyn Fn()> = {
        let slot = Rc::clone(&sync_layout_slot);
        Rc::new(move || {
            if let Some(cb) = slot.borrow().as_ref() {
                cb();
            }
        })
    };
    let call_sync_work_log: Rc<dyn Fn()> = {
        let slot = Rc::clone(&sync_work_log_slot);
        Rc::new(move || {
            if let Some(cb) = slot.borrow().as_ref() {
                cb();
            }
        })
    };
    let call_sync_leader_chrome: Rc<dyn Fn()> = {
        let slot = Rc::clone(&sync_leader_chrome_slot);
        Rc::new(move || {
            if let Some(cb) = slot.borrow().as_ref() {
                cb();
            }
        })
    };
    let call_refresh_app_stage: Rc<dyn Fn()> = {
        let slot = Rc::clone(&refresh_app_stage_slot);
        Rc::new(move || {
            if let Some(cb) = slot.borrow().as_ref() {
                cb();
            }
        })
    };
    let call_sync_app_stage: Rc<dyn Fn()> = {
        let slot = Rc::clone(&sync_app_stage_slot);
        Rc::new(move || {
            if let Some(cb) = slot.borrow().as_ref() {
                cb();
            }
        })
    };
    let call_refresh_leader: Rc<dyn Fn()> = {
        let slot = Rc::clone(&refresh_leader_slot);
        Rc::new(move || {
            if let Some(cb) = slot.borrow().as_ref() {
                cb();
            }
        })
    };
    let call_open_boss_tab: Rc<dyn Fn(String)> = {
        let slot = Rc::clone(&open_boss_tab_slot);
        Rc::new(move |target: String| {
            if let Some(cb) = slot.borrow().as_ref() {
                cb(target);
            }
        })
    };
    let call_refresh_workers: Rc<dyn Fn()> = {
        let slot = Rc::clone(&refresh_workers_slot);
        Rc::new(move || {
            if let Some(cb) = slot.borrow().as_ref() {
                cb();
            }
        })
    };
    let call_refresh_connectors: Rc<dyn Fn()> = {
        let slot = Rc::clone(&refresh_connectors_slot);
        Rc::new(move || {
            if let Some(cb) = slot.borrow().as_ref() {
                cb();
            }
        })
    };
    let call_open_layers: Rc<dyn Fn()> = {
        let slot = Rc::clone(&open_layers_slot);
        Rc::new(move || {
            if let Some(cb) = slot.borrow().as_ref() {
                cb();
            }
        })
    };
    let call_run_boss_council: Rc<dyn Fn(String)> = {
        let slot = Rc::clone(&run_boss_council_slot);
        Rc::new(move |prompt: String| {
            if let Some(cb) = slot.borrow().as_ref() {
                cb(prompt);
            }
        })
    };

    let save_and_sync: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let sync = Rc::clone(&call_sync_all);
        Rc::new(move || {
            {
                let mut s = st.borrow_mut();
                s.save_personal_now();
            }
            sync();
        })
    };

    let schedule_autosave: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let sync = Rc::clone(&call_sync_all);
        Rc::new(move || {
            let old = st.borrow_mut().autosave_timer.take();
            if let Some(id) = old {
                id.remove();
            }
            let st_t = Rc::clone(&st);
            let sync_t = Rc::clone(&sync);
            let source_id = glib::timeout_add_local_once(Duration::from_millis(450), move || {
                {
                    let mut s = st_t.borrow_mut();
                    s.autosave_timer = None;
                    s.save_personal_now();
                }
                sync_t();
            });
            st.borrow_mut().autosave_timer = Some(source_id);
        })
    };

    let push_undo: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        Rc::new(move || {
            st.borrow_mut().push_undo();
        })
    };

    let select_panel: Rc<dyn Fn(String)> = {
        let st = Rc::clone(&state);
        let cards_c = Rc::clone(&cards);
        let bc = board_container.clone();
        let sync_l = Rc::clone(&call_sync_layout);
        Rc::new(move |panel_id: String| {
            {
                let mut s = st.borrow_mut();
                if s.active_ws().selected_panel_id.as_deref() == Some(panel_id.as_str()) {
                    return;
                }
                s.active_ws_mut().raise_panel(&panel_id);
                s.narrow_panel_id = Some(panel_id.clone());
            }
            if let Some(card) = cards_c.borrow().get(&panel_id) {
                bc.raise_child(&card.root);
            }
            // Only update border/wire selection without rebuilding card bodies so TerminalView/Entry keeps focus!
            sync_l();
        })
    };

    let focus_panel: Rc<dyn Fn(String)> = {
        let st = Rc::clone(&state);
        let sync = Rc::clone(&call_sync_all);
        Rc::new(move |panel_id: String| {
            {
                let mut s = st.borrow_mut();
                s.focused_panel_id = Some(panel_id.clone());
                s.narrow_panel_id = Some(panel_id.clone());
                s.active_ws_mut().selected_panel_id = Some(panel_id);
            }
            sync();
        })
    };

    let exit_focus: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let cards_c = Rc::clone(&cards);
        let sync = Rc::clone(&call_sync_all);
        Rc::new(move || {
            let prev = {
                let mut s = st.borrow_mut();
                s.focused_panel_id.take()
            };
            sync();
            if let Some(pid) = prev
                && let Some(card) = cards_c.borrow().get(&pid)
            {
                card.focus_header();
            }
        })
    };

    // Build partial actions so dialogs & popout callbacks can close over actions
    let actions_holder: Rc<RefCell<Option<AppActions>>> = Rc::new(RefCell::new(None));

    let popout_panel: Rc<dyn Fn(String)> = {
        let app_c = app.clone();
        let st = Rc::clone(&state);
        let ah = Rc::clone(&actions_holder);
        let sp = Rc::clone(&scroll_positions);
        let sync = Rc::clone(&call_sync_all);
        Rc::new(move |panel_id: String| {
            if let Some(acts) = ah.borrow().as_ref() {
                open_or_raise_popout(&app_c, &panel_id, &st, acts, &sp);
                sync();
            }
        })
    };

    let return_panel: Rc<dyn Fn(String)> = {
        let st = Rc::clone(&state);
        let cards_c = Rc::clone(&cards);
        let save_s = Rc::clone(&save_and_sync);
        Rc::new(move |panel_id: String| {
            close_and_dock_popout(&panel_id, &st);
            {
                let mut s = st.borrow_mut();
                s.active_ws_mut().raise_panel(&panel_id);
            }
            save_s();
            if let Some(card) = cards_c.borrow().get(&panel_id) {
                card.focus_header();
            }
        })
    };

    let hide_panel = {
        let st = Rc::clone(&state);
        let save_s = Rc::clone(&save_and_sync);
        Rc::new(move |panel_id: String| {
            {
                let mut s = st.borrow_mut();
                s.push_undo();
                if let Some(p) = s.active_ws_mut().panel_mut(&panel_id) {
                    p.visible = false;
                }
                if s.focused_panel_id.as_deref() == Some(panel_id.as_str()) {
                    s.focused_panel_id = None;
                }
            }
            save_s();
        })
    };

    let start_keyboard_op = {
        let st = Rc::clone(&state);
        let mw = main_win.clone();
        let sync = Rc::clone(&call_sync_all);
        Rc::new(move |panel_id: String, is_resize: bool| {
            {
                let mut s = st.borrow_mut();
                if let Some(rect) = s.active_ws().panel(&panel_id).map(|p| p.rect) {
                    s.keyboard_op = Some(KeyboardOp {
                        panel_id,
                        kind: if is_resize {
                            KeyboardOpKind::Resize
                        } else {
                            KeyboardOpKind::Move
                        },
                        original_rect: rect,
                    });
                }
            }
            mw.present();
            sync();
        })
    };

    let open_connections_dialog = {
        let mw = main_win.clone();
        let st = Rc::clone(&state);
        let ah = Rc::clone(&actions_holder);
        Rc::new(move |panel_id: String| {
            if let Some(acts) = ah.borrow().as_ref() {
                show_connections_dialog(&mw, &panel_id, &st, acts);
            }
        })
    };

    let open_assign_seat_dialog = {
        let mw = main_win.clone();
        let st = Rc::clone(&state);
        let ah = Rc::clone(&actions_holder);
        Rc::new(move |role: Role| {
            if let Some(acts) = ah.borrow().as_ref() {
                show_assign_seat_dialog(&mw, role, &st, acts);
            }
        })
    };

    let open_file_for_work_surface = {
        let mw = main_win.clone();
        let st = Rc::clone(&state);
        let save_s = Rc::clone(&save_and_sync);
        Rc::new(move || {
            let dialog = gtk::FileDialog::builder()
                .title("Open project file on Work surface")
                .build();
            let st_c = Rc::clone(&st);
            let save_c = Rc::clone(&save_s);
            dialog.open(Some(&mw), gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res
                    && let Some(path) = file.path()
                {
                    {
                        let mut s = st_c.borrow_mut();
                        let aid = add_local_artifact(s.active_ws_mut(), &path);
                        s.active_ws_mut().active_work_artifact_id = Some(aid.clone());
                        let name = path
                            .file_name()
                            .and_then(|n| n.to_str())
                            .unwrap_or("file")
                            .to_string();
                        let eid = format!("evt-open-{}", s.active_ws().events.len() + 1);
                        s.emit_beam("work-surface", "work-log", SignalTone::Info);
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
                            timestamp: local_hhmm_now(),
                            source: "local".to_string(),
                            artifact_ids: vec![aid],
                            action_used: Some("Attach file".to_string()),
                        });
                    }
                    save_c();
                }
            });
        })
    };

    let open_pin_dialog = {
        let mw = main_win.clone();
        let st = Rc::clone(&state);
        let ah = Rc::clone(&actions_holder);
        Rc::new(move || {
            if let Some(acts) = ah.borrow().as_ref() {
                show_pin_dialog(&mw, &st, acts);
            }
        })
    };

    let open_add_app_bridge_dialog = {
        let mw = main_win.clone();
        let st = Rc::clone(&state);
        let ah = Rc::clone(&actions_holder);
        Rc::new(move || {
            if let Some(acts) = ah.borrow().as_ref() {
                show_add_app_bridge_dialog(&mw, &st, acts);
            }
        })
    };

    let open_failover_dialog = {
        let mw = main_win.clone();
        let st = Rc::clone(&state);
        let ah = Rc::clone(&actions_holder);
        Rc::new(move || {
            if let Some(acts) = ah.borrow().as_ref() {
                show_failover_dialog(&mw, &st, acts);
            }
        })
    };
    {
        let cb = Rc::clone(&open_failover_dialog);
        fleet_btn.connect_clicked(move |_| cb());
    }

    let locate_artifact = {
        let mw = main_win.clone();
        let st = Rc::clone(&state);
        let save_s = Rc::clone(&save_and_sync);
        Rc::new(move |artifact_id: String| {
            let dialog = gtk::FileDialog::builder()
                .title("Locate moved or missing file")
                .build();
            let st_c = Rc::clone(&st);
            let save_c = Rc::clone(&save_s);
            dialog.open(Some(&mw), gio::Cancellable::NONE, move |res| {
                if let Ok(file) = res
                    && let Some(path) = file.path()
                {
                    let repaired = {
                        let mut s = st_c.borrow_mut();
                        repair_artifact_location(s.active_ws_mut(), &artifact_id, &path)
                    };
                    if repaired {
                        save_c();
                    }
                }
            });
        })
    };

    let open_pit_or_rules_for_panel = {
        let focus = Rc::clone(&focus_panel);
        Rc::new(move |kind: PanelKind| {
            focus(kind.default_id().to_string());
        })
    };

    let select_event = {
        let st = Rc::clone(&state);
        let sync = Rc::clone(&call_sync_all);
        Rc::new(move |event_id: String| {
            {
                let mut s = st.borrow_mut();
                let conn_id = s
                    .active_ws()
                    .events
                    .iter()
                    .find(|e| e.event_id == event_id)
                    .and_then(|e| e.connection_id.clone());
                let ws = s.active_ws_mut();
                ws.selected_event_id = Some(event_id);
                if conn_id.is_some() {
                    ws.selected_connection_id = conn_id;
                }
            }
            sync();
        })
    };

    let select_artifact_on_work_surface = {
        let st = Rc::clone(&state);
        let save_s = Rc::clone(&save_and_sync);
        Rc::new(move |artifact_id: String| {
            {
                let mut s = st.borrow_mut();
                s.active_ws_mut().active_work_artifact_id = Some(artifact_id);
            }
            save_s();
        })
    };

    let choose_example_artifact = {
        let st = Rc::clone(&state);
        let sync = Rc::clone(&call_sync_all);
        Rc::new(move |artifact_id: String| {
            {
                let mut s = st.borrow_mut();
                if let Some(ex) = s.example.as_mut() {
                    ex.choose_returned_artifact(&artifact_id);
                }
            }
            sync();
        })
    };

    let ask_for_another_example = {
        let st = Rc::clone(&state);
        let sync = Rc::clone(&call_sync_all);
        Rc::new(move |note: String| {
            {
                let mut s = st.borrow_mut();
                if let Some(ex) = s.example.as_mut() {
                    ex.request_another_view(&note);
                }
            }
            sync();
        })
    };

    let start_default_leader: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let sync_log = Rc::clone(&call_sync_work_log);
        Rc::new(move || {
            let (cli, sess) = {
                let s = st.borrow();
                let cli = s
                    .active_ws()
                    .seat_for_role(Role::Leader)
                    .map(|seat| seat.backend_label.to_ascii_lowercase())
                    .filter(|b| matches!(b.as_str(), "agy" | "codex" | "claude" | "opencode"))
                    .unwrap_or_else(|| "codex".to_string());
                (cli, s.session(Role::Leader).clone())
            };
            sess.send_command(&cli);
            {
                let mut s = st.borrow_mut();
                let eid = format!("evt-leader-start-{}", s.active_ws().events.len() + 1);
                s.emit_beam("pit", "leader", SignalTone::Call);
                s.active_ws_mut().push_event_dedup(Event {
                    event_id: eid,
                    request_id: "req-leader-pty".to_string(),
                    from_panel_id: Some("pit".to_string()),
                    to_panel_id: Some("leader".to_string()),
                    connection_id: Some("conn-leader-pit".to_string()),
                    from_label: "Bridger".to_string(),
                    to_label: "Leader".to_string(),
                    kind: EventKind::LocalAction,
                    summary: format!("Started {cli} in Leader terminal"),
                    timestamp: local_hhmm_now(),
                    source: "bridger".to_string(),
                    artifact_ids: Vec::new(),
                    action_used: Some(cli),
                });
            }
            sync_log();
        })
    };

    let open_command_palette: Rc<dyn Fn()> = {
        let mw = main_win.clone();
        let st = Rc::clone(&state);
        let ah = Rc::clone(&actions_holder);
        Rc::new(move || {
            if let Some(acts) = ah.borrow().as_ref() {
                show_command_palette(&mw, &st, acts);
            }
        })
    };
    {
        let cb = Rc::clone(&open_command_palette);
        palette_btn.connect_clicked(move |_| cb());
    }

    let apply_tidy_layout: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let save_s = Rc::clone(&save_and_sync);
        Rc::new(move || {
            st.borrow_mut().apply_tidy_studio_layout();
            save_s();
        })
    };
    {
        let cb = Rc::clone(&apply_tidy_layout);
        tidy_btn.connect_clicked(move |_| cb());
    }

    let actions = AppActions {
        sync_all: Rc::clone(&call_sync_all),
        sync_layout_only: Rc::clone(&call_sync_layout),
        sync_work_log: Rc::clone(&call_sync_work_log),
        sync_leader_chrome: Rc::clone(&call_sync_leader_chrome),
        save_and_sync: Rc::clone(&save_and_sync),
        select_panel: Rc::clone(&select_panel),
        focus_panel: Rc::clone(&focus_panel),
        exit_focus: Rc::clone(&exit_focus),
        popout_panel: Rc::clone(&popout_panel),
        return_panel: Rc::clone(&return_panel),
        hide_panel,
        start_keyboard_op,
        open_connections_dialog,
        open_assign_seat_dialog,
        open_file_for_work_surface,
        open_pin_dialog,
        open_add_app_bridge_dialog,
        open_failover_dialog,
        locate_artifact,
        open_pit_or_rules_for_panel,
        select_event,
        select_artifact_on_work_surface,
        choose_example_artifact,
        ask_for_another_example,
        start_default_leader,
        open_command_palette: Rc::clone(&open_command_palette),
        apply_tidy_layout,
        refresh_app_stage: Rc::clone(&call_refresh_app_stage),
        sync_app_stage: Rc::clone(&call_sync_app_stage),
        refresh_leader: Rc::clone(&call_refresh_leader),
        open_boss_tab: Rc::clone(&call_open_boss_tab),
        refresh_workers: Rc::clone(&call_refresh_workers),
        refresh_connectors: Rc::clone(&call_refresh_connectors),
        open_layers_dialog: Rc::clone(&call_open_layers),
        run_boss_council: Rc::clone(&call_run_boss_council),
        push_undo,
        schedule_autosave: Rc::clone(&schedule_autosave),
    };
    *actions_holder.borrow_mut() = Some(actions.clone());

    // Create all 9 panel cards cleanly in z-order (release RefCell borrow before card construction)
    let sorted_panels: Vec<crate::model::PanelState> = state
        .borrow()
        .active_ws()
        .panels_sorted_by_z()
        .into_iter()
        .cloned()
        .collect();
    for p in &sorted_panels {
        let card = PanelCardView::new(p, &state, &actions, &transform_ref, &scroll_positions);
        card.root.set_visible(p.visible);
        board_container.add_child(&card.root, &p.id);
        cards.borrow_mut().insert(p.id.clone(), card);
    }

    // Wire selection + hover highlight on empty canvas
    {
        let wc = wire_canvas.clone();
        let st_click = Rc::clone(&state);
        let sync = Rc::clone(&call_sync_all);
        let click = gtk::GestureClick::new();
        click.set_button(1);
        click.set_propagation_phase(gtk::PropagationPhase::Bubble);
        click.connect_pressed(move |_, _, x, y| {
            let hit = wc.hit_test(x, y, 10.0);
            let prev = st_click.borrow().active_ws().selected_connection_id.clone();
            if hit != prev {
                st_click.borrow_mut().active_ws_mut().selected_connection_id = hit;
                sync();
            }
        });
        board_container.add_controller(click);

        let wc_h = wire_canvas.clone();
        let st_h = Rc::clone(&state);
        let motion = gtk::EventControllerMotion::new();
        motion.connect_motion(move |_, x, y| {
            let hit = wc_h.hit_test(x, y, 9.0);
            let changed = {
                let mut s = st_h.borrow_mut();
                if s.hovered_connection_id != hit {
                    s.hovered_connection_id = hit.clone();
                    true
                } else {
                    false
                }
            };
            if changed {
                wc_h.update_state(|ws| ws.hovered_connection_id = hit);
            }
        });
        let wc_leave = wire_canvas.clone();
        let st_leave = Rc::clone(&state);
        motion.connect_leave(move |_| {
            let cleared = {
                let mut s = st_leave.borrow_mut();
                s.hovered_connection_id.take().is_some()
            };
            if cleared {
                wc_leave.update_state(|ws| ws.hovered_connection_id = None);
            }
        });
        board_container.add_controller(motion);
    }

    // Layout & wire sync (fast path for drags/resizes: zero widget rebuilds)
    let sync_layout_impl: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let bl = board_layout.clone();
        let wc = wire_canvas.clone();
        let cards_c = Rc::clone(&cards);
        let kb = kbd_banner.clone();
        let sync_stage_l = Rc::clone(&call_sync_app_stage);
        let _ = sync_stage_l;

        Rc::new(move || {
            let (
                rects,
                fit,
                wires,
                sel_conn,
                hov_conn,
                highlighted_ids,
                working_ids,
                bidir_ids,
                focus_dim,
                guides,
                active_wire,
                active_rev,
                transparent,
                reduced,
                kbd_msg,
                sel_id,
                detached_map,
                vis_map,
                titles_map,
                beam_modes_map,
            ) = {
                let s = st.borrow();
                let ws = s.active_ws();
                let mut rects = HashMap::new();
                let mut detached_map = HashMap::new();
                let mut vis_map = HashMap::new();
                let mut titles_map = HashMap::new();
                let mut beam_modes_map = HashMap::new();
                for p in &ws.panels {
                    rects.insert(p.id.clone(), p.rect);
                    detached_map.insert(
                        p.id.clone(),
                        s.detached_panels.get(&p.id).copied().unwrap_or(false),
                    );
                    vis_map.insert(p.id.clone(), p.visible);
                    titles_map.insert(p.id.clone(), s.display_panel_title(p));
                    let sel = ws.selected_panel_id.as_deref() == Some(p.id.as_str());
                    beam_modes_map.insert(p.id.clone(), compute_card_visual_mode(&s, &p.id, sel));
                }
                let wires = route_all(&ws.connections, &ws.panels);
                let mut highlighted_ids = std::collections::HashSet::new();
                if let Some(spid) = ws.selected_panel_id.as_deref() {
                    for c in &ws.connections {
                        if c.from.panel_id == spid || c.to.panel_id == spid {
                            highlighted_ids.insert(c.id.clone());
                        }
                    }
                }
                if let Some(scid) = ws.selected_connection_id.as_deref() {
                    highlighted_ids.insert(scid.to_string());
                }
                let focus_dim =
                    ws.selected_panel_id.is_some() || ws.selected_connection_id.is_some();
                let mut working_ids = std::collections::HashSet::new();
                for role in AGENT_ROLES {
                    if s.turn_state(role).state == AgentTurnState::Working {
                        let pid = role.panel_id();
                        for c in &ws.connections {
                            if c.from.panel_id == pid || c.to.panel_id == pid {
                                working_ids.insert(c.id.clone());
                            }
                        }
                    }
                }
                let bidir_ids: std::collections::HashSet<String> = ws
                    .connections
                    .iter()
                    .filter(|c| c.bidirectional)
                    .map(|c| c.id.clone())
                    .collect();
                let (aw, ar) = s
                    .example
                    .as_ref()
                    .map(|ex| (ex.active_wire_id.clone(), ex.active_wire_reverse))
                    .unwrap_or((None, false));
                let kbd_msg = s.keyboard_op.as_ref().map(|op| {
                    let slot = ws.panel(&op.panel_id).map(|p| p.slot).unwrap_or(0);
                    let verb = match op.kind {
                        KeyboardOpKind::Move => "Move",
                        KeyboardOpKind::Resize => "Resize",
                    };
                    format!("{verb} Slot {slot}: Arrows 8px · Shift+Arrows 1px · Enter apply · Esc cancel")
                });
                (
                    rects,
                    ws.prefs.fit_to_window,
                    wires,
                    ws.selected_connection_id.clone(),
                    s.hovered_connection_id.clone(),
                    highlighted_ids,
                    working_ids,
                    bidir_ids,
                    focus_dim,
                    s.drag_guides.clone(),
                    aw,
                    ar,
                    ws.prefs.canvas_surface == CanvasSurface::Transparent,
                    ws.prefs.reduced_motion || !gtk_animations_enabled(),
                    kbd_msg,
                    ws.selected_panel_id.clone(),
                    detached_map,
                    vis_map,
                    titles_map,
                    beam_modes_map,
                )
            };

            if let Some(msg) = kbd_msg {
                kb.set_text(&msg);
                kb.set_visible(true);
            } else {
                kb.set_visible(false);
            }

            for (pid, card) in cards_c.borrow().iter() {
                let selected = sel_id.as_deref() == Some(pid.as_str());
                let detached = detached_map.get(pid).copied().unwrap_or(false);
                let visible = vis_map.get(pid).copied().unwrap_or(true);
                let title = titles_map.get(pid).map(String::as_str).unwrap_or("");
                let bmode = beam_modes_map.get(pid).copied().unwrap_or(if selected {
                    CardVisualMode::Selected
                } else {
                    CardVisualMode::Idle
                });
                card.update_chrome(
                    title,
                    selected,
                    detached,
                    visible,
                    rects.get(pid).map_or(300.0, |r| r.w),
                );
                card.beam.set_mode(bmode, reduced);
            }

            wc.update_state(|ws| {
                ws.wires = wires;
                ws.selected_connection_id = sel_conn;
                ws.hovered_connection_id = hov_conn;
                ws.highlighted_wire_ids = highlighted_ids;
                ws.working_wire_ids = working_ids;
                ws.bidirectional_wire_ids = bidir_ids;
                ws.focus_dim_active = focus_dim;
                ws.guides = guides;
                ws.active_wire_id = active_wire;
                ws.active_wire_reverse = active_rev;
                ws.transparent_surface = transparent;
                ws.reduced_motion = reduced;
                ws.mark_geometry_dirty();
            });

            bl.update_data(|d| {
                d.rects = rects;
                d.fit_to_window = fit;
                d.wire_canvas = Some(wc.clone());
            });
        })
    };
    *sync_layout_slot.borrow_mut() = Some(Rc::clone(&sync_layout_impl));

    // Real event-driven call & return beams tied to GTK's compositor frame clock.
    // Stays completely idle (0% CPU, zero redraws) when no call/return/work/hover is active.
    {
        let st_flow = Rc::clone(&state);
        let wc_flow = wire_canvas.clone();
        let stack_flow = view_stack.clone();
        let cards_beam = Rc::clone(&cards);
        let flow_start = Instant::now();
        let last_frame = Rc::new(Cell::new(Instant::now() - Duration::from_secs(1)));
        let lf_c = Rc::clone(&last_frame);
        let scheduled_sparks: Rc<RefCell<Vec<(f64, String, SignalTone)>>> =
            Rc::new(RefCell::new(Vec::new()));
        let sparks_c = Rc::clone(&scheduled_sparks);
        wire_canvas.add_tick_callback(move |_widget, _clock| {
            let now = Instant::now();
            let elapsed = flow_start.elapsed().as_secs_f64();
            let (reduced, queued, working_ids, dests) = {
                let mut s = st_flow.borrow_mut();
                let reduced = s.active_ws().prefs.reduced_motion || !gtk_animations_enabled();
                let queued = std::mem::take(&mut s.pending_pulses);
                let mut wids = std::collections::HashSet::new();
                if !reduced {
                    for role in AGENT_ROLES {
                        if s.turn_state(role).state == AgentTurnState::Working {
                            let pid = role.panel_id();
                            for c in &s.active_ws().connections {
                                if c.from.panel_id == pid || c.to.panel_id == pid {
                                    wids.insert(c.id.clone());
                                }
                            }
                        }
                    }
                }
                let mut dests = Vec::with_capacity(queued.len());
                for q in &queued {
                    let dest = s
                        .active_ws()
                        .connections
                        .iter()
                        .find(|c| c.id == q.connection_id)
                        .map(|c| {
                            if q.reverse {
                                c.from.panel_id.clone()
                            } else {
                                c.to.panel_id.clone()
                            }
                        });
                    dests.push(dest);
                }
                (reduced, queued, wids, dests)
            };
            if !reduced {
                let mut sp_list = sparks_c.borrow_mut();
                for (q, dest_opt) in queued.iter().zip(dests) {
                    if let Some(dest) = dest_opt {
                        sp_list.push((
                            elapsed + q.delay_secs + q.duration_secs * 0.85,
                            dest,
                            q.tone,
                        ));
                    }
                }
                let mut remaining = Vec::with_capacity(sp_list.len());
                let cards_map = cards_beam.borrow();
                for (fire_at, pid, tone) in sp_list.drain(..) {
                    if elapsed >= fire_at {
                        if let Some(card) = cards_map.get(&pid) {
                            card.beam.trigger_pulse(tone, reduced);
                        }
                    } else {
                        remaining.push((fire_at, pid, tone));
                    }
                }
                *sp_list = remaining;
            } else {
                sparks_c.borrow_mut().clear();
            }
            if stack_flow.visible_child_name().as_deref() != Some("board") {
                return glib::ControlFlow::Continue;
            }
            let has_new = !queued.is_empty();
            if has_new || wc_flow.needs_animation_frame() {
                if !has_new && now.duration_since(lf_c.get()) < Duration::from_millis(33) {
                    return glib::ControlFlow::Continue;
                }
                lf_c.set(now);
                wc_flow.update_state(|ws| {
                    ws.flow_time = elapsed;
                    ws.working_wire_ids = working_ids;
                    ws.reduced_motion = reduced;
                    if !reduced {
                        for q in queued {
                            ws.active_pulses.push(ActiveBeamPulse {
                                connection_id: q.connection_id,
                                reverse: q.reverse,
                                tone: q.tone,
                                start_time: elapsed + q.delay_secs,
                                duration: q.duration_secs,
                            });
                        }
                    }
                    ws.prune_finished_pulses(elapsed);
                });
            }
            glib::ControlFlow::Continue
        });
    }

    // Helper for brief delivery dot animation during example step transitions
    let trigger_delivery_pulse = {
        let st = Rc::clone(&state);
        let wc = wire_canvas.clone();
        Rc::new(move || {
            if let Some(old) = st.borrow_mut().delivery_anim_timer.take() {
                old.remove();
            }
            let reduced = st.borrow().active_ws().prefs.reduced_motion || !gtk_animations_enabled();
            if reduced {
                wc.update_state(|ws| ws.delivery_progress = None);
                return;
            }
            let start = std::time::Instant::now();
            let wc_c = wc.clone();
            let st_c = Rc::clone(&st);
            let sid = glib::timeout_add_local(Duration::from_millis(24), move || {
                let elapsed = start.elapsed().as_secs_f64();
                let t = (elapsed / 0.42).min(1.0);
                if t >= 1.0 {
                    wc_c.update_state(|ws| ws.delivery_progress = None);
                    st_c.borrow_mut().delivery_anim_timer = None;
                    glib::ControlFlow::Break
                } else {
                    wc_c.update_state(|ws| ws.delivery_progress = Some(t));
                    glib::ControlFlow::Continue
                }
            });
            st.borrow_mut().delivery_anim_timer = Some(sid);
        })
    };

    // Full UI sync (contents, menus, topbar, view stack, wire details bar, popouts)
    let sync_all_impl: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let mw = main_win.clone();
        let sync_l = Rc::clone(&sync_layout_impl);
        let cards_c = Rc::clone(&cards);
        let sp = Rc::clone(&scroll_positions);
        let actions_c = actions.clone();
        let ws_btn = ws_menu_btn.clone();
        let tb = topbar.clone();
        let ts = top_spacer.clone();
        let trans_b = transparent_btn.clone();
        let ws_pop = ws_popover.clone();
        let pan_pop = panels_popover.clone();
        let fit_b = fit_btn.clone();
        let guard = Rc::clone(&refreshing_guard);
        let save_box = save_err_box.clone();
        let save_lbl = save_err_lbl.clone();
        let ex_box = example_box.clone();
        let ex_badge = example_badge.clone();
        let ex_play = ex_play_btn.clone();
        let stack = view_stack.clone();
        let f_page = focus_page.clone();
        let n_page = narrow_page.clone();
        let w_bar = wire_bar.clone();
        let call_sync_a = Rc::clone(&call_sync_all);

        Rc::new(move || {
            sync_l();

            let (
                ws_name,
                surface,
                fit,
                save_err,
                ex_badge_txt,
                ex_play_state,
                focused_id,
                is_narrow,
                force_board,
                narrow_id,
                sel_conn_id,
            ) = {
                let s = st.borrow();
                let ws = s.active_ws();
                (
                    ws.name.clone(),
                    ws.prefs.canvas_surface,
                    ws.prefs.fit_to_window,
                    s.save_error.clone(),
                    s.example_badge(),
                    s.example_playback(),
                    s.focused_panel_id.clone(),
                    s.is_narrow_active,
                    s.force_board_when_narrow,
                    s.narrow_panel_id.clone(),
                    ws.selected_connection_id.clone(),
                )
            };

            apply_window_surface_class(&mw, surface);
            apply_topbar_surface_mode(&tb, &ts, surface);
            apply_hyprland_surface_props(surface);
            ws_btn.set_label(&ws_name);

            guard.set(true);
            fit_b.set_active(fit);
            trans_b.set_active(surface == CanvasSurface::Transparent);
            guard.set(false);

            if let Some(err) = &save_err {
                save_lbl.set_tooltip_text(Some(err));
                save_box.set_visible(true);
            } else {
                save_box.set_visible(false);
            }

            if let Some(badge) = ex_badge_txt {
                ex_badge.set_text(badge);
                ex_play.set_label(match ex_play_state {
                    Some(ReplayPlayback::Playing) => "Pause",
                    _ => "Play",
                });
                ex_box.set_visible(true);
            } else {
                ex_box.set_visible(false);
            }

            // Refresh 8 card bodies
            for (pid, card) in cards_c.borrow().iter() {
                let kind_opt = st.borrow().active_ws().panel(pid).map(|p| p.kind);
                if let Some(kind) = kind_opt {
                    card.refresh_body(kind, &st, &actions_c, &sp);
                }
            }

            // Refresh detached native pop-out windows
            refresh_popout_contents(&st, &actions_c, &sp);

            // Refresh Workspace & Panels popovers
            rebuild_workspace_popover(&ws_pop, &st, &actions_c, &call_sync_a);
            rebuild_panels_popover(&pan_pop, &st, &actions_c);

            // Rebuild bottom wire details bar if a wire is selected
            rebuild_wire_bar(&w_bar, sel_conn_id.as_deref(), &st, &actions_c);

            // Route top-level ViewStack: focus -> narrow -> board
            if let Some(fid) = focused_id {
                rebuild_focus_page(&f_page, &fid, &st, &actions_c, &sp);
                stack.set_visible_child_name("focus");
            } else if is_narrow && !force_board {
                let target_pid = narrow_id.unwrap_or_else(|| "leader".to_string());
                rebuild_narrow_page(&n_page, &target_pid, &st, &actions_c, &sp);
                stack.set_visible_child_name("narrow");
            } else {
                stack.set_visible_child_name("board");
            }
        })
    };
    *sync_all_slot.borrow_mut() = Some(Rc::clone(&sync_all_impl));

    let refresh_app_stage_impl: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let cards_c = Rc::clone(&cards);
        let sp = Rc::clone(&scroll_positions);
        let actions_c = actions.clone();
        let f_page = focus_page.clone();
        Rc::new(move || {
            let focused_stage = st.borrow().focused_panel_id.as_deref() == Some("app-stage");
            if focused_stage {
                rebuild_focus_page(&f_page, "app-stage", &st, &actions_c, &sp);
            }
            refresh_single_card(
                &cards_c,
                "app-stage",
                PanelKind::AppStage,
                &st,
                &actions_c,
                &sp,
            );
        })
    };
    *refresh_app_stage_slot.borrow_mut() = Some(Rc::clone(&refresh_app_stage_impl));

    let refresh_workers_impl: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let cards_c = Rc::clone(&cards);
        let sp = Rc::clone(&scroll_positions);
        let actions_c = actions.clone();
        let f_page = focus_page.clone();
        Rc::new(move || {
            let focused_workers = st.borrow().focused_panel_id.as_deref() == Some("main-worker");
            if focused_workers {
                rebuild_focus_page(&f_page, "main-worker", &st, &actions_c, &sp);
            }
            refresh_single_card(
                &cards_c,
                "main-worker",
                PanelKind::MainWorker,
                &st,
                &actions_c,
                &sp,
            );
        })
    };
    *refresh_workers_slot.borrow_mut() = Some(Rc::clone(&refresh_workers_impl));

    let refresh_connectors_impl: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let cards_c = Rc::clone(&cards);
        let sp = Rc::clone(&scroll_positions);
        let actions_c = actions.clone();
        let f_page = focus_page.clone();
        Rc::new(move || {
            if st.borrow().focused_panel_id.as_deref() == Some("connectors") {
                rebuild_focus_page(&f_page, "connectors", &st, &actions_c, &sp);
            }
            refresh_single_card(
                &cards_c,
                "connectors",
                PanelKind::Connectors,
                &st,
                &actions_c,
                &sp,
            );
        })
    };
    *refresh_connectors_slot.borrow_mut() = Some(Rc::clone(&refresh_connectors_impl));

    let open_layers_impl: Rc<dyn Fn()> = {
        let win = main_win.clone();
        let st = Rc::clone(&state);
        let sync_log = Rc::clone(&call_sync_work_log);
        let ref_l = Rc::clone(&call_refresh_leader);
        Rc::new(move || {
            show_layers_health_dialog(&win, &st, &sync_log, &ref_l);
        })
    };
    *open_layers_slot.borrow_mut() = Some(Rc::clone(&open_layers_impl));
    {
        let cb = Rc::clone(&open_layers_impl);
        layers_btn.connect_clicked(move |_| cb());
    }

    let run_boss_council_impl: Rc<dyn Fn(String)> = {
        let st = Rc::clone(&state);
        let ref_l = Rc::clone(&call_refresh_leader);
        let sync_log = Rc::clone(&call_sync_work_log);
        Rc::new(move |prompt: String| {
            let (tx, _rx) = mpsc::sync_channel(1);
            handle_boss_council_async(&prompt, 120, tx, &st, &ref_l, &sync_log);
        })
    };
    *run_boss_council_slot.borrow_mut() = Some(Rc::clone(&run_boss_council_impl));

    let refresh_leader_impl: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let cards_c = Rc::clone(&cards);
        let sp = Rc::clone(&scroll_positions);
        let actions_c = actions.clone();
        let f_page = focus_page.clone();
        Rc::new(move || {
            let focused_leader = st.borrow().focused_panel_id.as_deref() == Some("leader");
            if focused_leader {
                rebuild_focus_page(&f_page, "leader", &st, &actions_c, &sp);
            }
            if let Some(card) = cards_c.borrow().get("leader") {
                card.refresh_leader_header(&st, &actions_c);
            }
            refresh_single_card(&cards_c, "leader", PanelKind::Leader, &st, &actions_c, &sp);
        })
    };
    *refresh_leader_slot.borrow_mut() = Some(Rc::clone(&refresh_leader_impl));

    let open_boss_tab_impl: Rc<dyn Fn(String)> = {
        let st = Rc::clone(&state);
        let ref_l = Rc::clone(&call_refresh_leader);
        let sync_st = Rc::clone(&call_sync_app_stage);
        let save = Rc::clone(&schedule_autosave);
        let sync_log = Rc::clone(&call_sync_work_log);
        Rc::new(move |raw_target: String| {
            let fallback_url = st
                .borrow()
                .active_boss_tab()
                .and_then(|t| t.url.clone())
                .unwrap_or_else(|| "https://gemini.google.com/app".to_string());
            let query = if raw_target.trim().is_empty() {
                fallback_url.as_str()
            } else {
                raw_target.trim()
            };
            let Some((label, url)) = crate::cdp::resolve_boss_target_or_search(query) else {
                st.borrow_mut().boss_last_status =
                    Some("Invalid URL — use https:// or a preset".to_string());
                ref_l();
                return;
            };

            // Reuse existing Boss tab matching URL, or update the active/first Boss tab cleanly.
            let leader_tab_id = {
                let mut s = st.borrow_mut();
                if s.active_ws().leader_tabs.is_empty() {
                    s.active_ws_mut().leader_tabs = crate::model::default_leader_tabs();
                }
                let existing = s
                    .active_ws()
                    .leader_tabs
                    .iter()
                    .find(|t| {
                        t.kind == crate::model::LeaderTabKind::Boss
                            && t.url.as_deref() == Some(url.as_str())
                    })
                    .map(|t| t.id.clone());
                let first_boss = s
                    .active_ws()
                    .leader_tabs
                    .iter()
                    .find(|t| t.kind == crate::model::LeaderTabKind::Boss)
                    .map(|t| t.id.clone());
                let first_boss_running = first_boss
                    .as_deref()
                    .is_some_and(|id| s.app_stage.boss_tab(id).is_some());
                let ws = s.active_ws_mut();
                let tid = if let Some(id) = existing {
                    id
                } else if let Some(cur_id) = first_boss {
                    if first_boss_running {
                        let nid = format!("boss-{}", ws.leader_tabs.len() + 1);
                        ws.leader_tabs.push(crate::model::LeaderTabRecord {
                            id: nid.clone(),
                            kind: crate::model::LeaderTabKind::Boss,
                            label: label.clone(),
                            url: Some(url.clone()),
                        });
                        nid
                    } else {
                        if let Some(cur) = ws.leader_tabs.iter_mut().find(|t| t.id == cur_id) {
                            cur.label = label.clone();
                            cur.url = Some(url.clone());
                        }
                        cur_id
                    }
                } else {
                    let nid = "boss-1".to_string();
                    ws.leader_tabs.push(crate::model::LeaderTabRecord {
                        id: nid.clone(),
                        kind: crate::model::LeaderTabKind::Boss,
                        label: label.clone(),
                        url: Some(url.clone()),
                    });
                    nid
                };
                ws.leader_active_tab_id = Some(tid.clone());
                s.boss_last_status = None;
                tid
            };
            save();

            // Already running? Just switch straight to it.
            if st.borrow().app_stage.boss_tab(&leader_tab_id).is_some() {
                let maybe_tl = st
                    .borrow()
                    .app_stage
                    .boss_tab(&leader_tab_id)
                    .and_then(|t| t.toplevel_id);
                if let Some(tl) = maybe_tl
                    && let Some(srv) = st.borrow().app_stage.server.as_ref()
                {
                    srv.send(EmbedCommand::SetActive {
                        toplevel_id: Some(tl),
                    });
                }
                ref_l();
                return;
            }

            let Some(chrome_bin) = crate::app_stage::detect_chromium_binary() else {
                st.borrow_mut().boss_last_status =
                    Some("No Chromium/Chrome binary found on PATH".to_string());
                ref_l();
                return;
            };

            let dmabuf_fmts = crate::ui::stage_view::query_host_dmabuf_formats();
            let (socket_name, state_root) = {
                let mut s = st.borrow_mut();
                let root = s.store.root_dir().to_path_buf();
                match s.app_stage.ensure_server(dmabuf_fmts) {
                    Ok(srv) => (srv.socket_name.clone(), root),
                    Err(err) => {
                        s.boss_last_status = Some(err);
                        drop(s);
                        ref_l();
                        return;
                    }
                }
            };
            sync_st();

            let enable_cdp = st.borrow().boss_cdp_opt_in;
            let spec = crate::app_stage::build_boss_launch_spec(
                &chrome_bin,
                &url,
                &socket_name,
                &state_root,
                enable_cdp,
            );
            match crate::app_stage::spawn_embedded_app(&spec) {
                Ok(child) => {
                    let pid = child.id();
                    let mut s = st.borrow_mut();
                    let emb_id = s.app_stage.alloc_tab_id();
                    s.app_stage.tabs.push(crate::app_stage::EmbeddedAppTab {
                        tab_id: emb_id,
                        toplevel_id: None,
                        owner: crate::app_stage::TabOwner::LeaderBoss {
                            tab_id: leader_tab_id,
                        },
                        desktop_id: "boss-web-ai".to_string(),
                        label: label.clone(),
                        icon: String::new(),
                        title: label.clone(),
                        app_id: "boss-chrome".to_string(),
                        pid: Some(pid),
                        started_at: std::time::Instant::now(),
                        last_frame: None,
                        exited_early: false,
                    });
                    s.app_stage.children.push((emb_id, child));
                    let eid = format!("evt-boss-open-{}", s.active_ws().events.len() + 1);
                    s.active_ws_mut().push_event_dedup(Event {
                        event_id: eid,
                        request_id: "req-boss".to_string(),
                        from_panel_id: Some("leader".to_string()),
                        to_panel_id: Some("work-log".to_string()),
                        connection_id: Some("conn-leader-log".to_string()),
                        from_label: "Leader".to_string(),
                        to_label: "Work log".to_string(),
                        kind: EventKind::LocalAction,
                        summary: format!("Opened Boss tab ({label}) in embedded Chrome"),
                        timestamp: local_hhmm_now(),
                        source: "boss".to_string(),
                        artifact_ids: Vec::new(),
                        action_used: Some("boss_open".to_string()),
                    });
                }
                Err(err) => {
                    st.borrow_mut().boss_last_status = Some(err);
                }
            }
            ref_l();
            sync_st();
            sync_log();
        })
    };
    *open_boss_tab_slot.borrow_mut() = Some(Rc::clone(&open_boss_tab_impl));

    let sync_app_stage_impl: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let refresh_stage = Rc::clone(&call_refresh_app_stage);
        let refresh_leader = Rc::clone(&call_refresh_leader);
        Rc::new(move || {
            let mut need_refresh_stage = false;
            let mut need_refresh_leader = false;
            let mut pending_frames: Vec<(u64, crate::wayland_embed::ComposedFrame)> = Vec::new();
            let need_timer = {
                let mut s = st.borrow_mut();

                // Register zero-polling main-loop wake callback once per server instance.
                if s.app_stage.server.is_some() && s.app_stage.last_event_watch != Some(true) {
                    if let Some(srv) = s.app_stage.server.as_ref() {
                        srv.set_wake_hook(std::sync::Arc::new(|| {
                            glib::idle_add_once(notify_stage_events);
                        }));
                    }
                    s.app_stage.last_event_watch = Some(true);
                }

                // Drain all pending events from the embedded pure-Rust Wayland compositor.
                let events = s
                    .app_stage
                    .server
                    .as_ref()
                    .map(|srv| srv.drain_events())
                    .unwrap_or_default();

                for ev in events {
                    match ev {
                        EmbedEvent::ToplevelAdded {
                            id,
                            client_pid,
                            title,
                            app_id,
                        } => {
                            let owner = match s
                                .app_stage
                                .attach_toplevel(id, client_pid, title, app_id)
                            {
                                crate::app_stage::AttachOutcome::Dismissed {
                                    toplevel_id, ..
                                } => {
                                    if let Some(srv) = s.app_stage.server.as_ref() {
                                        srv.send(EmbedCommand::CloseToplevel { toplevel_id });
                                    }
                                    continue;
                                }
                                crate::app_stage::AttachOutcome::Attached { owner, .. } => owner,
                            };
                            let is_boss =
                                matches!(owner, crate::app_stage::TabOwner::LeaderBoss { .. });
                            s.stage_views.entry(id).or_insert_with(|| {
                                let st_cmd = Rc::clone(&st);
                                let cmd_sink: Rc<dyn Fn(EmbedCommand)> = Rc::new(move |cmd| {
                                    if let Some(srv) = st_cmd.borrow().app_stage.server.as_ref() {
                                        srv.send(cmd);
                                    }
                                });
                                let st_res = Rc::clone(&st);
                                let on_resize: Rc<dyn Fn(u64, i32, i32)> =
                                    Rc::new(move |tl_id, w, h| {
                                        let mut sg = st_res.borrow_mut();
                                        let is_b =
                                            sg.app_stage.tab_by_toplevel(tl_id).is_some_and(|t| {
                                                matches!(
                                                    t.owner,
                                                    crate::app_stage::TabOwner::LeaderBoss { .. }
                                                )
                                            });
                                        let (cw, ch) = sg
                                            .app_stage
                                            .tab_by_toplevel(tl_id)
                                            .map_or((w.max(160), h.max(100)), |t| {
                                                t.configure_size_for_viewport(w, h)
                                            });
                                        if is_b {
                                            sg.app_stage.last_boss_viewport_size =
                                                (w.max(160), h.max(100));
                                            if sg.app_stage.last_boss_sent_size
                                                != Some((tl_id, cw, ch))
                                            {
                                                sg.app_stage.last_boss_sent_size =
                                                    Some((tl_id, cw, ch));
                                                if let Some(srv) = sg.app_stage.server.as_ref() {
                                                    srv.send(EmbedCommand::ResizeToplevel {
                                                        toplevel_id: tl_id,
                                                        width: cw,
                                                        height: ch,
                                                    });
                                                }
                                            }
                                        } else {
                                            sg.app_stage.last_viewport_size =
                                                (w.max(160), h.max(100));
                                            if sg.app_stage.last_sent_size != Some((tl_id, cw, ch))
                                            {
                                                sg.app_stage.last_sent_size = Some((tl_id, cw, ch));
                                                if let Some(srv) = sg.app_stage.server.as_ref() {
                                                    srv.send(EmbedCommand::ResizeToplevel {
                                                        toplevel_id: tl_id,
                                                        width: cw,
                                                        height: ch,
                                                    });
                                                }
                                            }
                                        }
                                    });
                                crate::ui::stage_view::StageSurfaceView::new(
                                    id, 7.0, cmd_sink, on_resize,
                                )
                            });
                            let (vw, vh) = if is_boss {
                                s.app_stage.last_boss_viewport_size
                            } else {
                                s.app_stage.last_viewport_size
                            };
                            let (cw, ch) = s
                                .app_stage
                                .tab_by_toplevel(id)
                                .map_or((vw.max(200), vh.max(150)), |t| {
                                    t.configure_size_for_viewport(vw, vh)
                                });
                            if let Some(srv) = s.app_stage.server.as_ref() {
                                srv.send(EmbedCommand::SetActive {
                                    toplevel_id: Some(id),
                                });
                                srv.send(EmbedCommand::ResizeToplevel {
                                    toplevel_id: id,
                                    width: cw,
                                    height: ch,
                                });
                            }
                            if is_boss {
                                need_refresh_leader = true;
                            } else {
                                need_refresh_stage = true;
                            }
                        }
                        EmbedEvent::ToplevelUpdated { id, title, app_id } => {
                            if crate::app_stage::is_chrome_update_nag(&title) {
                                let removed_owner = s.app_stage.remove_by_toplevel(id);
                                s.stage_views.remove(&id);
                                if let Some(srv) = s.app_stage.server.as_ref() {
                                    srv.send(EmbedCommand::CloseToplevel { toplevel_id: id });
                                }
                                if matches!(
                                    removed_owner,
                                    Some(crate::app_stage::TabOwner::LeaderBoss { .. })
                                ) {
                                    need_refresh_leader = true;
                                } else {
                                    need_refresh_stage = true;
                                }
                                continue;
                            }
                            if let Some(tab) = s.app_stage.tab_by_toplevel_mut(id) {
                                let is_boss = matches!(
                                    tab.owner,
                                    crate::app_stage::TabOwner::LeaderBoss { .. }
                                );
                                if !title.is_empty() && tab.title != title {
                                    tab.title = title;
                                    if is_boss {
                                        need_refresh_leader = true;
                                    } else {
                                        need_refresh_stage = true;
                                    }
                                }
                                if !app_id.is_empty() && tab.app_id != app_id {
                                    tab.app_id = app_id;
                                    if is_boss {
                                        need_refresh_leader = true;
                                    } else {
                                        need_refresh_stage = true;
                                    }
                                }
                            }
                        }
                        EmbedEvent::ToplevelCommitted { id, frame } => {
                            if let Some(tab) = s.app_stage.tab_by_toplevel_mut(id) {
                                tab.last_frame = Some(frame.clone());
                            }
                            pending_frames.push((id, frame));
                        }
                        EmbedEvent::ToplevelRemoved { id } => {
                            let removed_owner = s.app_stage.remove_by_toplevel(id);
                            s.stage_views.remove(&id);
                            if let Some(next_tl) =
                                s.app_stage.active_tab().and_then(|t| t.toplevel_id)
                                && let Some(srv) = s.app_stage.server.as_ref()
                            {
                                srv.send(EmbedCommand::SetActive {
                                    toplevel_id: Some(next_tl),
                                });
                            }
                            if matches!(
                                removed_owner,
                                Some(crate::app_stage::TabOwner::LeaderBoss { .. })
                            ) {
                                need_refresh_leader = true;
                            } else {
                                need_refresh_stage = true;
                            }
                        }
                    }
                }

                // Reap early-exited / timed-out pending launches only while a launch is in flight.
                if s.app_stage.reap_children() {
                    need_refresh_stage = true;
                    need_refresh_leader = true;
                }
                let start_timer =
                    s.app_stage.has_pending_launches() && s.stage_sync_timer.is_none();
                if !s.app_stage.has_pending_launches()
                    && let Some(t) = s.stage_sync_timer.take()
                {
                    t.remove();
                }
                start_timer
            };

            // Push live frames directly to GPU StageSurfaceView with zero widget rebuild.
            for (tl_id, frame) in pending_frames {
                let view_opt = st.borrow().stage_views.get(&tl_id).cloned();
                if let Some(view) = view_opt {
                    view.apply_frame(&frame);
                }
            }

            if need_timer {
                let st_t = Rc::clone(&st);
                let ref_t = Rc::clone(&refresh_stage);
                let ref_lt = Rc::clone(&refresh_leader);
                let tid = glib::timeout_add_local(Duration::from_millis(500), move || {
                    let (changed, still_pending) = {
                        let mut sg = st_t.borrow_mut();
                        let ch = sg.app_stage.reap_children();
                        let sp = sg.app_stage.has_pending_launches();
                        (ch, sp)
                    };
                    if changed {
                        ref_t();
                        ref_lt();
                    }
                    if still_pending {
                        glib::ControlFlow::Continue
                    } else {
                        st_t.borrow_mut().stage_sync_timer = None;
                        glib::ControlFlow::Break
                    }
                });
                st.borrow_mut().stage_sync_timer = Some(tid);
            }
            if need_refresh_stage {
                refresh_stage();
            }
            if need_refresh_leader {
                refresh_leader();
            }
        })
    };
    *sync_app_stage_slot.borrow_mut() = Some(Rc::clone(&sync_app_stage_impl));
    STAGE_EVENT_HOOK.with(|slot| {
        *slot.borrow_mut() = Some(Rc::clone(&sync_app_stage_impl));
    });

    let sync_work_log_impl: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let cards_c = Rc::clone(&cards);
        let sp = Rc::clone(&scroll_positions);
        let actions_c = actions.clone();
        Rc::new(move || {
            if let Some(card) = cards_c.borrow().get("work-log") {
                card.refresh_body(crate::model::PanelKind::WorkLog, &st, &actions_c, &sp);
            }
        })
    };
    *sync_work_log_slot.borrow_mut() = Some(sync_work_log_impl);

    let sync_leader_chrome_impl: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let cards_ch = Rc::clone(&cards);
        let f_led = fleet_led.clone();
        let f_lbl = fleet_lbl.clone();
        Rc::new(move || {
            let s = st.borrow();
            let reduced = s.active_ws().prefs.reduced_motion || !gtk_animations_enabled();
            let sel_pid = s.active_ws().selected_panel_id.as_deref();
            let mut live_n = 0usize;
            let mut has_quota = false;
            let mut has_blocked = false;
            let cards_map = cards_ch.borrow();
            for role in AGENT_ROLES {
                if s.live_harness(role).is_some() {
                    live_n += 1;
                }
                match s.turn_state(role).state {
                    AgentTurnState::RateLimited => has_quota = true,
                    AgentTurnState::Blocked => has_blocked = true,
                    _ => {}
                }
                s.session(role).update_chrome(
                    s.active_ws().seat_for_role(role),
                    s.live_harness(role),
                    Some(s.turn_state(role)),
                    s.auto_greet,
                );
                let pid = role.panel_id();
                if let Some(card) = cards_map.get(pid) {
                    let mode = compute_card_visual_mode(&s, pid, sel_pid == Some(pid));
                    card.beam.set_mode(mode, reduced);
                }
            }
            for cls in [
                "pw-led-idle",
                "pw-led-live",
                "pw-led-working",
                "pw-led-blocked",
                "pw-led-quota",
            ] {
                f_led.remove_css_class(cls);
            }
            if has_quota {
                f_led.add_css_class("pw-led-quota");
                f_lbl.set_text("Quota");
            } else if has_blocked {
                f_led.add_css_class("pw-led-blocked");
                f_lbl.set_text("Blocked");
            } else if live_n > 0 {
                f_led.add_css_class("pw-led-live");
                f_lbl.set_text(&format!("Fleet · {live_n}"));
            } else {
                f_led.add_css_class("pw-led-idle");
                f_lbl.set_text("Fleet");
            }
        })
    };
    *sync_leader_chrome_slot.borrow_mut() = Some(Rc::clone(&sync_leader_chrome_impl));

    // Poll local UNIX IPC socket requests on the GTK main loop cleanly (never disrupts typing focus).
    {
        let st = Rc::clone(&state);
        let cards_c = Rc::clone(&cards);
        let sp = Rc::clone(&scroll_positions);
        let actions_c = actions.clone();
        let sync_chrome = Rc::clone(&call_sync_leader_chrome);
        let sync_log = Rc::clone(&call_sync_work_log);
        let sync_layout = Rc::clone(&call_sync_layout);
        let ipc_source = glib::timeout_add_local(Duration::from_millis(50), move || {
            while let Ok((req, rep_tx)) = ipc_rx.try_recv() {
                handle_pf_ipc_request(
                    req,
                    rep_tx,
                    &st,
                    &cards_c,
                    &sp,
                    &actions_c,
                    &sync_chrome,
                    &sync_log,
                    &sync_layout,
                );
            }
            glib::ControlFlow::Continue
        });
        state.borrow_mut().ipc_poll_timer = Some(ipc_source);
    }

    // Watch all 3 agent PTYs every 150ms for turn-state transitions (Working/Blocked/Done/Quota),
    // resolve non-blocking `pf_wait_worker` waiters, auto-failover on quota errors, and scan /proc every 450ms.
    {
        let st = Rc::clone(&state);
        let cards_w = Rc::clone(&cards);
        let sp_w = Rc::clone(&scroll_positions);
        let actions_w = actions.clone();
        let sync_chrome = Rc::clone(&call_sync_leader_chrome);
        let sync_log = Rc::clone(&call_sync_work_log);
        let cfg = UserHarnessConfigs::from_env();
        let mut tick_count = 0u64;
        let mut last_auto_failover: [Option<Instant>; 3] = [None, None, None];
        let mut prev_leader_live = state.borrow().is_leader_live();
        let proc_source = glib::timeout_add_local(Duration::from_millis(150), move || {
            tick_count += 1;
            let do_proc_scan = tick_count == 1 || tick_count.is_multiple_of(3);

            let detections = if do_proc_scan {
                let pids: Vec<(Role, Option<i32>)> = {
                    let s = st.borrow();
                    AGENT_ROLES
                        .into_iter()
                        .map(|r| (r, s.session(r).shell_pid()))
                        .collect()
                };
                Some(
                    pids.into_iter()
                        .map(|(r, pid_opt)| {
                            (
                                r,
                                pid_opt.and_then(|pid| scan_proc_active_harness(pid, &cfg)),
                            )
                        })
                        .collect::<Vec<(Role, Option<DetectedHarness>)>>(),
                )
            } else {
                None
            };

            let mut chrome_changed = false;
            let mut log_changed = false;
            let mut bridger_lock_changed = false;
            let mut body_refresh_roles: Vec<Role> = Vec::new();
            let mut auto_failover_jobs: Vec<(Role, String, String)> = Vec::new();

            {
                let mut s = st.borrow_mut();
                if let Some(dets) = detections {
                    for (role, proc_det) in dets {
                        match (s.live_harness(role).cloned(), proc_det) {
                            (None, Some(det)) => {
                                let seat = det.to_seat_for_role(role);
                                upsert_seat_in_ws(s.active_ws_mut(), seat);
                                s.set_live_harness(role, Some(det));
                                chrome_changed = true;
                                body_refresh_roles.push(role);
                            }
                            (Some(cur), Some(det)) if cur.cli != det.cli => {
                                let seat = det.to_seat_for_role(role);
                                upsert_seat_in_ws(s.active_ws_mut(), seat);
                                s.set_live_harness(role, Some(det));
                                chrome_changed = true;
                                body_refresh_roles.push(role);
                            }
                            (Some(_), None) => {
                                s.set_live_harness(role, None);
                                s.set_agy_hook_turn(role, false, None);
                                chrome_changed = true;
                                body_refresh_roles.push(role);
                            }
                            _ => {}
                        }
                    }
                }
                let now_leader_live = s.is_leader_live();
                if now_leader_live != prev_leader_live {
                    prev_leader_live = now_leader_live;
                    bridger_lock_changed = true;
                }

                struct TurnSnapshot {
                    role: Role,
                    idx: usize,
                    live: Option<DetectedHarness>,
                    is_tui: bool,
                    ms_out: u64,
                    tail: String,
                    hook_active: bool,
                    hook_err: Option<String>,
                    settling: bool,
                }
                // Update live turn states from output quiescence + terminal screen tail + agy lifecycle hooks
                let snapshots: Vec<TurnSnapshot> = AGENT_ROLES
                    .into_iter()
                    .enumerate()
                    .map(|(idx, role)| {
                        let sess = s.session(role);
                        TurnSnapshot {
                            role,
                            idx,
                            live: s.live_harness(role).cloned(),
                            is_tui: sess.is_tui_active(),
                            ms_out: sess.ms_since_last_output(),
                            tail: sess.read_screen_text(18),
                            hook_active: s.agy_hook_turn_active(role),
                            hook_err: s.agy_hook_error(role).map(ToString::to_string),
                            settling: s.is_dispatch_settling(role),
                        }
                    })
                    .collect();

                for snap in snapshots {
                    let TurnSnapshot {
                        role,
                        idx,
                        live: live_opt,
                        is_tui,
                        ms_out,
                        tail,
                        hook_active,
                        hook_err,
                        settling,
                    } = snap;
                    let mut next = classify_turn_state(live_opt.as_ref(), is_tui, ms_out, &tail);
                    if let Some(err) = hook_err.as_deref() {
                        let lower = err.to_ascii_lowercase();
                        if lower.contains("limit")
                            || lower.contains("quota")
                            || lower.contains("429")
                        {
                            next = TurnStateReport {
                                state: AgentTurnState::RateLimited,
                                reason: Some(err.to_string()),
                            };
                        }
                    }
                    if next.state == AgentTurnState::ReadyForTurn {
                        if hook_active {
                            next = TurnStateReport {
                                state: AgentTurnState::Working,
                                reason: Some("agy turn active".to_string()),
                            };
                        } else if settling {
                            next = TurnStateReport {
                                state: AgentTurnState::Working,
                                reason: Some("dispatched".to_string()),
                            };
                        }
                    }
                    let prev = s.turn_state(role).clone();
                    if next != prev {
                        let entered_blocked = next.state == AgentTurnState::Blocked
                            && prev.state != AgentTurnState::Blocked;
                        let entered_quota = next.state == AgentTurnState::RateLimited
                            && prev.state != AgentTurnState::RateLimited;

                        s.set_turn_state(role, next.clone());
                        chrome_changed = true;

                        if entered_blocked {
                            let reason = next
                                .reason
                                .clone()
                                .unwrap_or_else(|| "approval prompt".to_string());
                            if role != Role::Leader {
                                s.emit_beam(role.panel_id(), "leader", SignalTone::Alert);
                            }
                            s.emit_beam(role.panel_id(), "work-log", SignalTone::Alert);
                            let ws = s.active_ws_mut();
                            let eid = format!("evt-blocked-{}", ws.events.len() + 1);
                            ws.push_event_dedup(Event {
                                event_id: eid,
                                request_id: "req-pf-turn".to_string(),
                                from_panel_id: Some(role.panel_id().to_string()),
                                to_panel_id: Some("work-log".to_string()),
                                connection_id: None,
                                from_label: role.label().to_string(),
                                to_label: "Work log".to_string(),
                                kind: EventKind::Requested,
                                summary: format!("{} BLOCKED: {reason}", role.label()),
                                timestamp: local_hhmm_now(),
                                source: "turn-watcher".to_string(),
                                artifact_ids: Vec::new(),
                                action_used: None,
                            });
                            log_changed = true;
                        }

                        if entered_quota {
                            let reason = next
                                .reason
                                .clone()
                                .unwrap_or_else(|| "rate limit / quota".to_string());
                            if role != Role::Leader {
                                s.emit_beam(role.panel_id(), "leader", SignalTone::Alert);
                            }
                            s.emit_beam(role.panel_id(), "work-log", SignalTone::Alert);
                            let ws = s.active_ws_mut();
                            let eid = format!("evt-quota-{}", ws.events.len() + 1);
                            ws.push_event_dedup(Event {
                                event_id: eid,
                                request_id: "req-pf-turn".to_string(),
                                from_panel_id: Some(role.panel_id().to_string()),
                                to_panel_id: Some("work-log".to_string()),
                                connection_id: None,
                                from_label: role.label().to_string(),
                                to_label: "Work log".to_string(),
                                kind: EventKind::LocalAction,
                                summary: format!("{} QUOTA: {reason}", role.label()),
                                timestamp: local_hhmm_now(),
                                source: "turn-watcher".to_string(),
                                artifact_ids: Vec::new(),
                                action_used: None,
                            });
                            log_changed = true;

                            let cooldown_ok = last_auto_failover[idx]
                                .is_none_or(|t| t.elapsed() >= Duration::from_secs(15));
                            if !s.is_example_mode() && s.failover.auto_failover && cooldown_ok {
                                let now_epoch = unix_now_secs();
                                let cur_id =
                                    s.failover.active_by_role.get(role.panel_id()).cloned();
                                if let Some(cid) = cur_id.as_deref() {
                                    s.failover.mark_rate_limited(cid, 180, now_epoch);
                                } else if let Some(det) = live_opt.as_ref() {
                                    s.failover.mark_cli_rate_limited(
                                        role.panel_id(),
                                        det.cli,
                                        180,
                                        now_epoch,
                                    );
                                }
                                if let Some(next_prof) = s
                                    .failover
                                    .select_next_healthy(
                                        cur_id.as_deref(),
                                        live_opt.as_ref().map(|d| d.cli),
                                        now_epoch,
                                    )
                                    .cloned()
                                {
                                    s.save_failover();
                                    last_auto_failover[idx] = Some(Instant::now());
                                    auto_failover_jobs.push((
                                        role,
                                        next_prof.id,
                                        "auto quota failover".to_string(),
                                    ));
                                }
                            }
                        }
                    }
                }

                // Resolve pending `pf_wait_worker` calls without blocking GTK main loop
                let now = Instant::now();
                let mut remaining = Vec::with_capacity(s.pending_waits.len());
                let waits = std::mem::take(&mut s.pending_waits);
                for mut w in waits {
                    let ts = s.turn_state(w.role).clone();
                    let sess = s.session(w.role);
                    let ms_out = sess.ms_since_last_output();
                    if ts.state == AgentTurnState::Working {
                        w.saw_working = true;
                    }
                    let settle_ok = w.saw_working
                        || (!w.dispatched_recently && ms_out >= 1_200)
                        || w.created_at.elapsed() >= Duration::from_millis(2_500);
                    let done = matches!(
                        ts.state,
                        AgentTurnState::Blocked | AgentTurnState::RateLimited
                    ) || (ts.state == AgentTurnState::ReadyForTurn && settle_ok)
                        || (ts.state == AgentTurnState::Idle && w.saw_working);
                    let timed_out = !done && now >= w.deadline;
                    if done || timed_out {
                        let tail = sess.read_screen_text(40);
                        let _ = w.rep_tx.send(PfResponse::ok(json!({
                            "worker": w.role.panel_id(),
                            "timed_out": timed_out,
                            "turn_state": ts,
                            "ms_since_last_output": ms_out,
                            "screen_tail": tail,
                        })));
                    } else {
                        remaining.push(w);
                    }
                }
                s.pending_waits = remaining;
            }

            for role in body_refresh_roles {
                refresh_agent_card_preserving_focus(&cards_w, role, &st, &actions_w, &sp_w);
            }
            if chrome_changed {
                sync_chrome();
            }
            if bridger_lock_changed {
                refresh_single_card(&cards_w, "pit", PanelKind::Pit, &st, &actions_w, &sp_w);
            }
            if log_changed {
                sync_log();
            }
            for (role, prof_id, reason) in auto_failover_jobs {
                let _ = activate_failover_profile(&st, role, &prof_id, &reason, &actions_w);
            }

            // Poll dynamic headless workers for Working / Blocked / Quota / Error transitions
            // and ping Leader immediately when any worker hits login, quota, block, or exit.
            if do_proc_scan {
                let bin_path = std::env::current_exe()
                    .unwrap_or_else(|_| PathBuf::from("productivity-workspace"));
                let mut workers_changed = false;
                let mut alerts_to_send: Vec<(
                    crate::ui::terminal_view::AgentTerminalSession,
                    String,
                )> = Vec::new();
                {
                    let mut s = st.borrow_mut();
                    let worker_ids: Vec<String> = s
                        .active_ws()
                        .workers
                        .iter()
                        .filter(|w| w.is_configured())
                        .map(|w| w.id.clone())
                        .collect();
                    let leader_live = s.is_leader_live();
                    let leader_sess = leader_live.then(|| s.session(Role::Leader).clone());
                    for wid in worker_ids {
                        let Some(sess_meta) = s.worker_sessions.get(&wid).map(|wsess| {
                            let live_det = wsess
                                .child_pid()
                                .and_then(|pid| scan_proc_active_harness(pid, &cfg));
                            let tail = wsess.read_screen_text(28);
                            let ms_out = wsess
                                .pty
                                .as_ref()
                                .map_or(99_999, |p| p.ms_since_last_output());
                            let settling = wsess
                                .last_dispatched_at
                                .is_some_and(|t| t.elapsed() < Duration::from_secs(3));
                            (live_det, tail, ms_out, settling)
                        }) else {
                            continue;
                        };
                        let (live_det, tail, ms_out, settling) = sess_meta;
                        let (next_state, next_note) = if live_det.is_none() {
                            let prev_status = s.active_ws().find_worker(&wid).map(|w| w.status);
                            if matches!(
                                prev_status,
                                Some(
                                    crate::model::WorkerLifecycle::Working
                                        | crate::model::WorkerLifecycle::Blocked
                                        | crate::model::WorkerLifecycle::Quota
                                )
                            ) {
                                (
                                    crate::model::WorkerLifecycle::Error,
                                    Some("CLI exited unexpectedly".to_string()),
                                )
                            } else {
                                (crate::model::WorkerLifecycle::Idle, None)
                            }
                        } else {
                            let report =
                                classify_turn_state(live_det.as_ref(), settling, ms_out, &tail);
                            match report.state {
                                AgentTurnState::Blocked => (
                                    crate::model::WorkerLifecycle::Blocked,
                                    report
                                        .reason
                                        .or_else(|| Some("needs input/login".to_string())),
                                ),
                                AgentTurnState::RateLimited => (
                                    crate::model::WorkerLifecycle::Quota,
                                    report
                                        .reason
                                        .or_else(|| Some("rate limit / quota".to_string())),
                                ),
                                AgentTurnState::Working => {
                                    (crate::model::WorkerLifecycle::Working, None)
                                }
                                AgentTurnState::ReadyForTurn | AgentTurnState::Idle => {
                                    let has_active = s
                                        .active_ws()
                                        .find_worker(&wid)
                                        .and_then(|w| w.active_task())
                                        .is_some();
                                    if has_active {
                                        (crate::model::WorkerLifecycle::Idle, None)
                                    } else {
                                        let cur = s
                                            .active_ws()
                                            .find_worker(&wid)
                                            .map(|w| w.status)
                                            .unwrap_or(crate::model::WorkerLifecycle::Idle);
                                        if cur == crate::model::WorkerLifecycle::Done {
                                            (crate::model::WorkerLifecycle::Done, None)
                                        } else {
                                            (crate::model::WorkerLifecycle::Idle, None)
                                        }
                                    }
                                }
                            }
                        };
                        let mut changed_here = false;
                        let mut alert_rec = None;
                        if let Some(wr) = s.active_ws_mut().find_worker_mut(&wid)
                            && (wr.status != next_state || wr.status_note != next_note)
                        {
                            wr.status = next_state;
                            wr.status_note = next_note.clone();
                            changed_here = true;
                            if matches!(
                                next_state,
                                crate::model::WorkerLifecycle::Blocked
                                    | crate::model::WorkerLifecycle::Quota
                                    | crate::model::WorkerLifecycle::Error
                            ) {
                                alert_rec = Some(wr.clone());
                            }
                        }
                        if changed_here {
                            workers_changed = true;
                        }
                        if let Some(wr) = alert_rec {
                            let already = s.worker_alert_dedup.get(&wid).copied();
                            if already != Some(next_state) {
                                s.worker_alert_dedup.insert(wid.clone(), next_state);
                                s.emit_beam("main-worker", "leader", SignalTone::Alert);
                                if let Some(leader) = leader_sess.clone() {
                                    let msg = crate::workers::build_worker_alert_prompt(
                                        &wr,
                                        next_state,
                                        next_note.as_deref(),
                                        &bin_path,
                                    );
                                    alerts_to_send.push((leader, msg));
                                }
                            }
                        } else if !matches!(
                            next_state,
                            crate::model::WorkerLifecycle::Blocked
                                | crate::model::WorkerLifecycle::Quota
                                | crate::model::WorkerLifecycle::Error
                        ) {
                            s.worker_alert_dedup.remove(&wid);
                        }
                    }
                }
                for (leader, msg) in alerts_to_send {
                    leader.send_input(&msg, true);
                }
                if workers_changed {
                    (actions_w.refresh_workers)();
                }

                // Lightweight background Boss auto-brief & `Fwd` direct-chat watcher.
                let poll_job = {
                    let mut s = st.borrow_mut();
                    let active_boss = s.active_boss_tab().cloned();
                    let has_running_boss = active_boss
                        .as_ref()
                        .is_some_and(|t| s.app_stage.boss_tab(&t.id).is_some());
                    let manual_brief = s.boss_brief_pending_key.is_some();
                    let due = s
                        .boss_last_poll_at
                        .is_none_or(|t| t.elapsed() >= Duration::from_secs(3));
                    if s.boss_cdp_opt_in
                        && has_running_boss
                        && !s.boss_poll_in_flight
                        && !s.boss_busy
                        && (manual_brief || due)
                        && let Some(btab) = active_boss
                    {
                        let pdir = s.boss_profile_dir();
                        let auto_mode = s.active_ws().boss_auto_mode;
                        let auto_fwd = s.active_ws().boss_auto_forward_direct;
                        let manual = s.boss_brief_pending_key.take().is_some();
                        let rt_snap = s
                            .boss_tab_states
                            .entry(btab.id.clone())
                            .or_default()
                            .clone();
                        if manual {
                            s.boss_tab_states
                                .entry(btab.id.clone())
                                .or_default()
                                .reset_manual_hold();
                        }
                        // Fail closed: never poll or send while halted on AuthOrChallenge or Paused.
                        let blocked_by_fsm = !manual
                            && matches!(
                                rt_snap.fsm,
                                crate::cdp::BossCdpFsm::AuthOrChallenge
                                    | crate::cdp::BossCdpFsm::Paused
                            );
                        let cooldown_ok = manual
                            || rt_snap
                                .can_start_automated_turn(std::time::Instant::now())
                                .is_ok();
                        let already_briefed = rt_snap.briefed;
                        let brief_text = format!(
                            "{}Acknowledge briefly in 1 concise line that you understand your role as Boss and await instructions (omit VERDICT: on casual chat).",
                            boss_brief_for_state(&s)
                        );
                        let can_auto_brief =
                            manual || (auto_mode && !already_briefed && cooldown_ok);
                        if !blocked_by_fsm && (can_auto_brief || auto_fwd) {
                            s.boss_poll_in_flight = true;
                            s.boss_last_poll_at = Some(std::time::Instant::now());
                            let cancel = std::sync::Arc::clone(&s.boss_cancel);
                            let rounds_used = s.boss_rounds_used;
                            let max_rounds = s.active_ws().boss_max_rounds.max(1);
                            Some((
                                btab.id,
                                btab.label,
                                btab.url,
                                pdir,
                                manual,
                                auto_mode,
                                already_briefed,
                                cooldown_ok,
                                auto_fwd,
                                brief_text,
                                rt_snap.fold_injected_url,
                                cancel,
                                rounds_used,
                                max_rounds,
                            ))
                        } else {
                            s.boss_last_poll_at = Some(std::time::Instant::now());
                            None
                        }
                    } else {
                        None
                    }
                };
                if let Some((
                    tab_id,
                    tab_label,
                    url_hint,
                    pdir,
                    manual,
                    auto_mode,
                    already_briefed,
                    cooldown_ok,
                    auto_fwd,
                    brief_text,
                    fold_url_done,
                    cancel,
                    rounds_used,
                    max_rounds,
                )) = poll_job
                {
                    let (tx, rx) = mpsc::channel();
                    std::thread::spawn(move || {
                        let Some(port) = crate::cdp::discover_embedded_cdp_port(&pdir) else {
                            let _ = tx.send((
                                None,
                                None,
                                None,
                                None,
                                None,
                                None,
                                Some("CDP port unavailable — detached".to_string()),
                            ));
                            return;
                        };
                        let target =
                            match crate::cdp::select_boss_target_safe(port, url_hint.as_deref()) {
                                Ok(crate::cdp::BossTargetSelection::Attached(t)) => t,
                                Ok(crate::cdp::BossTargetSelection::AuthOrChallenge(reason)) => {
                                    let _ = tx.send((
                                        Some(port),
                                        None,
                                        Some(crate::cdp::BossPageProbe {
                                            state: crate::cdp::BossPageState::NeedsLogin,
                                            url: url_hint.unwrap_or_default(),
                                            title: String::new(),
                                            input_found: false,
                                            is_streaming: false,
                                            msg_count: 0,
                                            last_reply: String::new(),
                                            reason: Some(reason),
                                        }),
                                        None,
                                        None,
                                        None,
                                        None,
                                    ));
                                    return;
                                }
                                Err(e) => {
                                    let _ = tx.send((
                                        Some(port),
                                        None,
                                        None,
                                        None,
                                        None,
                                        None,
                                        Some(e),
                                    ));
                                    return;
                                }
                            };
                        let Ok(probe) = crate::cdp::probe_boss_page_for_url(
                            &target.ws_url,
                            url_hint.as_deref().or(Some(&target.url)),
                        ) else {
                            let _ = tx.send((
                                Some(port),
                                Some(target.ws_url),
                                None,
                                None,
                                None,
                                None,
                                Some("WebSocket dropped — re-attaching".to_string()),
                            ));
                            return;
                        };
                        let do_brief = (manual
                            && probe.state == crate::cdp::BossPageState::Ready
                            && probe.input_found
                            && !probe.is_streaming)
                            || (cooldown_ok
                                && crate::cdp::should_auto_brief(
                                    &probe,
                                    already_briefed,
                                    auto_mode,
                                    false,
                                ));
                        if do_brief {
                            let res = crate::cdp::send_and_wait_boss_reply(
                                port,
                                url_hint.as_deref(),
                                &brief_text,
                                90,
                                &cancel,
                            );
                            let post_probe = crate::cdp::probe_boss_page_for_url(
                                &target.ws_url,
                                url_hint.as_deref().or(Some(&target.url)),
                            )
                            .ok();
                            let folded = if let Some(ref pp) = post_probe
                                && pp.state == crate::cdp::BossPageState::Ready
                            {
                                crate::cdp::inject_packet_fold(
                                    &target.ws_url,
                                    &pp.url,
                                    url_hint.as_deref(),
                                )
                                .ok()
                                .filter(|&ok| ok)
                                .map(|_| pp.url.clone())
                            } else {
                                None
                            };
                            let _ = tx.send((
                                Some(port),
                                Some(target.ws_url),
                                Some(probe),
                                Some(res),
                                post_probe,
                                folded,
                                None,
                            ));
                            return;
                        }
                        let folded = if probe.state == crate::cdp::BossPageState::Ready
                            && fold_url_done.as_deref() != Some(probe.url.as_str())
                        {
                            crate::cdp::inject_packet_fold(
                                &target.ws_url,
                                &probe.url,
                                url_hint.as_deref(),
                            )
                            .ok()
                            .filter(|&ok| ok)
                            .map(|_| probe.url.clone())
                        } else {
                            None
                        };
                        let _ = tx.send((
                            Some(port),
                            Some(target.ws_url),
                            Some(probe),
                            None,
                            None,
                            folded,
                            None,
                        ));
                    });
                    let st_p = Rc::clone(&st);
                    let ref_l = Rc::clone(&actions_w.refresh_leader);
                    let sync_log = Rc::clone(&actions_w.sync_work_log);
                    glib::timeout_add_local(Duration::from_millis(200), move || {
                        match rx.try_recv() {
                            Ok((
                                maybe_port,
                                maybe_ws,
                                maybe_probe,
                                maybe_brief_res,
                                post_probe,
                                folded_url,
                                detach_err,
                            )) => {
                                let mut fwd_to_leader = None;
                                let mut need_refresh = false;
                                let mut need_log = false;
                                let now = std::time::Instant::now();
                                {
                                    let mut s = st_p.borrow_mut();
                                    s.boss_poll_in_flight = false;
                                    if let Some(reason) = detach_err {
                                        s.boss_tab_states
                                            .entry(tab_id.clone())
                                            .or_default()
                                            .mark_detached(Some(reason));
                                    } else {
                                        let rt =
                                            s.boss_tab_states.entry(tab_id.clone()).or_default();
                                        rt.port = maybe_port;
                                        rt.ws_url = maybe_ws;
                                        if let Some(fu) = folded_url {
                                            rt.fold_injected_url = Some(fu);
                                        }
                                    }
                                    if let Some(bres) = maybe_brief_res {
                                        if bres.state == crate::cdp::BossPageState::Ready
                                            && !bres.cancelled
                                            && !bres.timed_out
                                        {
                                            let rt = s
                                                .boss_tab_states
                                                .entry(tab_id.clone())
                                                .or_default();
                                            rt.briefed = true;
                                            rt.fsm = crate::cdp::BossCdpFsm::Ready;
                                            rt.last_turn_at = Some(now);
                                            if let Some(pp) = post_probe {
                                                let h =
                                                    (!pp.last_reply.trim().is_empty()).then(|| {
                                                        crate::cdp::fnv1a_64(
                                                            pp.last_reply.trim().as_bytes(),
                                                        )
                                                    });
                                                rt.baseline_recorded = true;
                                                rt.baseline_url = Some(pp.url.clone());
                                                rt.target_url = Some(pp.url);
                                                rt.last_reply_hash = h;
                                                rt.last_forwarded_hash = h;
                                                rt.reply_stable_since = Some(now);
                                            }
                                            s.boss_last_status =
                                                Some(format!("{tab_label} · Briefed"));
                                            let eid = format!(
                                                "evt-boss-brief-{}",
                                                s.active_ws().events.len() + 1
                                            );
                                            s.active_ws_mut().push_event_dedup(Event {
                                                event_id: eid,
                                                request_id: "req-boss".to_string(),
                                                from_panel_id: Some("leader".to_string()),
                                                to_panel_id: Some("work-log".to_string()),
                                                connection_id: Some("conn-leader-log".to_string()),
                                                from_label: "Leader".to_string(),
                                                to_label: "Boss".to_string(),
                                                kind: EventKind::LocalAction,
                                                summary: format!(
                                                    "Briefed Boss ({tab_label}) with [PF::BRIEF]"
                                                ),
                                                timestamp: local_hhmm_now(),
                                                source: "boss".to_string(),
                                                artifact_ids: Vec::new(),
                                                action_used: Some("boss_brief".to_string()),
                                            });
                                            s.emit_beam("leader", "work-log", SignalTone::Call);
                                            need_log = true;
                                        } else if matches!(
                                            bres.state,
                                            crate::cdp::BossPageState::NeedsLogin
                                                | crate::cdp::BossPageState::ChallengeBlocked
                                        ) {
                                            let msg = bres
                                                .reason
                                                .unwrap_or_else(|| bres.state.label().to_string());
                                            s.boss_tab_states
                                                .entry(tab_id.clone())
                                                .or_default()
                                                .mark_auth_or_challenge(msg.clone());
                                            s.boss_last_status = Some(msg);
                                        } else if let Some(r) = bres.reason {
                                            s.boss_last_status = Some(r);
                                        }
                                        need_refresh = true;
                                    } else if let Some(probe) = maybe_probe {
                                        if matches!(
                                            probe.state,
                                            crate::cdp::BossPageState::NeedsLogin
                                                | crate::cdp::BossPageState::ChallengeBlocked
                                        ) {
                                            let msg = probe
                                                .reason
                                                .clone()
                                                .unwrap_or_else(|| probe.state.label().to_string());
                                            s.boss_tab_states
                                                .entry(tab_id.clone())
                                                .or_default()
                                                .mark_auth_or_challenge(msg.clone());
                                            s.boss_last_status = Some(msg);
                                            need_refresh = true;
                                        } else {
                                            let maybe_reply = {
                                                let rt = s
                                                    .boss_tab_states
                                                    .entry(tab_id.clone())
                                                    .or_default();
                                                crate::cdp::evaluate_protocol_fwd(rt, &probe, now)
                                            };
                                            if auto_fwd
                                                && !s.boss_busy
                                                && rounds_used < max_rounds
                                                && let Some(reply) = maybe_reply
                                            {
                                                let verdict =
                                                    crate::cdp::parse_boss_verdict(&reply);
                                                s.boss_last_verdict = Some(verdict.clone());
                                                match verdict.decision {
                                                    crate::cdp::BossDecision::Stop => {
                                                        s.active_ws_mut().boss_auto_mode = false;
                                                        s.boss_rounds_used = 0;
                                                        s.boss_cancel.store(
                                                            true,
                                                            std::sync::atomic::Ordering::Relaxed,
                                                        );
                                                        s.boss_last_status = Some(
                                                            "Boss VERDICT: STOP · Auto paused"
                                                                .to_string(),
                                                        );
                                                        need_refresh = true;
                                                    }
                                                    _ => {
                                                        if s.is_leader_live() {
                                                            s.boss_rounds_used += 1;
                                                            let rnow = s.boss_rounds_used;
                                                            if verdict.decision
                                                                == crate::cdp::BossDecision::NeedInfo
                                                            {
                                                                s.boss_last_status = Some(
                                                                    "Boss → Leader (fetching info…)"
                                                                        .to_string(),
                                                                );
                                                            }
                                                            let preview = crate::cdp::truncate_line(
                                                                &reply, 68,
                                                            );
                                                            let eid = format!(
                                                                "evt-boss-fwd-{}",
                                                                s.active_ws().events.len() + 1
                                                            );
                                                            s.active_ws_mut().push_event_dedup(Event {
                                                                event_id: eid,
                                                                request_id: "req-boss-fwd".to_string(),
                                                                from_panel_id: Some("leader".to_string()),
                                                                to_panel_id: Some("work-log".to_string()),
                                                                connection_id: Some("conn-leader-log".to_string()),
                                                                from_label: "Boss".to_string(),
                                                                to_label: "Leader".to_string(),
                                                                kind: EventKind::Returned,
                                                                summary: format!(
                                                                    "Fwd Boss → Leader ({rnow}/{max_rounds}): {preview}"
                                                                ),
                                                                timestamp: local_hhmm_now(),
                                                                source: "boss".to_string(),
                                                                artifact_ids: Vec::new(),
                                                                action_used: Some("boss_fwd".to_string()),
                                                            });
                                                            s.emit_beam(
                                                                "leader",
                                                                "work-log",
                                                                SignalTone::Return,
                                                            );
                                                            let msg = format!(
                                                                "[BOSS DIRECT REPLY ({rnow}/{max_rounds}) from {tab_label}]\n{reply}\n[/BOSS DIRECT REPLY]"
                                                            );
                                                            fwd_to_leader = Some((
                                                                s.session(Role::Leader).clone(),
                                                                msg,
                                                            ));
                                                            need_log = true;
                                                            need_refresh = true;
                                                        }
                                                    }
                                                }
                                            }
                                        }
                                    }
                                }
                                if let Some((leader, msg)) = fwd_to_leader {
                                    leader.send_input(&msg, true);
                                }
                                if need_refresh {
                                    ref_l();
                                }
                                if need_log {
                                    sync_log();
                                }
                                glib::ControlFlow::Break
                            }
                            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                            Err(mpsc::TryRecvError::Disconnected) => {
                                st_p.borrow_mut().boss_poll_in_flight = false;
                                glib::ControlFlow::Break
                            }
                        }
                    });
                }
            }
            glib::ControlFlow::Continue
        });
        state.borrow_mut().proc_watch_timer = Some(proc_source);
    }

    // ResizeWatcher fires on the always-visible container so narrow->wide transitions restore the board.
    {
        let st = Rc::clone(&state);
        let mw = main_win.clone();
        let sync_a = Rc::clone(&call_sync_all);
        view_watcher.on_resize(Rc::new(move |w, h| {
            let fit = st.borrow().active_ws().prefs.fit_to_window;
            let t = BoardTransform::compute(w as f64, h as f64, fit);
            let text_scale = system_text_scale(&mw);
            let next_narrow = t.is_narrow(text_scale);
            let changed = {
                let mut s = st.borrow_mut();
                if s.is_narrow_active != next_narrow {
                    s.is_narrow_active = next_narrow;
                    if !next_narrow {
                        s.force_board_when_narrow = false;
                    }
                    true
                } else {
                    false
                }
            };
            if changed {
                sync_a();
            }
        }));
    }

    // Also store latest board transform for pointer drag delta scaling
    {
        let tr_ref = Rc::clone(&transform_ref);
        board_layout.update_data(|d| {
            d.on_transform = Some(Rc::new(move |transform| {
                tr_ref.set(transform);
            }));
        });
    }

    // Topbar Fit toggle
    {
        let st = Rc::clone(&state);
        let guard = Rc::clone(&refreshing_guard);
        let save_s = Rc::clone(&save_and_sync);
        fit_btn.connect_toggled(move |btn| {
            if guard.get() {
                return;
            }
            {
                let mut s = st.borrow_mut();
                s.active_ws_mut().prefs.fit_to_window = btn.is_active();
                if !btn.is_active() {
                    s.force_board_when_narrow = true;
                }
            }
            save_s();
        });
    }

    // Topbar Transparent toggle
    {
        let st = Rc::clone(&state);
        let guard = Rc::clone(&refreshing_guard);
        let save_s = Rc::clone(&save_and_sync);
        transparent_btn.connect_toggled(move |btn| {
            if guard.get() {
                return;
            }
            {
                let mut s = st.borrow_mut();
                s.active_ws_mut().prefs.canvas_surface = if btn.is_active() {
                    CanvasSurface::Transparent
                } else {
                    CanvasSurface::Solid
                };
            }
            save_s();
        });
    }

    // Retry save button
    {
        let save_s = Rc::clone(&save_and_sync);
        retry_save_btn.connect_clicked(move |_| save_s());
    }

    // Example replay controls
    let start_replay_timer = {
        let st = Rc::clone(&state);
        let sync_a = Rc::clone(&call_sync_all);
        let pulse = Rc::clone(&trigger_delivery_pulse);
        Rc::new(move || {
            if let Some(old) = st.borrow_mut().replay_timer.take() {
                old.remove();
            }
            let st_t = Rc::clone(&st);
            let sync_t = Rc::clone(&sync_a);
            let pulse_t = Rc::clone(&pulse);
            let tid = glib::timeout_add_local(Duration::from_millis(850), move || {
                let (still_playing, stepped) = {
                    let mut s = st_t.borrow_mut();
                    if let Some(ex) = s.example.as_mut() {
                        if ex.playback == ReplayPlayback::Playing {
                            let ok = ex.step_forward();
                            let play = ex.playback == ReplayPlayback::Playing;
                            (play, ok)
                        } else {
                            (false, false)
                        }
                    } else {
                        (false, false)
                    }
                };
                if stepped {
                    sync_t();
                    pulse_t();
                } else {
                    sync_t();
                }
                if still_playing {
                    glib::ControlFlow::Continue
                } else {
                    st_t.borrow_mut().replay_timer = None;
                    glib::ControlFlow::Break
                }
            });
            st.borrow_mut().replay_timer = Some(tid);
        })
    };

    let enter_example_replay: Rc<dyn Fn()> = {
        let st = Rc::clone(&state);
        let sync_a = Rc::clone(&call_sync_all);
        let start_t = Rc::clone(&start_replay_timer);
        Rc::new(move || {
            {
                let mut s = st.borrow_mut();
                close_popouts_safely(&mut s);
                let assets = s.asset_paths.clone();
                let mut session = ExampleSession::new(assets, true);
                session.workspace.prefs = s.personal.prefs.clone();
                s.example = Some(session);
                s.focused_panel_id = None;
            }
            sync_a();
            start_t();
        })
    };

    {
        let st = Rc::clone(&state);
        let sync_a = Rc::clone(&call_sync_all);
        let start_t = Rc::clone(&start_replay_timer);
        ex_play_btn.connect_clicked(move |_| {
            let should_start = {
                let mut s = st.borrow_mut();
                if let Some(ex) = s.example.as_mut() {
                    match ex.playback {
                        ReplayPlayback::Playing => {
                            ex.playback = ReplayPlayback::Paused;
                            if let Some(t) = s.replay_timer.take() {
                                t.remove();
                            }
                            false
                        }
                        ReplayPlayback::Paused | ReplayPlayback::Completed => {
                            if ex.step_index >= ex.total_steps {
                                ex.reset(true);
                            } else {
                                ex.playback = ReplayPlayback::Playing;
                            }
                            true
                        }
                    }
                } else {
                    false
                }
            };
            sync_a();
            if should_start {
                start_t();
            }
        });
    }
    {
        let st = Rc::clone(&state);
        let sync_a = Rc::clone(&call_sync_all);
        let pulse = Rc::clone(&trigger_delivery_pulse);
        ex_step_btn.connect_clicked(move |_| {
            let stepped = {
                let mut s = st.borrow_mut();
                if let Some(t) = s.replay_timer.take() {
                    t.remove();
                }
                if let Some(ex) = s.example.as_mut() {
                    if ex.playback == ReplayPlayback::Playing {
                        ex.playback = ReplayPlayback::Paused;
                    }
                    ex.step_forward()
                } else {
                    false
                }
            };
            sync_a();
            if stepped {
                pulse();
            }
        });
    }
    {
        let enter_ex = Rc::clone(&enter_example_replay);
        ex_restart_btn.connect_clicked(move |_| enter_ex());
    }
    {
        let st = Rc::clone(&state);
        let sync_a = Rc::clone(&call_sync_all);
        ex_exit_btn.connect_clicked(move |_| {
            {
                let mut s = st.borrow_mut();
                if let Some(t) = s.replay_timer.take() {
                    t.remove();
                }
                if let Some(t) = s.delivery_anim_timer.take() {
                    t.remove();
                }
                s.example = None;
                s.focused_panel_id = None;
            }
            close_all_popouts(&st);
            sync_a();
        });
    }

    // Window-level keyboard shortcuts (Ctrl+1..8, Esc, Move/Resize with keys)
    {
        let st = Rc::clone(&state);
        let cards_c = Rc::clone(&cards);
        let select_p = Rc::clone(&select_panel);
        let exit_f = Rc::clone(&exit_focus);
        let sync_l = Rc::clone(&call_sync_layout);
        let save_s = Rc::clone(&save_and_sync);
        let push_u = Rc::clone(&actions.push_undo);
        let mw_ref = main_win.clone();
        let pal_cb = Rc::clone(&open_command_palette);

        let key_ctrl = gtk::EventControllerKey::new();
        key_ctrl.set_propagation_phase(gtk::PropagationPhase::Capture);
        key_ctrl.connect_key_pressed(move |_, key, _, mods| {
            // Let focused embedded Wayland apps receive every shortcut unmodified.
            if focus_in_stage_surface(&mw_ref) {
                return glib::Propagation::Proceed;
            }

            // Ctrl+K opens Command Palette from anywhere
            if mods.contains(gdk::ModifierType::CONTROL_MASK)
                && (key == gdk::Key::k || key == gdk::Key::K)
            {
                pal_cb();
                return glib::Propagation::Stop;
            }

            // Ctrl+1..Ctrl+9 selects slot 1..9
            if mods.contains(gdk::ModifierType::CONTROL_MASK)
                && let Some(slot) = key_to_slot(key)
                && let Some(kind) = PanelKind::from_slot(slot)
            {
                let pid = kind.default_id().to_string();
                select_p(pid.clone());
                if let Some(card) = cards_c.borrow().get(&pid) {
                    card.focus_header();
                }
                return glib::Propagation::Stop;
            }

            // Active Keyboard Move / Resize mode
            let op_opt = st.borrow().keyboard_op.clone();
            if let Some(op) = op_opt {
                let step = if mods.contains(gdk::ModifierType::SHIFT_MASK) {
                    1.0
                } else {
                    8.0
                };
                match key {
                    gdk::Key::Left | gdk::Key::Right | gdk::Key::Up | gdk::Key::Down => {
                        let (dx, dy) = match key {
                            gdk::Key::Left => (-step, 0.0),
                            gdk::Key::Right => (step, 0.0),
                            gdk::Key::Up => (0.0, -step),
                            gdk::Key::Down => (0.0, step),
                            _ => (0.0, 0.0),
                        };
                        {
                            let mut s = st.borrow_mut();
                            if let Some(p) = s.active_ws_mut().panel_mut(&op.panel_id) {
                                p.rect = match op.kind {
                                    KeyboardOpKind::Move => clamp_move_rect(BoardRect {
                                        x: p.rect.x + dx,
                                        y: p.rect.y + dy,
                                        w: p.rect.w,
                                        h: p.rect.h,
                                    }),
                                    KeyboardOpKind::Resize => clamp_resize_rect(BoardRect {
                                        x: p.rect.x,
                                        y: p.rect.y,
                                        w: p.rect.w + dx,
                                        h: p.rect.h + dy,
                                    }),
                                };
                            }
                        }
                        sync_l();
                        return glib::Propagation::Stop;
                    }
                    gdk::Key::Return | gdk::Key::KP_Enter => {
                        let changed = st
                            .borrow()
                            .active_ws()
                            .panel(&op.panel_id)
                            .is_some_and(|p| p.rect != op.original_rect);
                        if changed {
                            // Record undo of original_rect before commit
                            let current_rect =
                                st.borrow().active_ws().panel(&op.panel_id).map(|p| p.rect);
                            if let Some(cr) = current_rect {
                                if let Some(p) =
                                    st.borrow_mut().active_ws_mut().panel_mut(&op.panel_id)
                                {
                                    p.rect = op.original_rect;
                                }
                                push_u();
                                if let Some(p) =
                                    st.borrow_mut().active_ws_mut().panel_mut(&op.panel_id)
                                {
                                    p.rect = cr;
                                }
                            }
                        }
                        st.borrow_mut().keyboard_op = None;
                        save_s();
                        return glib::Propagation::Stop;
                    }
                    gdk::Key::Escape => {
                        {
                            let mut s = st.borrow_mut();
                            if let Some(p) = s.active_ws_mut().panel_mut(&op.panel_id) {
                                p.rect = op.original_rect;
                            }
                            s.keyboard_op = None;
                        }
                        sync_l();
                        return glib::Propagation::Stop;
                    }
                    _ => {}
                }
            }

            // Escape exits Focus view when not typing inside a text input
            if key == gdk::Key::Escape && !focus_in_text_input(&mw_ref) {
                let is_focused = st.borrow().focused_panel_id.is_some();
                if is_focused {
                    exit_f();
                    return glib::Propagation::Stop;
                }
            }

            glib::Propagation::Proceed
        });
        main_win.add_controller(key_ctrl);
    }

    // On close: flush autosave, cancel timers, and close all native popout windows cleanly.
    {
        let st = Rc::clone(&state);
        main_win.connect_close_request(move |_| {
            {
                let mut s = st.borrow_mut();
                if let Some(t) = s.replay_timer.take() {
                    t.remove();
                }
                if let Some(t) = s.delivery_anim_timer.take() {
                    t.remove();
                }
                if let Some(t) = s.autosave_timer.take() {
                    t.remove();
                }
                if let Some(t) = s.ipc_poll_timer.take() {
                    t.remove();
                }
                if let Some(t) = s.proc_watch_timer.take() {
                    t.remove();
                }
                if let Some(t) = s.stage_sync_timer.take() {
                    t.remove();
                }
                if let Some(t) = s.stage_event_source.take() {
                    t.remove();
                }
                STAGE_EVENT_HOOK.with(|slot| {
                    *slot.borrow_mut() = None;
                });
                s.stage_views.clear();
                s.app_stage.shutdown_all();
                s.ipc_server.take();
                s.shutdown_all_sessions();
            }
            close_all_popouts(&st);
            st.borrow_mut().save_personal_now();
            glib::Propagation::Proceed
        });
    }

    let handle = BoardHandle {
        main_win: main_win.clone(),
        enter_example_replay: Rc::clone(&enter_example_replay),
    };
    *existing_win.borrow_mut() = Some(handle);

    sync_all_impl();
    if start_example {
        enter_example_replay();
    }
    {
        let st_map = Rc::clone(&state);
        main_win.connect_map(move |_| {
            let surf = st_map.borrow().active_ws().prefs.canvas_surface;
            apply_hyprland_surface_props_force(surf, true);
            // Hyprland registers the window class shortly after Wayland map; retry to ensure no_blur=1 sticks.
            for delay_ms in [250u64, 900u64] {
                let st_retry = Rc::clone(&st_map);
                glib::timeout_add_local_once(Duration::from_millis(delay_ms), move || {
                    let s = st_retry.borrow().active_ws().prefs.canvas_surface;
                    apply_hyprland_surface_props_force(s, true);
                });
            }
        });
    }
    main_win.present();
}

#[derive(Clone)]
pub struct BoardHandle {
    pub main_win: gtk::ApplicationWindow,
    enter_example_replay: Rc<dyn Fn()>,
}

impl BoardHandle {
    pub fn start_example_replay(&self) {
        (self.enter_example_replay)();
    }
}

fn close_popouts_safely(st: &mut AppState) {
    let wins: Vec<gtk::ApplicationWindow> = st.popout_windows.drain().map(|(_, w)| w).collect();
    st.detached_panels.clear();
    for w in wins {
        w.destroy();
    }
}

fn rebuild_workspace_popover(
    popover: &gtk::Popover,
    state: &SharedState,
    actions: &AppActions,
    sync_all: &Rc<dyn Fn()>,
) {
    let box_v = gtk::Box::new(gtk::Orientation::Vertical, 4);
    box_v.set_margin_top(6);
    box_v.set_margin_bottom(6);
    box_v.set_margin_start(6);
    box_v.set_margin_end(6);

    let (is_ex, surface, reduced, has_undo) = {
        let s = state.borrow();
        let ws = s.active_ws();
        (
            s.is_example_mode(),
            ws.prefs.canvas_surface,
            ws.prefs.reduced_motion,
            !s.undo_stack.is_empty(),
        )
    };

    let replay_btn = make_pop_btn("Replay example");
    {
        let pop = popover.clone();
        let st_c = Rc::clone(state);
        let sync = Rc::clone(sync_all);
        replay_btn.connect_clicked(move |_| {
            pop.popdown();
            {
                let mut s = st_c.borrow_mut();
                close_popouts_safely(&mut s);
                let assets = s.asset_paths.clone();
                let mut session = ExampleSession::new(assets, false);
                session.workspace.prefs = s.personal.prefs.clone();
                s.example = Some(session);
                s.focused_panel_id = None;
            }
            sync();
        });
    }
    box_v.append(&replay_btn);

    if is_ex {
        let ret_btn = make_pop_btn("Return to personal workspace");
        let pop = popover.clone();
        let st_c = Rc::clone(state);
        let sync = Rc::clone(sync_all);
        ret_btn.connect_clicked(move |_| {
            pop.popdown();
            {
                let mut s = st_c.borrow_mut();
                if let Some(t) = s.replay_timer.take() {
                    t.remove();
                }
                s.example = None;
                s.focused_panel_id = None;
            }
            close_all_popouts(&st_c);
            sync();
        });
        box_v.append(&ret_btn);
    }

    let sep1 = gtk::Separator::new(gtk::Orientation::Horizontal);
    box_v.append(&sep1);

    let surface_lbl = match surface {
        CanvasSurface::Solid => "Use transparent desktop canvas",
        CanvasSurface::Transparent => "Use solid graphite canvas",
    };
    let surface_btn = make_pop_btn(surface_lbl);
    {
        let pop = popover.clone();
        let st_c = Rc::clone(state);
        let save_s = Rc::clone(&actions.save_and_sync);
        surface_btn.connect_clicked(move |_| {
            pop.popdown();
            {
                let mut s = st_c.borrow_mut();
                let next = match s.active_ws().prefs.canvas_surface {
                    CanvasSurface::Solid => CanvasSurface::Transparent,
                    CanvasSurface::Transparent => CanvasSurface::Solid,
                };
                s.active_ws_mut().prefs.canvas_surface = next;
            }
            save_s();
        });
    }
    box_v.append(&surface_btn);

    let motion_btn = gtk::CheckButton::with_label("Reduced motion");
    motion_btn.set_active(reduced);
    {
        let st_c = Rc::clone(state);
        let save_s = Rc::clone(&actions.save_and_sync);
        let pop = popover.clone();
        motion_btn.connect_toggled(move |b| {
            pop.popdown();
            {
                let mut s = st_c.borrow_mut();
                s.active_ws_mut().prefs.reduced_motion = b.is_active();
            }
            save_s();
        });
    }
    box_v.append(&motion_btn);

    let sep2 = gtk::Separator::new(gtk::Orientation::Horizontal);
    box_v.append(&sep2);

    let tidy_pop_btn = make_pop_btn("Tidy studio layout");
    {
        let pop = popover.clone();
        let st_c = Rc::clone(state);
        let save_s = Rc::clone(&actions.save_and_sync);
        tidy_pop_btn.connect_clicked(move |_| {
            pop.popdown();
            st_c.borrow_mut().apply_tidy_studio_layout();
            save_s();
        });
    }
    box_v.append(&tidy_pop_btn);

    let restore_btn = make_pop_btn("Restore sketch layout");
    {
        let pop = popover.clone();
        let st_c = Rc::clone(state);
        let save_s = Rc::clone(&actions.save_and_sync);
        restore_btn.connect_clicked(move |_| {
            pop.popdown();
            {
                let mut s = st_c.borrow_mut();
                s.restore_sketch_layout();
            }
            save_s();
        });
    }
    box_v.append(&restore_btn);

    let undo_btn = make_pop_btn("Undo layout change");
    undo_btn.set_sensitive(has_undo);
    {
        let pop = popover.clone();
        let st_c = Rc::clone(state);
        let save_s = Rc::clone(&actions.save_and_sync);
        undo_btn.connect_clicked(move |_| {
            pop.popdown();
            let undone = st_c.borrow_mut().pop_undo();
            if undone {
                save_s();
            }
        });
    }
    box_v.append(&undo_btn);

    popover.set_child(Some(&box_v));
}

fn rebuild_panels_popover(popover: &gtk::Popover, state: &SharedState, actions: &AppActions) {
    let box_v = gtk::Box::new(gtk::Orientation::Vertical, 4);
    box_v.set_margin_top(6);
    box_v.set_margin_bottom(6);
    box_v.set_margin_start(6);
    box_v.set_margin_end(6);

    let panels_snapshot: Vec<(String, u8, String, bool)> = {
        let s = state.borrow();
        let ws = s.active_ws();
        PanelKind::ALL
            .into_iter()
            .filter_map(|k| ws.panel(k.default_id()))
            .map(|p| (p.id.clone(), p.slot, s.display_panel_title(p), p.visible))
            .collect()
    };

    for (pid, slot, title, visible) in panels_snapshot {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let chk = gtk::CheckButton::with_label(&format!("{slot}. {title}"));
        chk.set_active(visible);
        chk.set_hexpand(true);
        {
            let pid_c = pid.clone();
            let st_c = Rc::clone(state);
            let save_s = Rc::clone(&actions.save_and_sync);
            chk.connect_toggled(move |b| {
                {
                    let mut s = st_c.borrow_mut();
                    s.push_undo();
                    if let Some(p) = s.active_ws_mut().panel_mut(&pid_c) {
                        p.visible = b.is_active();
                    }
                }
                save_s();
            });
        }

        let focus_b = gtk::Button::with_label("Focus");
        focus_b.add_css_class("pw-link-btn");
        {
            let pid_c = pid.clone();
            let focus_cb = Rc::clone(&actions.focus_panel);
            let pop = popover.clone();
            focus_b.connect_clicked(move |_| {
                pop.popdown();
                focus_cb(pid_c.clone());
            });
        }

        row.append(&chk);
        row.append(&focus_b);
        box_v.append(&row);
    }

    popover.set_child(Some(&box_v));
}

fn rebuild_wire_bar(
    bar: &gtk::Box,
    conn_id: Option<&str>,
    state: &SharedState,
    actions: &AppActions,
) {
    while let Some(ch) = bar.first_child() {
        bar.remove(&ch);
    }

    let Some(cid) = conn_id else {
        bar.set_visible(false);
        return;
    };

    let info = {
        let s = state.borrow();
        let ws = s.active_ws();
        ws.connections.iter().find(|c| c.id == cid).map(|c| {
            let from_t = ws
                .panel(&c.from.panel_id)
                .map(|p| p.title.clone())
                .unwrap_or_else(|| c.from.panel_id.clone());
            let to_t = ws
                .panel(&c.to.panel_id)
                .map(|p| p.title.clone())
                .unwrap_or_else(|| c.to.panel_id.clone());
            let matching_evt = ws
                .events
                .iter()
                .rev()
                .find(|e| e.connection_id.as_deref() == Some(cid))
                .cloned();
            let handoff_brief = matching_evt
                .as_ref()
                .and_then(|e| ws.handoffs.iter().find(|h| h.request_id == e.request_id))
                .map(|h| (h.brief.clone(), h.returned_artifact_ids.clone()));
            let files: Vec<(String, String)> = handoff_brief
                .as_ref()
                .map(|(_, aids)| {
                    aids.iter()
                        .filter_map(|aid| {
                            ws.artifact(aid)
                                .map(|a| (a.id.clone(), a.display_name.clone()))
                        })
                        .collect()
                })
                .unwrap_or_default();
            (
                c.id.clone(),
                c.from.panel_id.clone(),
                c.relationship.clone(),
                from_t,
                to_t,
                matching_evt,
                handoff_brief.map(|(b, _)| b),
                files,
            )
        })
    };

    let Some((id, from_pid, rel, from_t, to_t, evt_opt, brief_opt, files)) = info else {
        bar.set_visible(false);
        return;
    };

    bar.set_visible(true);
    let title = gtk::Label::new(Some(&format!("{from_t} · {to_t} — {rel}")));
    title.add_css_class("pw-body-text");
    title.set_halign(gtk::Align::Start);
    bar.append(&title);

    if let Some(evt) = evt_opt {
        let ev_lbl = gtk::Label::new(Some(&format!("Latest: {}", evt.summary)));
        ev_lbl.add_css_class("pw-mono-accent");
        ev_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
        bar.append(&ev_lbl);
    } else if let Some(brief) = brief_opt {
        let b_lbl = gtk::Label::new(Some(&brief));
        b_lbl.add_css_class("pw-muted-text");
        b_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
        bar.append(&b_lbl);
    }

    for (aid, name) in files {
        let fbtn = gtk::Button::with_label(&name);
        fbtn.add_css_class("pw-link-btn");
        let open_cb = Rc::clone(&actions.select_artifact_on_work_surface);
        fbtn.connect_clicked(move |_| open_cb(aid.clone()));
        bar.append(&fbtn);
    }

    let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    spacer.set_hexpand(true);
    bar.append(&spacer);

    let edit_btn = gtk::Button::with_label("Edit");
    edit_btn.add_css_class("pw-action-btn");
    {
        let cb = Rc::clone(&actions.open_connections_dialog);
        let pid = from_pid;
        edit_btn.connect_clicked(move |_| cb(pid.clone()));
    }

    let close_btn = gtk::Button::with_label("×");
    close_btn.add_css_class("pw-panel-menu-btn");
    {
        let st_c = Rc::clone(state);
        let sync = Rc::clone(&actions.sync_all);
        let _ = id;
        close_btn.connect_clicked(move |_| {
            st_c.borrow_mut().active_ws_mut().selected_connection_id = None;
            sync();
        });
    }

    bar.append(&edit_btn);
    bar.append(&close_btn);
}

fn rebuild_focus_page(
    page: &gtk::Box,
    panel_id: &str,
    state: &SharedState,
    actions: &AppActions,
    scroll_positions: &Rc<RefCell<HashMap<String, f64>>>,
) {
    while let Some(ch) = page.first_child() {
        page.remove(&ch);
    }

    let (title, kind) = {
        let s = state.borrow();
        let Some(p) = s.active_ws().panel(panel_id) else {
            return;
        };
        (s.display_panel_title(p), p.kind)
    };

    let hdr = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    hdr.add_css_class("pw-topbar");

    let back_btn = gtk::Button::with_label("← Back to board (Esc)");
    back_btn.add_css_class("pw-action-btn");
    let exit_cb = Rc::clone(&actions.exit_focus);
    back_btn.connect_clicked(move |_| exit_cb());

    let lbl = gtk::Label::new(Some(&title));
    lbl.add_css_class("pw-topbar-title");
    lbl.set_hexpand(true);
    lbl.set_halign(gtk::Align::Start);

    let pop_btn = gtk::Button::with_label("Pop out");
    pop_btn.add_css_class("pw-action-btn");
    {
        let pid = panel_id.to_string();
        let pop_cb = Rc::clone(&actions.popout_panel);
        let exit_c = Rc::clone(&actions.exit_focus);
        pop_btn.connect_clicked(move |_| {
            exit_c();
            pop_cb(pid.clone());
        });
    }

    hdr.append(&back_btn);
    hdr.append(&lbl);
    hdr.append(&pop_btn);
    page.append(&hdr);

    let card_frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
    card_frame.add_css_class("pw-panel-card");
    card_frame.set_vexpand(true);
    card_frame.set_hexpand(true);
    card_frame.set_margin_top(12);
    card_frame.set_margin_bottom(12);
    card_frame.set_margin_start(12);
    card_frame.set_margin_end(12);

    let body = build_panel_body(
        panel_id,
        kind,
        ViewMode::Full,
        state,
        actions,
        scroll_positions,
    );
    card_frame.append(&body);
    page.append(&card_frame);
}

fn rebuild_narrow_page(
    page: &gtk::Box,
    panel_id: &str,
    state: &SharedState,
    actions: &AppActions,
    scroll_positions: &Rc<RefCell<HashMap<String, f64>>>,
) {
    while let Some(ch) = page.first_child() {
        page.remove(&ch);
    }

    let hdr = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    hdr.add_css_class("pw-topbar");

    let picker_scroll = gtk::ScrolledWindow::new();
    picker_scroll.set_hexpand(true);
    picker_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Never);
    let tabs = gtk::Box::new(gtk::Orientation::Horizontal, 4);

    let panel_list: Vec<(String, String, crate::model::PanelKind)> = {
        let s = state.borrow();
        let ws = s.active_ws();
        PanelKind::ALL
            .into_iter()
            .filter_map(|k| ws.panel(k.default_id()))
            .filter(|p| p.visible)
            .map(|p| (p.id.clone(), s.display_panel_title(p), p.kind))
            .collect()
    };

    for (pid, title, _) in &panel_list {
        let b = gtk::Button::with_label(title);
        b.add_css_class("pw-topbar-btn");
        if pid == panel_id {
            b.add_css_class("pw-primary");
            b.add_css_class("pw-action-btn");
        }
        let pid_c = pid.clone();
        let st_c = Rc::clone(state);
        let sync = Rc::clone(&actions.sync_all);
        b.connect_clicked(move |_| {
            st_c.borrow_mut().narrow_panel_id = Some(pid_c.clone());
            sync();
        });
        tabs.append(&b);
    }
    picker_scroll.set_child(Some(&tabs));

    let back_board_btn = gtk::Button::with_label("Back to board");
    back_board_btn.add_css_class("pw-action-btn");
    {
        let st_c = Rc::clone(state);
        let sync = Rc::clone(&actions.sync_all);
        back_board_btn.connect_clicked(move |_| {
            {
                let mut s = st_c.borrow_mut();
                s.force_board_when_narrow = true;
                s.active_ws_mut().prefs.fit_to_window = false;
            }
            sync();
        });
    }

    hdr.append(&picker_scroll);
    hdr.append(&back_board_btn);
    page.append(&hdr);

    let active = panel_list
        .into_iter()
        .find(|(id, _, _)| id == panel_id)
        .unwrap_or_else(|| {
            (
                "leader".to_string(),
                "Leader".to_string(),
                PanelKind::Leader,
            )
        });

    let card_frame = gtk::Box::new(gtk::Orientation::Vertical, 0);
    card_frame.add_css_class("pw-panel-card");
    card_frame.set_vexpand(true);
    card_frame.set_hexpand(true);
    card_frame.set_margin_top(10);
    card_frame.set_margin_bottom(10);
    card_frame.set_margin_start(10);
    card_frame.set_margin_end(10);

    let body = build_panel_body(
        &active.0,
        active.2,
        ViewMode::Full,
        state,
        actions,
        scroll_positions,
    );
    card_frame.append(&body);
    page.append(&card_frame);
}

fn make_pop_btn(label: &str) -> gtk::Button {
    let btn = gtk::Button::with_label(label);
    btn.set_has_frame(false);
    btn.add_css_class("pw-row-item");
    if let Some(lbl) = btn.child().and_then(|c| c.downcast::<gtk::Label>().ok()) {
        lbl.set_halign(gtk::Align::Start);
        lbl.add_css_class("pw-body-text");
    }
    btn
}

fn key_to_slot(key: gdk::Key) -> Option<u8> {
    match key {
        gdk::Key::_1 | gdk::Key::KP_1 => Some(1),
        gdk::Key::_2 | gdk::Key::KP_2 => Some(2),
        gdk::Key::_3 | gdk::Key::KP_3 => Some(3),
        gdk::Key::_4 | gdk::Key::KP_4 => Some(4),
        gdk::Key::_5 | gdk::Key::KP_5 => Some(5),
        gdk::Key::_6 | gdk::Key::KP_6 => Some(6),
        gdk::Key::_7 | gdk::Key::KP_7 => Some(7),
        gdk::Key::_8 | gdk::Key::KP_8 => Some(8),
        gdk::Key::_9 | gdk::Key::KP_9 => Some(9),
        gdk::Key::_0 | gdk::Key::KP_0 => Some(10),
        _ => None,
    }
}

fn focus_in_stage_surface(win: &gtk::ApplicationWindow) -> bool {
    gtk::prelude::GtkWindowExt::focus(win)
        .is_some_and(|w| w.is::<crate::ui::stage_view::StageSurfaceView>())
}

fn focus_in_text_input(win: &gtk::ApplicationWindow) -> bool {
    gtk::prelude::GtkWindowExt::focus(win).is_some_and(|w| {
        w.is::<gtk::Entry>()
            || w.is::<gtk::TextView>()
            || w.is::<gtk::Text>()
            || w.is::<crate::ui::terminal_view::TerminalView>()
            || w.is::<crate::ui::stage_view::StageSurfaceView>()
    })
}

fn gtk_animations_enabled() -> bool {
    gtk::Settings::default()
        .map(|s| s.is_gtk_enable_animations())
        .unwrap_or(true)
}

fn system_text_scale(win: &gtk::ApplicationWindow) -> f64 {
    let dpi = win.settings().gtk_xft_dpi();
    if dpi > 0 {
        (dpi as f64 / (96.0 * 1024.0)).max(1.0)
    } else {
        1.0
    }
}

fn upsert_seat_in_ws(ws: &mut crate::model::WorkspaceData, seat: Seat) {
    if let Some(existing) = ws.seats.iter_mut().find(|s| s.role == seat.role) {
        *existing = seat;
    } else {
        ws.seats.push(seat);
    }
}

fn resolve_any_role(raw: &str) -> Result<Role, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "leader" | "boss" => Ok(Role::Leader),
        "main" | "main-worker" | "main_worker" | "primary" => Ok(Role::MainWorker),
        "desk" | "desk-worker" | "desk_worker" | "secondary" | "sol" => Ok(Role::DeskWorker),
        other => Err(format!(
            "Unknown role '{other}'; expected 'leader', 'main', or 'desk'"
        )),
    }
}

fn resolve_worker_role(worker: &str) -> Result<Role, String> {
    match worker.trim().to_ascii_lowercase().as_str() {
        "main" | "main-worker" | "main_worker" | "primary" => Ok(Role::MainWorker),
        "desk" | "desk-worker" | "desk_worker" | "secondary" | "sol" => Ok(Role::DeskWorker),
        other => Err(format!(
            "Unknown worker '{other}'; expected 'main' or 'desk'"
        )),
    }
}

fn role_panel_kind(role: Role) -> PanelKind {
    match role {
        Role::Leader => PanelKind::Leader,
        Role::MainWorker => PanelKind::MainWorker,
        Role::DeskWorker => PanelKind::DeskWorker,
    }
}

fn worker_status_entry(s: &AppState, role: Role) -> Value {
    let sess = s.session(role);
    let (cols, rows) = sess.dimensions();
    let seat = s.active_ws().seat_for_role(role);
    let target_id = match role {
        Role::MainWorker => "seat-main-worker",
        Role::DeskWorker => "seat-desk-worker",
        Role::Leader => "seat-leader",
    };
    let short_id = if role == Role::DeskWorker {
        "desk"
    } else {
        "main"
    };
    let handoffs: Vec<&Handoff> = s
        .active_ws()
        .handoffs
        .iter()
        .filter(|h| {
            h.assigned_seat_id == target_id
                || h.assigned_seat_id == short_id
                || seat.is_some_and(|st| st.instance_id == h.assigned_seat_id)
        })
        .collect();
    json!({
        "role": role.panel_id(),
        "label": role.label(),
        "seat": seat,
        "live_harness": s.live_harness(role),
        "turn_state": s.turn_state(role),
        "ms_since_last_output": sess.ms_since_last_output(),
        "shell_running": sess.shell_pid().is_some(),
        "shell_pid": sess.shell_pid(),
        "tui_active": sess.is_tui_active(),
        "dimensions": { "cols": cols, "rows": rows },
        "handoffs": handoffs,
        "screen_tail": sess.read_screen_text(16),
    })
}

fn workspace_status_json(s: &AppState) -> Value {
    let ws = s.active_ws();
    json!({
        "workspace_id": ws.workspace_id,
        "workspace_title": ws.name,
        "is_example": s.is_example_mode(),
        "auto_greet": s.auto_greet,
        "auto_failover": s.failover.auto_failover,
        "failover_profiles": s.failover.profiles,
        "built_bridges": s.bridge_registry.bridges,
        "live_harnesses": {
            "leader": s.live_harness(Role::Leader),
            "main-worker": s.live_harness(Role::MainWorker),
            "desk-worker": s.live_harness(Role::DeskWorker),
        },
        "turn_states": {
            "leader": s.turn_state(Role::Leader),
            "main-worker": s.turn_state(Role::MainWorker),
            "desk-worker": s.turn_state(Role::DeskWorker),
        },
        "seats": ws.seats,
        "rules": ws.rules,
        "pins": ws.pins,
        "bridges": ws.bridges,
        "artifacts": ws.artifacts.iter().map(|a| json!({
            "id": a.id,
            "name": a.display_name,
            "path": a.path,
            "preview_type": a.preview_type,
        })).collect::<Vec<_>>(),
        "handoffs": ws.handoffs,
        "panels": ws.panels.iter().map(|p| json!({
            "id": p.id,
            "slot": p.slot,
            "title": p.title,
            "visible": p.visible,
        })).collect::<Vec<_>>(),
        "recent_events": ws.events.iter().rev().take(12).collect::<Vec<_>>(),
    })
}

fn compute_card_visual_mode(s: &AppState, pid: &str, selected: bool) -> CardVisualMode {
    let role_opt = match pid {
        "leader" => Some(Role::Leader),
        "main-worker" => Some(Role::MainWorker),
        "desk-worker" => Some(Role::DeskWorker),
        _ => None,
    };
    if let Some(role) = role_opt {
        return match s.turn_state(role).state {
            AgentTurnState::Working => CardVisualMode::Working,
            AgentTurnState::Blocked => CardVisualMode::Blocked,
            AgentTurnState::RateLimited => CardVisualMode::Quota,
            _ => {
                if selected {
                    CardVisualMode::Selected
                } else {
                    CardVisualMode::Idle
                }
            }
        };
    }
    if pid == "work-surface"
        && let Some(aid) = s.active_ws().active_work_artifact_id.as_deref()
        && let Some(art) = s.active_ws().artifact(aid)
        && art.path.starts_with("/run/media/")
    {
        let path = Path::new(&art.path);
        if !path.exists() && detect_unmounted_disk_label(path).is_some() {
            return CardVisualMode::Attention;
        }
    }
    if selected {
        CardVisualMode::Selected
    } else {
        CardVisualMode::Idle
    }
}

fn refresh_single_card(
    cards_c: &Rc<RefCell<HashMap<String, PanelCardView>>>,
    panel_id: &str,
    kind: PanelKind,
    st: &SharedState,
    actions: &AppActions,
    sp: &Rc<RefCell<HashMap<String, f64>>>,
) {
    if let Some(card) = cards_c.borrow().get(panel_id) {
        card.refresh_body(kind, st, actions, sp);
    }
}

fn find_terminal_view_descendant(
    w: &gtk::Widget,
) -> Option<crate::ui::terminal_view::TerminalView> {
    if let Ok(tv) = w
        .clone()
        .downcast::<crate::ui::terminal_view::TerminalView>()
    {
        return Some(tv);
    }
    let mut child = w.first_child();
    while let Some(c) = child {
        if let Some(found) = find_terminal_view_descendant(&c) {
            return Some(found);
        }
        child = c.next_sibling();
    }
    None
}

fn refresh_agent_card_preserving_focus(
    cards_c: &Rc<RefCell<HashMap<String, PanelCardView>>>,
    role: Role,
    st: &SharedState,
    actions: &AppActions,
    sp: &Rc<RefCell<HashMap<String, f64>>>,
) {
    if let Some(card) = cards_c.borrow().get(role.panel_id()).cloned() {
        let had_focus = card
            .root
            .root()
            .and_then(|r| r.focus())
            .is_some_and(|fw| fw == card.root || fw.is_ancestor(&card.root));
        card.refresh_body(role.panel_kind(), st, actions, sp);
        if had_focus && let Some(tv) = find_terminal_view_descendant(card.root.upcast_ref()) {
            tv.grab_focus();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_pf_ipc_request(
    req: PfRequest,
    rep_tx: mpsc::SyncSender<PfResponse>,
    st: &SharedState,
    cards_c: &Rc<RefCell<HashMap<String, PanelCardView>>>,
    sp: &Rc<RefCell<HashMap<String, f64>>>,
    actions_c: &AppActions,
    sync_chrome: &Rc<dyn Fn()>,
    sync_log: &Rc<dyn Fn()>,
    sync_layout: &Rc<dyn Fn()>,
) {
    match req {
        PfRequest::BossStatus => {
            let (
                profile_dir,
                active_boss,
                has_embedded,
                auto_mode,
                auto_fwd,
                rounds,
                max_rounds,
                busy,
                last_status,
                last_verdict,
                last_council,
                fsm,
            ) = {
                let s = st.borrow();
                let ws = s.active_ws();
                let boss = s.active_boss_tab().cloned();
                let emb = boss
                    .as_ref()
                    .is_some_and(|t| s.app_stage.boss_tab(&t.id).is_some());
                let fsm = boss
                    .as_ref()
                    .and_then(|t| s.boss_tab_states.get(&t.id))
                    .map(|rt| rt.fsm)
                    .unwrap_or(crate::cdp::BossCdpFsm::Detached);
                (
                    s.boss_profile_dir(),
                    boss,
                    emb,
                    ws.boss_auto_mode,
                    ws.boss_auto_forward_direct,
                    s.boss_rounds_used,
                    ws.boss_max_rounds.max(1),
                    s.boss_busy,
                    s.boss_last_status.clone(),
                    s.boss_last_verdict.clone(),
                    s.boss_last_council_summary.clone(),
                    fsm,
                )
            };
            let url_hint = active_boss.as_ref().and_then(|t| t.url.clone());
            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let port = crate::cdp::discover_embedded_cdp_port(&profile_dir);
                let probe = port.and_then(|p| {
                    let tgt = crate::cdp::select_boss_page_target(p, url_hint.as_deref()).ok()?;
                    crate::cdp::probe_boss_page_for_url(
                        &tgt.ws_url,
                        url_hint.as_deref().or(Some(&tgt.url)),
                    )
                    .ok()
                });
                let _ = tx.send((port, probe));
            });
            let st_c = Rc::clone(st);
            let ref_l = Rc::clone(&actions_c.refresh_leader);
            glib::timeout_add_local(Duration::from_millis(80), move || match rx.try_recv() {
                Ok((port, probe)) => {
                    if let Some(ref pr) = probe {
                        let status_s = pr.reason.clone().unwrap_or_else(|| {
                            format!("{} · CDP :{}", pr.state.label(), port.unwrap_or(0))
                        });
                        st_c.borrow_mut().boss_last_status = Some(status_s);
                        ref_l();
                    }
                    let _ = rep_tx.send(PfResponse::ok(json!({
                        "tab": active_boss,
                        "embedded_running": has_embedded,
                        "cdp_port": port,
                        "fsm": fsm,
                        "auto_mode": auto_mode,
                        "auto_forward_direct": auto_fwd,
                        "busy": busy,
                        "round": rounds,
                        "max_rounds": max_rounds,
                        "last_status": last_status,
                        "last_verdict": last_verdict,
                        "last_council": last_council,
                        "page": probe,
                    })));
                    glib::ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(mpsc::TryRecvError::Disconnected) => {
                    let _ = rep_tx.send(PfResponse::err("Boss probe channel disconnected"));
                    glib::ControlFlow::Break
                }
            });
        }
        PfRequest::BossEvidence => {
            let pkt = {
                let s = st.borrow();
                let proj = infer_workspace_project_dir(s.active_ws());
                crate::cdp::build_evidence_packet(s.active_ws(), proj.as_deref(), false)
            };
            let _ = rep_tx.send(PfResponse::ok(json!({ "evidence": pkt })));
        }
        PfRequest::BossCouncil {
            prompt,
            timeout_secs,
        } => {
            handle_boss_council_async(
                &prompt,
                timeout_secs,
                rep_tx,
                st,
                &actions_c.refresh_leader,
                sync_log,
            );
        }
        PfRequest::ConnectorsList => {
            let data = st.borrow().connectors.describe_json();
            let _ = rep_tx.send(PfResponse::ok(data));
        }
        PfRequest::ConnectorCall {
            connector,
            tool,
            args_json,
            confirmed,
        } => {
            let Some(cid) = crate::connectors::ConnectorId::parse(&connector) else {
                let _ = rep_tx.send(PfResponse::err(format!("Unknown connector: {connector}")));
                return;
            };
            let parsed_args: Value = args_json
                .as_deref()
                .and_then(|s| serde_json::from_str(s).ok())
                .unwrap_or_else(|| json!({}));
            let outcome = {
                let mut s = st.borrow_mut();
                let root = s.store.root_dir().to_path_buf();
                let proj = infer_workspace_project_dir(s.active_ws());
                let out = s
                    .connectors
                    .invoke(cid, &tool, &parsed_args, confirmed, proj.as_deref());
                let _ = s.connectors.save(&root);
                out
            };
            (actions_c.refresh_connectors)();
            match outcome {
                crate::connectors::ConnectorCallOutcome::Executed(v) => {
                    let _ = rep_tx.send(PfResponse::ok(v));
                }
                crate::connectors::ConnectorCallOutcome::NeedsConfirmation(act) => {
                    let _ = rep_tx.send(PfResponse::ok(json!({
                        "status": "needs_confirmation",
                        "action": act,
                    })));
                }
                crate::connectors::ConnectorCallOutcome::Blocked(msg)
                | crate::connectors::ConnectorCallOutcome::Error(msg) => {
                    let _ = rep_tx.send(PfResponse::err(msg));
                }
            }
        }
        PfRequest::LayerHealth => {
            let data = build_layer_health_json(&st.borrow());
            let _ = rep_tx.send(PfResponse::ok(data));
        }
        PfRequest::BossOpen { target } => {
            let tgt = target.unwrap_or_default();
            (actions_c.open_boss_tab)(tgt);
            let s = st.borrow();
            let boss = s.active_boss_tab().cloned();
            let err = s.boss_last_status.clone();
            let emb = boss
                .as_ref()
                .is_some_and(|t| s.app_stage.boss_tab(&t.id).is_some());
            if emb {
                let _ = rep_tx.send(PfResponse::ok(json!({
                    "opened": true,
                    "tab": boss,
                    "profile_dir": s.boss_profile_dir().display().to_string(),
                })));
            } else {
                let _ =
                    rep_tx.send(PfResponse::err(err.unwrap_or_else(|| {
                        "Failed to launch embedded Boss tab".to_string()
                    })));
            }
        }
        PfRequest::BossStop => {
            {
                let mut s = st.borrow_mut();
                s.boss_cancel
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                s.boss_rounds_used = 0;
                s.boss_busy = false;
                for rt in s.boss_tab_states.values_mut() {
                    rt.reset_manual_hold();
                }
                s.boss_last_status = Some("Stopped".to_string());
            }
            (actions_c.refresh_leader)();
            let _ = rep_tx.send(PfResponse::ok(json!({ "stopped": true, "round": 0 })));
        }
        PfRequest::BossAsk {
            prompt,
            target,
            include_context,
            include_evidence,
            timeout_secs,
        } => {
            let prep = {
                let mut s = st.borrow_mut();
                let active_tid = s.active_boss_tab().map(|t| t.id.clone());
                let gate_err = active_tid
                    .as_deref()
                    .and_then(|id| s.boss_tab_states.get(id))
                    .and_then(|rt| rt.can_start_automated_turn(std::time::Instant::now()).err());
                if !s.active_ws().boss_auto_mode {
                    Err(
                        "Boss Auto mode is paused — toggle Auto ON in the Leader tab bar."
                            .to_string(),
                    )
                } else if s.boss_busy {
                    Err("Boss is already processing a request — wait or click Stop.".to_string())
                } else if let Some(msg) = gate_err {
                    Err(msg)
                } else {
                    let max_r = s.active_ws().boss_max_rounds.max(1);
                    if s.boss_rounds_used >= max_r {
                        Err(format!(
                            "Reached max Boss review rounds ({}/{max_r}). Click Auto or run boss-stop to reset.",
                            s.boss_rounds_used
                        ))
                    } else {
                        let pdir = s.boss_profile_dir();
                        let url_hint = target
                            .as_deref()
                            .and_then(|t| crate::cdp::resolve_boss_target(t).map(|(_, u)| u))
                            .or_else(|| s.active_boss_tab().and_then(|t| t.url.clone()));
                        let mut full_prompt = String::new();
                        if include_context {
                            full_prompt.push_str(&boss_brief_for_state(&s));
                        }
                        if include_evidence {
                            let proj = infer_workspace_project_dir(s.active_ws());
                            let want_shots = s
                                .boss_last_verdict
                                .as_ref()
                                .is_some_and(crate::cdp::BossVerdict::wants_screenshot)
                                || prompt.to_ascii_lowercase().contains("screenshot");
                            full_prompt.push_str(&crate::cdp::build_evidence_packet(
                                s.active_ws(),
                                proj.as_deref(),
                                want_shots,
                            ));
                        }
                        full_prompt.push_str(&prompt);
                        s.boss_busy = true;
                        s.boss_rounds_used += 1;
                        if let Some(ref tid) = active_tid {
                            let rt = s.boss_tab_states.entry(tid.clone()).or_default();
                            rt.fsm = crate::cdp::BossCdpFsm::Sending;
                            rt.last_turn_at = Some(std::time::Instant::now());
                        }
                        s.boss_cancel
                            .store(false, std::sync::atomic::Ordering::Relaxed);
                        s.boss_last_status =
                            Some(format!("Boss reviewing ({}/{max_r})…", s.boss_rounds_used));
                        let cancel = std::sync::Arc::clone(&s.boss_cancel);
                        s.emit_beam("leader", "work-log", SignalTone::Call);
                        Ok((
                            active_tid,
                            pdir,
                            url_hint,
                            full_prompt,
                            s.boss_rounds_used,
                            max_r,
                            cancel,
                        ))
                    }
                }
            };
            let (active_tid, pdir, url_hint, full_prompt, round_n, max_r, cancel) = match prep {
                Ok(v) => v,
                Err(msg) => {
                    let _ = rep_tx.send(PfResponse::err(msg));
                    return;
                }
            };
            (actions_c.refresh_leader)();

            let (tx, rx) = mpsc::channel();
            std::thread::spawn(move || {
                let res = match crate::cdp::discover_embedded_cdp_port(&pdir) {
                    Some(port) => crate::cdp::send_and_wait_boss_reply(
                        port,
                        url_hint.as_deref(),
                        &full_prompt,
                        timeout_secs,
                        &cancel,
                    ),
                    None => crate::cdp::BossAskResult {
                        state: crate::cdp::BossPageState::NotOpen,
                        url: url_hint.unwrap_or_default(),
                        title: String::new(),
                        reply: String::new(),
                        elapsed_ms: 0,
                        cancelled: false,
                        timed_out: false,
                        reason: Some(
                            "Embedded Boss Chrome is not running yet — open the Boss tab or call boss-open first."
                                .to_string(),
                        ),
                    },
                };
                let _ = tx.send(res);
            });

            let st_c = Rc::clone(st);
            let ref_l = Rc::clone(&actions_c.refresh_leader);
            let sync_log_c = Rc::clone(sync_log);
            glib::timeout_add_local(Duration::from_millis(120), move || match rx.try_recv() {
                Ok(res) => {
                    let verdict = crate::cdp::parse_boss_verdict(&res.reply);
                    {
                        let mut s = st_c.borrow_mut();
                        s.boss_busy = false;
                        s.boss_last_verdict = Some(verdict.clone());
                        if let Some(ref tid) = active_tid {
                            let rt = s.boss_tab_states.entry(tid.clone()).or_default();
                            rt.last_turn_at = Some(std::time::Instant::now());
                            if matches!(
                                res.state,
                                crate::cdp::BossPageState::NeedsLogin
                                    | crate::cdp::BossPageState::ChallengeBlocked
                            ) {
                                rt.mark_auth_or_challenge(
                                    res.reason
                                        .clone()
                                        .unwrap_or_else(|| res.state.label().to_string()),
                                );
                            } else if res.state == crate::cdp::BossPageState::Ready {
                                rt.fsm = crate::cdp::BossCdpFsm::Ready;
                            } else {
                                rt.mark_detached(res.reason.clone());
                            }
                        }
                        let mut tone = SignalTone::Return;
                        let verdict_tag = verdict.decision.label();
                        match verdict.decision {
                            crate::cdp::BossDecision::NeedInfo => {
                                s.boss_last_status =
                                    Some("Boss → Leader (fetching info…)".to_string());
                            }
                            crate::cdp::BossDecision::Stop => {
                                s.active_ws_mut().boss_auto_mode = false;
                                s.boss_rounds_used = 0;
                                s.boss_cancel
                                    .store(true, std::sync::atomic::Ordering::Relaxed);
                                tone = SignalTone::Alert;
                                s.boss_last_status =
                                    Some("Boss VERDICT: STOP · Auto paused".to_string());
                            }
                            crate::cdp::BossDecision::Approve => {
                                s.boss_rounds_used = 0;
                                s.boss_last_status =
                                    Some("Boss VERDICT: APPROVE · Loop closed".to_string());
                            }
                            crate::cdp::BossDecision::Revise => {
                                s.boss_last_status =
                                    Some(format!("Boss VERDICT: REVISE ({round_n}/{max_r})"));
                            }
                            crate::cdp::BossDecision::Unknown => {
                                s.boss_last_status = res
                                    .reason
                                    .clone()
                                    .or_else(|| Some(format!("Boss replied ({round_n}/{max_r})")));
                            }
                        }
                        let eid = format!("evt-boss-ask-{}", s.active_ws().events.len() + 1);
                        let summary = if let Some(r) = &res.reason {
                            format!("Boss ({round_n}/{max_r}): {r}")
                        } else {
                            let preview: String = res.reply.chars().take(64).collect();
                            format!("Boss [{verdict_tag}] ({round_n}/{max_r}): {preview}")
                        };
                        s.active_ws_mut().push_event_dedup(Event {
                            event_id: eid,
                            request_id: "req-boss".to_string(),
                            from_panel_id: Some("leader".to_string()),
                            to_panel_id: Some("work-log".to_string()),
                            connection_id: Some("conn-leader-log".to_string()),
                            from_label: "Boss".to_string(),
                            to_label: "Leader".to_string(),
                            kind: if res.reason.is_some() {
                                EventKind::LocalAction
                            } else {
                                EventKind::Returned
                            },
                            summary,
                            timestamp: local_hhmm_now(),
                            source: "boss".to_string(),
                            artifact_ids: Vec::new(),
                            action_used: Some("ask_boss".to_string()),
                        });
                        s.emit_beam("leader", "work-log", tone);
                    }
                    ref_l();
                    sync_log_c();
                    if res.reason.is_some() && res.reply.is_empty() {
                        let _ = rep_tx.send(PfResponse::err(
                            res.reason
                                .clone()
                                .unwrap_or_else(|| "Boss request failed".to_string()),
                        ));
                    } else {
                        let _ = rep_tx.send(PfResponse::ok(json!({
                            "state": res.state,
                            "url": res.url,
                            "title": res.title,
                            "reply": res.reply,
                            "verdict": verdict,
                            "elapsed_ms": res.elapsed_ms,
                            "cancelled": res.cancelled,
                            "timed_out": res.timed_out,
                            "reason": res.reason,
                            "round": round_n,
                            "max_rounds": max_r,
                        })));
                    }
                    glib::ControlFlow::Break
                }
                Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
                Err(mpsc::TryRecvError::Disconnected) => {
                    st_c.borrow_mut().boss_busy = false;
                    ref_l();
                    let _ = rep_tx.send(PfResponse::err("Boss worker thread disconnected"));
                    glib::ControlFlow::Break
                }
            });
        }
        PfRequest::WaitWorker {
            worker,
            timeout_secs,
        } => {
            let role = match resolve_worker_role(&worker) {
                Ok(r) => r,
                Err(e) => {
                    let _ = rep_tx.send(PfResponse::err(e));
                    return;
                }
            };
            let clamped = timeout_secs.clamp(1, 300);
            let mut s = st.borrow_mut();
            let ts = s.turn_state(role).clone();
            let ms_out = s.session(role).ms_since_last_output();
            let can_immediate = matches!(
                ts.state,
                AgentTurnState::Blocked | AgentTurnState::RateLimited
            ) || (ts.state == AgentTurnState::ReadyForTurn
                && ms_out >= 1_200
                && !s.agy_hook_turn_active(role)
                && !s.is_dispatch_settling(role));
            if can_immediate {
                let tail = s.session(role).read_screen_text(40);
                let _ = rep_tx.send(PfResponse::ok(json!({
                    "worker": role.panel_id(),
                    "timed_out": false,
                    "turn_state": ts,
                    "ms_since_last_output": ms_out,
                    "screen_tail": tail,
                })));
                return;
            }
            let dispatched_recently = s.is_dispatch_settling(role);
            let saw_working = ts.state == AgentTurnState::Working;
            s.pending_waits.push(PendingWorkerWait {
                role,
                saw_working,
                created_at: Instant::now(),
                dispatched_recently,
                deadline: Instant::now() + Duration::from_secs(clamped),
                rep_tx,
            });
        }
        PfRequest::BridgeBuild { slug } => {
            st.borrow_mut().emit_beam("leader", "pit", SignalTone::Call);
            let root_dir = st.borrow().store.root_dir().to_path_buf();
            let (tx, rx) = mpsc::channel();
            let slug_w = slug.clone();
            std::thread::spawn(move || {
                let res = build_and_register_bridge(&root_dir, &slug_w);
                let _ = tx.send((slug_w, res));
            });
            let st_b = Rc::clone(st);
            let cards_b = Rc::clone(cards_c);
            let sp_b = Rc::clone(sp);
            let act_b = actions_c.clone();
            let log_b = Rc::clone(sync_log);
            glib::timeout_add_local(Duration::from_millis(50), move || {
                let Ok((slug_done, res)) = rx.try_recv() else {
                    return glib::ControlFlow::Continue;
                };
                let resp = {
                    let mut s = st_b.borrow_mut();
                    s.reload_bridge_registry();
                    let is_ex = s.is_example_mode();
                    match res {
                        Ok(meta) => {
                            s.emit_beam("pit", "app-bridges", SignalTone::Return);
                            let ws = s.active_ws_mut();
                            sync_built_bridge_into_ws(ws, &meta);
                            let eid = format!("evt-bridge-built-{}", ws.events.len() + 1);
                            ws.push_event_dedup(Event {
                                event_id: eid,
                                request_id: format!("req-bridge-{slug_done}"),
                                from_panel_id: Some("pit".to_string()),
                                to_panel_id: Some("app-bridges".to_string()),
                                connection_id: None,
                                from_label: "Bridge maker".to_string(),
                                to_label: "App bridges".to_string(),
                                kind: EventKind::Delivered,
                                summary: format!("Built Rust bridge: {}", meta.name),
                                timestamp: local_hhmm_now(),
                                source: "bridge-maker".to_string(),
                                artifact_ids: Vec::new(),
                                action_used: Some("pf_bridge_build".to_string()),
                            });
                            if !is_ex {
                                s.save_personal_now();
                            }
                            PfResponse::ok(json!({ "bridge": meta }))
                        }
                        Err(err) => {
                            s.emit_beam("pit", "leader", SignalTone::Alert);
                            PfResponse::err(err)
                        }
                    }
                };
                refresh_single_card(&cards_b, "pit", PanelKind::Pit, &st_b, &act_b, &sp_b);
                refresh_single_card(
                    &cards_b,
                    "app-bridges",
                    PanelKind::AppBridges,
                    &st_b,
                    &act_b,
                    &sp_b,
                );
                log_b();
                let _ = rep_tx.send(resp);
                glib::ControlFlow::Break
            });
        }
        PfRequest::BridgeCall {
            slug,
            action,
            args_json,
        } => {
            st.borrow_mut()
                .emit_beam("leader", "app-bridges", SignalTone::Call);
            let root_dir = st.borrow().store.root_dir().to_path_buf();
            let (tx, rx) = mpsc::channel();
            let slug_w = slug.clone();
            let act_w = action.clone();
            std::thread::spawn(move || {
                let parsed = args_json
                    .as_deref()
                    .and_then(|s| serde_json::from_str::<Value>(s).ok())
                    .unwrap_or_else(|| json!({}));
                let res = invoke_bridge_action(&root_dir, &slug_w, &act_w, &parsed);
                let _ = tx.send((slug_w, act_w, res));
            });
            let st_b = Rc::clone(st);
            let cards_b = Rc::clone(cards_c);
            let sp_b = Rc::clone(sp);
            let act_b = actions_c.clone();
            let log_b = Rc::clone(sync_log);
            glib::timeout_add_local(Duration::from_millis(50), move || {
                let Ok((slug_done, action_done, res)) = rx.try_recv() else {
                    return glib::ControlFlow::Continue;
                };
                let mut touched_surface = false;
                let resp = match res {
                    Ok(val) => {
                        let mut s = st_b.borrow_mut();
                        let is_ex = s.is_example_mode();
                        let mut artifact_ids = Vec::new();
                        if let Some(ap) = val.get("artifact_path").and_then(Value::as_str)
                            && !ap.is_empty()
                        {
                            let aid = add_local_artifact(s.active_ws_mut(), Path::new(ap));
                            s.active_ws_mut().active_work_artifact_id = Some(aid.clone());
                            artifact_ids.push(aid);
                            touched_surface = true;
                        }
                        let summary = val
                            .get("summary")
                            .and_then(Value::as_str)
                            .unwrap_or("Bridge action succeeded")
                            .to_string();
                        let ws = s.active_ws_mut();
                        let eid = format!("evt-bcall-{}", ws.events.len() + 1);
                        ws.push_event_dedup(Event {
                            event_id: eid,
                            request_id: format!("req-bridge-{slug_done}"),
                            from_panel_id: Some("pit".to_string()),
                            to_panel_id: Some(if touched_surface {
                                "work-surface".to_string()
                            } else {
                                "work-log".to_string()
                            }),
                            connection_id: None,
                            from_label: format!("Bridge:{slug_done}"),
                            to_label: if touched_surface {
                                "Work surface".to_string()
                            } else {
                                "Work log".to_string()
                            },
                            kind: EventKind::Delivered,
                            summary,
                            timestamp: local_hhmm_now(),
                            source: "pf-mcp".to_string(),
                            artifact_ids,
                            action_used: Some(action_done),
                        });
                        s.emit_beam("app-bridges", "leader", SignalTone::Return);
                        if touched_surface {
                            s.emit_beam_delayed("leader", "work-surface", SignalTone::Return, 0.42);
                        }
                        if !is_ex {
                            s.save_personal_now();
                        }
                        PfResponse::ok(val)
                    }
                    Err(err) => {
                        st_b.borrow_mut()
                            .emit_beam("app-bridges", "leader", SignalTone::Alert);
                        PfResponse::err(err)
                    }
                };
                if touched_surface {
                    refresh_single_card(
                        &cards_b,
                        "work-surface",
                        PanelKind::WorkSurface,
                        &st_b,
                        &act_b,
                        &sp_b,
                    );
                }
                log_b();
                let _ = rep_tx.send(resp);
                glib::ControlFlow::Break
            });
        }
        other => {
            let resp = handle_pf_sync_request(
                other,
                st,
                cards_c,
                sp,
                actions_c,
                sync_chrome,
                sync_log,
                sync_layout,
            );
            let _ = rep_tx.send(resp);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_pf_sync_request(
    req: PfRequest,
    st: &SharedState,
    cards_c: &Rc<RefCell<HashMap<String, PanelCardView>>>,
    sp: &Rc<RefCell<HashMap<String, f64>>>,
    actions_c: &AppActions,
    sync_chrome: &Rc<dyn Fn()>,
    sync_log: &Rc<dyn Fn()>,
    sync_layout: &Rc<dyn Fn()>,
) -> PfResponse {
    match req {
        PfRequest::GetWorkspace => {
            let s = st.borrow();
            PfResponse::ok(workspace_status_json(&s))
        }
        PfRequest::WorkerStatus { worker } => {
            if let Some(w) = worker.as_deref() {
                let rec_opt = st.borrow().active_ws().find_worker(w).cloned();
                if let Some(rec) = rec_opt {
                    let tail = st
                        .borrow()
                        .worker_sessions
                        .get(&rec.id)
                        .map(|ws| ws.read_screen_text(18))
                        .unwrap_or_default();
                    return PfResponse::ok(json!({
                        "worker": rec,
                        "screen_tail": tail,
                    }));
                }
                match resolve_any_role(w) {
                    Ok(role) => {
                        let out = {
                            let mut s = st.borrow_mut();
                            if role != Role::Leader {
                                s.emit_beam(role.panel_id(), "leader", SignalTone::Info);
                            }
                            worker_status_entry(&s, role)
                        };
                        PfResponse::ok(out)
                    }
                    Err(err) => PfResponse::err(err),
                }
            } else {
                let s = st.borrow();
                let dynamic_workers: Vec<Value> = s
                    .active_ws()
                    .workers
                    .iter()
                    .map(|w| {
                        let running = s.worker_sessions.contains_key(&w.id);
                        json!({
                            "id": w.id,
                            "name": w.name,
                            "cli": w.cli,
                            "model": w.model,
                            "effort": w.effort,
                            "status": w.status.label(),
                            "status_note": w.status_note,
                            "rules": w.rules,
                            "done_count": w.done_count(),
                            "active_task": w.active_task().map(|t| &t.brief),
                            "session_running": running,
                        })
                    })
                    .collect();
                PfResponse::ok(json!({
                    "auto_worker_mode": s.active_ws().auto_worker_mode,
                    "workers": dynamic_workers,
                    "leader": worker_status_entry(&s, Role::Leader),
                }))
            }
        }
        PfRequest::ReadWorkerScreen { worker, tail_lines } => {
            let dyn_wid = st
                .borrow()
                .active_ws()
                .find_worker(&worker)
                .map(|w| w.id.clone());
            if let Some(wid) = dyn_wid {
                let (text, has_fg) = {
                    let mut s = st.borrow_mut();
                    s.emit_beam("main-worker", "leader", SignalTone::Info);
                    let Some(wsess) = s.worker_sessions.get(&wid) else {
                        return PfResponse::ok(json!({
                            "worker": wid,
                            "tui_active": false,
                            "screen": "(worker headless PTY not started yet)",
                        }));
                    };
                    (
                        wsess.read_screen_text(tail_lines.clamp(1, 500)),
                        wsess.has_foreground_child(),
                    )
                };
                return PfResponse::ok(json!({
                    "worker": wid,
                    "tui_active": has_fg,
                    "screen": text,
                }));
            }
            let role = match resolve_any_role(&worker) {
                Ok(r) => r,
                Err(err) => return PfResponse::err(err),
            };
            let (text, cols, rows, tui_active) = {
                let mut s = st.borrow_mut();
                if role != Role::Leader {
                    s.emit_beam(role.panel_id(), "leader", SignalTone::Info);
                }
                let sess = s.session(role);
                let text = sess.read_screen_text(tail_lines.clamp(1, 500));
                let (cols, rows) = sess.dimensions();
                (text, cols, rows, sess.is_tui_active())
            };
            PfResponse::ok(json!({
                "worker": role.panel_id(),
                "tui_active": tui_active,
                "cols": cols,
                "rows": rows,
                "screen": text,
            }))
        }
        PfRequest::SendWorkerInput {
            worker,
            text,
            press_enter,
        } => {
            let dyn_wid = st
                .borrow()
                .active_ws()
                .find_worker(&worker)
                .map(|w| w.id.clone());
            if let Some(wid) = dyn_wid {
                let mut s = st.borrow_mut();
                s.emit_beam("leader", "main-worker", SignalTone::Call);
                let Some(wsess) = s.worker_sessions.get_mut(&wid) else {
                    return PfResponse::err(format!("Worker '{wid}' is not launched yet."));
                };
                wsess.send_input(&text, press_enter);
                return PfResponse::ok(json!({
                    "sent_to": wid,
                    "press_enter": press_enter,
                }));
            }
            let role = match resolve_worker_role(&worker) {
                Ok(r) => r,
                Err(err) => return PfResponse::err(err),
            };
            let sess = {
                let mut s = st.borrow_mut();
                if press_enter {
                    s.mark_dispatched_turn(role);
                }
                s.emit_beam("leader", role.panel_id(), SignalTone::Call);
                s.session(role).clone()
            };
            sess.send_input(&text, press_enter);
            PfResponse::ok(json!({
                "sent_to": role.panel_id(),
                "press_enter": press_enter,
                "tui_active": sess.is_tui_active(),
            }))
        }
        PfRequest::LaunchWorkerHarness { worker, cli, args } => {
            let role = match resolve_worker_role(&worker) {
                Ok(r) => r,
                Err(err) => return PfResponse::err(err),
            };
            let Some(kind) = CliHarnessKind::parse(&cli) else {
                return PfResponse::err(format!("Unsupported harness: {cli}"));
            };
            let (live_opt, has_fg, sess) = {
                let s = st.borrow();
                let sess = s.session(role).clone();
                (
                    s.live_harness(role).cloned(),
                    sess.has_foreground_child(),
                    sess,
                )
            };
            if let Some(cur) = live_opt {
                if cur.cli == kind {
                    return PfResponse::ok(json!({
                        "worker": role.panel_id(),
                        "already_running": true,
                        "cli": kind.cmd_name(),
                        "detected": cur,
                    }));
                }
                return PfResponse::err(format!(
                    "Worker {} already has live {} running; run worker-ctrl-c or worker-reset before switching to {}",
                    role.panel_id(),
                    cur.cli.cmd_name(),
                    kind.cmd_name()
                ));
            }
            if has_fg {
                return PfResponse::err(format!(
                    "Worker {} has an active foreground process; run worker-ctrl-c or worker-reset before launching {}",
                    role.panel_id(),
                    kind.cmd_name()
                ));
            }
            let mut cmd_parts = vec![kind.cmd_name().to_string()];
            for a in args {
                cmd_parts.push(crate::harness_layer::shell_escape_single(&a));
            }
            let cmd_line = cmd_parts.join(" ");
            sess.send_command(&cmd_line);
            {
                let mut s = st.borrow_mut();
                let is_ex = s.is_example_mode();
                let ws = s.active_ws_mut();
                let eid = format!("evt-launch-worker-{}", ws.events.len() + 1);
                ws.push_event_dedup(Event {
                    event_id: eid,
                    request_id: "req-pf-worker-launch".to_string(),
                    from_panel_id: Some("leader".to_string()),
                    to_panel_id: Some(role.panel_id().to_string()),
                    connection_id: None,
                    from_label: "Leader".to_string(),
                    to_label: role.label().to_string(),
                    kind: EventKind::LocalAction,
                    summary: format!("Leader launched {} in {}", kind.cmd_name(), role.label()),
                    timestamp: local_hhmm_now(),
                    source: "pf-mcp".to_string(),
                    artifact_ids: Vec::new(),
                    action_used: Some(kind.cmd_name().to_string()),
                });
                s.emit_beam("leader", role.panel_id(), SignalTone::Call);
                if !is_ex {
                    s.save_personal_now();
                }
            }
            sync_log();
            PfResponse::ok(json!({
                "worker": role.panel_id(),
                "launched": cmd_line,
            }))
        }
        PfRequest::InterruptWorker { worker } => {
            let dyn_wid = st
                .borrow()
                .active_ws()
                .find_worker(&worker)
                .map(|w| w.id.clone());
            if let Some(wid) = dyn_wid {
                if let Some(wsess) = st.borrow().worker_sessions.get(&wid) {
                    wsess.send_ctrl_c();
                    return PfResponse::ok(json!({ "interrupted": wid }));
                }
                return PfResponse::err(format!("Worker '{wid}' has no active process."));
            }
            let role = match resolve_worker_role(&worker) {
                Ok(r) => r,
                Err(err) => return PfResponse::err(err),
            };
            let sess = { st.borrow().session(role).clone() };
            sess.send_ctrl_c();
            PfResponse::ok(json!({ "interrupted": role.panel_id() }))
        }
        PfRequest::ResetWorker { worker } => {
            let dyn_wid = st
                .borrow()
                .active_ws()
                .find_worker(&worker)
                .map(|w| w.id.clone());
            if let Some(wid) = dyn_wid {
                let mut s = st.borrow_mut();
                if let Some(wsess) = s.worker_sessions.get_mut(&wid) {
                    let _ = wsess.restart_shell();
                }
                if let Some(wr) = s.active_ws_mut().find_worker_mut(&wid) {
                    wr.status = crate::model::WorkerLifecycle::Idle;
                    wr.status_note = None;
                }
                drop(s);
                (actions_c.refresh_workers)();
                return PfResponse::ok(json!({ "reset": wid }));
            }
            let role = match resolve_worker_role(&worker) {
                Ok(r) => r,
                Err(err) => return PfResponse::err(err),
            };
            let sess = { st.borrow().session(role).clone() };
            sess.restart_shell();
            st.borrow_mut().set_live_harness(role, None);
            sync_chrome();
            PfResponse::ok(json!({ "reset": role.panel_id() }))
        }
        PfRequest::ReportWorkerResult {
            role: role_str,
            summary,
            artifact_path,
        } => {
            let dyn_worker = st.borrow().active_ws().find_worker(&role_str).cloned();
            if let Some(wrec) = dyn_worker {
                let mut attached_aid: Option<String> = None;
                let (leader_opt, wname, wid) = {
                    let mut s = st.borrow_mut();
                    let is_ex = s.is_example_mode();
                    let ws = s.active_ws_mut();
                    if let Some(p_str) = artifact_path
                        .as_deref()
                        .map(str::trim)
                        .filter(|p| !p.is_empty())
                    {
                        let aid = add_local_artifact(ws, Path::new(p_str));
                        ws.active_work_artifact_id = Some(aid.clone());
                        attached_aid = Some(aid);
                    }
                    let wid = wrec.id.clone();
                    let wname = wrec.name.clone();
                    if let Some(wr) = ws.find_worker_mut(&wid) {
                        wr.status = crate::model::WorkerLifecycle::Done;
                        wr.status_note = None;
                        if let Some(task) = wr.tasks.iter_mut().rev().find(|t| {
                            matches!(
                                t.state,
                                crate::model::WorkerTaskState::Working
                                    | crate::model::WorkerTaskState::Queued
                            )
                        }) {
                            task.state = crate::model::WorkerTaskState::Done;
                            task.completed_at = Some(local_hhmm_now());
                            task.summary = Some(summary.clone());
                            if let Some(aid) = &attached_aid {
                                task.artifact_ids.push(aid.clone());
                            }
                        } else {
                            wr.tasks.push(crate::model::WorkerTask {
                                id: format!("t-{}", wr.tasks.len() + 1),
                                brief: summary.clone(),
                                state: crate::model::WorkerTaskState::Done,
                                created_at: local_hhmm_now(),
                                completed_at: Some(local_hhmm_now()),
                                summary: Some(summary.clone()),
                                artifact_ids: attached_aid.clone().into_iter().collect(),
                            });
                        }
                    }
                    let eid = format!("evt-worker-report-{}", ws.events.len() + 1);
                    ws.push_event_dedup(Event {
                        event_id: eid,
                        request_id: format!("req-report-{wid}"),
                        from_panel_id: Some("main-worker".to_string()),
                        to_panel_id: Some("leader".to_string()),
                        connection_id: None,
                        from_label: wname.clone(),
                        to_label: "Leader".to_string(),
                        kind: EventKind::Returned,
                        summary: format!("{wname} → Leader: {summary}"),
                        timestamp: local_hhmm_now(),
                        source: "pf-mcp".to_string(),
                        artifact_ids: attached_aid.clone().into_iter().collect(),
                        action_used: None,
                    });
                    let has_art = attached_aid.is_some();
                    s.emit_beam("main-worker", "leader", SignalTone::Return);
                    if has_art {
                        s.emit_beam_delayed("leader", "work-surface", SignalTone::Return, 0.42);
                    }
                    s.emit_beam_delayed("leader", "work-log", SignalTone::Info, 0.35);
                    if !is_ex {
                        s.save_personal_now();
                    }
                    let leader = s.is_leader_live().then(|| s.session(Role::Leader).clone());
                    (leader, wname, wid)
                };
                if let Some(leader) = leader_opt {
                    let note = format!("[PF] Worker '{wname}' ({wid}) finished: {summary}");
                    leader.send_input(&note, true);
                }
                if attached_aid.is_some() {
                    refresh_single_card(
                        cards_c,
                        "work-surface",
                        PanelKind::WorkSurface,
                        st,
                        actions_c,
                        sp,
                    );
                }
                (actions_c.refresh_workers)();
                sync_log();
                return PfResponse::ok(json!({
                    "reported_by": wid,
                    "name": wname,
                    "artifact_id": attached_aid,
                }));
            }
            let role = parse_role_str(&role_str);
            let mut attached_aid: Option<String> = None;
            {
                let mut s = st.borrow_mut();
                let is_ex = s.is_example_mode();
                let ws = s.active_ws_mut();
                if let Some(p_str) = artifact_path
                    .as_deref()
                    .map(str::trim)
                    .filter(|p| !p.is_empty())
                {
                    let aid = add_local_artifact(ws, Path::new(p_str));
                    ws.active_work_artifact_id = Some(aid.clone());
                    attached_aid = Some(aid);
                }
                let target_id = match role {
                    Role::MainWorker => "seat-main-worker",
                    Role::DeskWorker => "seat-desk-worker",
                    Role::Leader => "seat-leader",
                };
                let short_id = if role == Role::DeskWorker {
                    "desk"
                } else {
                    "main"
                };
                let seat_id = ws.seat_for_role(role).map(|x| x.instance_id.clone());
                if let Some(h) = ws.handoffs.iter_mut().rev().find(|h| {
                    h.assigned_seat_id == target_id
                        || h.assigned_seat_id == short_id
                        || seat_id.as_deref() == Some(h.assigned_seat_id.as_str())
                }) {
                    h.state = HandoffState::Returned;
                    if let Some(aid) = &attached_aid
                        && !h.returned_artifact_ids.contains(aid)
                    {
                        h.returned_artifact_ids.push(aid.clone());
                    }
                }
                let eid = format!("evt-worker-report-{}", ws.events.len() + 1);
                ws.push_event_dedup(Event {
                    event_id: eid,
                    request_id: "req-pf-worker-report".to_string(),
                    from_panel_id: Some(role.panel_id().to_string()),
                    to_panel_id: Some("leader".to_string()),
                    connection_id: None,
                    from_label: role.label().to_string(),
                    to_label: "Leader".to_string(),
                    kind: EventKind::Returned,
                    summary: format!("{} → Leader: {summary}", role.label()),
                    timestamp: local_hhmm_now(),
                    source: "pf-mcp".to_string(),
                    artifact_ids: attached_aid.clone().into_iter().collect(),
                    action_used: None,
                });
                let has_art = attached_aid.is_some();
                s.emit_beam(role.panel_id(), "leader", SignalTone::Return);
                if has_art {
                    s.emit_beam_delayed("leader", "work-surface", SignalTone::Return, 0.42);
                }
                s.emit_beam_delayed("leader", "work-log", SignalTone::Info, 0.35);
                if !is_ex {
                    s.save_personal_now();
                }
            }
            if attached_aid.is_some() {
                refresh_single_card(
                    cards_c,
                    "work-surface",
                    PanelKind::WorkSurface,
                    st,
                    actions_c,
                    sp,
                );
            }
            refresh_single_card(
                cards_c,
                role.panel_id(),
                role_panel_kind(role),
                st,
                actions_c,
                sp,
            );
            sync_log();
            PfResponse::ok(json!({
                "reported_by": role.panel_id(),
                "artifact_id": attached_aid,
            }))
        }
        PfRequest::SetSeat {
            role: role_str,
            display_name,
            backend_label,
            model_label,
            log_event,
        } => {
            let role = parse_role_str(&role_str);
            let det = CliHarnessKind::parse(&backend_label).map(|cli| DetectedHarness {
                cli,
                display_name: display_name.clone(),
                thinking: model_label
                    .as_deref()
                    .and_then(|m| m.split('·').nth(1))
                    .map(normalize_effort),
                raw_model: model_label.clone(),
            });
            {
                let mut s = st.borrow_mut();
                let is_ex = s.is_example_mode();
                let seat = Seat {
                    instance_id: format!("seat-layer-{}-{}", role.panel_id(), backend_label),
                    role,
                    display_name: display_name.clone(),
                    runner_kind: RunnerKind::Cli,
                    backend_label: backend_label.clone(),
                    model_label: model_label.clone(),
                };
                upsert_seat_in_ws(s.active_ws_mut(), seat);
                s.set_live_harness(role, det);
                if log_event {
                    let eid = format!("evt-pf-seat-{}", s.active_ws().events.len() + 1);
                    let badge = model_label.as_deref().unwrap_or(&display_name);
                    s.active_ws_mut().push_event_dedup(Event {
                        event_id: eid,
                        request_id: "req-pf-layer".to_string(),
                        from_panel_id: Some(role.panel_id().to_string()),
                        to_panel_id: Some("work-log".to_string()),
                        connection_id: None,
                        from_label: role.label().to_string(),
                        to_label: "Work log".to_string(),
                        kind: EventKind::LocalAction,
                        summary: format!(
                            "{} auto-selected: {display_name} ({backend_label} · {badge})",
                            role.label()
                        ),
                        timestamp: "now".to_string(),
                        source: "pf-layer".to_string(),
                        artifact_ids: Vec::new(),
                        action_used: Some(backend_label),
                    });
                }
                if !is_ex {
                    s.save_personal_now();
                }
            }
            sync_chrome();
            if role == Role::Leader {
                refresh_single_card(cards_c, "pit", PanelKind::Pit, st, actions_c, sp);
            }
            sync_log();
            PfResponse::ok(json!({ "ok": true }))
        }
        PfRequest::SetHarnessStandby {
            role: role_str,
            cli,
            exit_code,
        } => {
            let role = parse_role_str(&role_str);
            let was_live = {
                let mut s = st.borrow_mut();
                let had = s.live_harness(role).is_some();
                s.set_live_harness(role, None);
                s.set_agy_hook_turn(role, false, None);
                if !cli.is_empty() && exit_code != 0 {
                    let eid = format!("evt-pf-exit-{}", s.active_ws().events.len() + 1);
                    s.active_ws_mut().push_event_dedup(Event {
                        event_id: eid,
                        request_id: "req-pf-layer".to_string(),
                        from_panel_id: Some(role.panel_id().to_string()),
                        to_panel_id: Some("work-log".to_string()),
                        connection_id: None,
                        from_label: "PF Layer".to_string(),
                        to_label: "Work log".to_string(),
                        kind: EventKind::LocalAction,
                        summary: format!("{cli} exited ({exit_code}) · {} standby", role.label()),
                        timestamp: "now".to_string(),
                        source: "pf-layer".to_string(),
                        artifact_ids: Vec::new(),
                        action_used: None,
                    });
                }
                had
            };
            if was_live {
                refresh_agent_card_preserving_focus(cards_c, role, st, actions_c, sp);
            }
            sync_chrome();
            if role == Role::Leader {
                refresh_single_card(cards_c, "pit", PanelKind::Pit, st, actions_c, sp);
            }
            sync_log();
            PfResponse::ok(json!({ "standby": true }))
        }
        PfRequest::PrepareHarness {
            role: role_str,
            cli,
            cwd: _,
            args,
            launch_id,
        } => {
            let Some(kind) = CliHarnessKind::parse(&cli) else {
                return PfResponse::err(format!("Unsupported harness: {cli}"));
            };
            let role = parse_role_str(&role_str);
            let bin =
                std::env::current_exe().unwrap_or_else(|_| PathBuf::from("productivity-workspace"));
            let cfg = UserHarnessConfigs::from_env();
            let was_live = st.borrow().live_harness(role).is_some();
            let res = {
                let mut s = st.borrow_mut();
                let (sock_path, ctx_dir) = match s.ipc_server.as_ref() {
                    Some(srv) => (srv.sock_path.clone(), srv.ctx_dir.clone()),
                    None => (
                        std::env::temp_dir().join("pf-fallback.sock"),
                        std::env::temp_dir().join("pf-fallback-ctx"),
                    ),
                };
                let auto_greet = s.auto_greet;
                let ws_snapshot = s.active_ws().clone();
                let lctx = LaunchContext {
                    role,
                    bin_path: &bin,
                    sock_path: &sock_path,
                    ctx_dir: &ctx_dir,
                    auto_greet,
                };
                match prepare_harness_launch(kind, &args, &ws_snapshot, &cfg, &lctx) {
                    Ok(prep) => {
                        if let Err(err) = write_launch_artifacts(&ctx_dir, &launch_id, &prep) {
                            return PfResponse::err(format!("Failed writing launch files: {err}"));
                        }
                        if let Some(det) = &prep.detected {
                            upsert_seat_in_ws(s.active_ws_mut(), det.to_seat_for_role(role));
                            s.set_live_harness(role, Some(det.clone()));
                            let eid = format!("evt-pf-wire-{}", s.active_ws().events.len() + 1);
                            let summary = format!(
                                "PF wired {} on {} ({})",
                                det.cli.cmd_name(),
                                role.label(),
                                det.model_badge()
                            );
                            s.active_ws_mut().push_event_dedup(Event {
                                event_id: eid,
                                request_id: "req-pf-layer".to_string(),
                                from_panel_id: Some(role.panel_id().to_string()),
                                to_panel_id: Some("work-log".to_string()),
                                connection_id: None,
                                from_label: "PF Layer".to_string(),
                                to_label: "Work log".to_string(),
                                kind: EventKind::LocalAction,
                                summary,
                                timestamp: "now".to_string(),
                                source: "pf-layer".to_string(),
                                artifact_ids: Vec::new(),
                                action_used: Some(det.cli.cmd_name().to_string()),
                            });
                        }
                        if !s.is_example_mode() {
                            s.save_personal_now();
                        }
                        Ok((launch_id, prep.detected))
                    }
                    Err(err) => Err(err.to_string()),
                }
            };
            if !was_live && res.as_ref().is_ok_and(|(_, d)| d.is_some()) {
                refresh_agent_card_preserving_focus(cards_c, role, st, actions_c, sp);
            }
            sync_chrome();
            if role == Role::Leader {
                refresh_single_card(cards_c, "pit", PanelKind::Pit, st, actions_c, sp);
            }
            sync_log();
            match res {
                Ok((prefix, det)) => PfResponse::ok(json!({ "prefix": prefix, "detected": det })),
                Err(err) => PfResponse::err(err),
            }
        }
        PfRequest::AgyHook {
            role: role_str,
            model_name,
            hook_event,
            fully_idle,
            error,
        } => {
            let role = parse_role_str(&role_str);
            let cfg = UserHarnessConfigs::from_env();
            let bin =
                std::env::current_exe().unwrap_or_else(|_| PathBuf::from("productivity-workspace"));
            let event_name = hook_event.as_deref().unwrap_or("SessionStart");
            let (attached_now, sys_msg) = {
                let mut s = st.borrow_mut();
                // Preserve CLI-specified `--model` / `--effort` from `PrepareHarness` when hook omits modelName or passes `"auto"`.
                let prev_agy = s
                    .live_harness(role)
                    .filter(|d| d.cli == CliHarnessKind::Agy)
                    .cloned();
                let became_live = s.live_harness(role).is_none();
                let mut detected = prev_agy
                    .clone()
                    .unwrap_or_else(|| cfg.detect_agy(&[], model_name.as_deref()));
                if let Some(m) = model_name
                    .as_deref()
                    .map(str::trim)
                    .filter(|m| !m.is_empty() && !m.eq_ignore_ascii_case("auto"))
                {
                    let (persona, eff) = parse_model_and_effort(m);
                    if !persona.eq_ignore_ascii_case("auto") {
                        detected.display_name = persona;
                    } else if let Some(prev) = prev_agy.as_ref()
                        && !prev.display_name.eq_ignore_ascii_case("auto")
                        && !prev.display_name.eq_ignore_ascii_case("agy")
                    {
                        detected.display_name = prev.display_name.clone();
                    }
                    detected.raw_model = Some(m.to_string());
                    if let Some(e) = eff {
                        detected.thinking = Some(normalize_effort(&e));
                    } else if let Some(prev) = prev_agy.as_ref()
                        && prev.thinking.is_some()
                    {
                        detected.thinking = prev.thinking.clone();
                    }
                }

                if event_name.eq_ignore_ascii_case("PreInvocation") {
                    s.set_agy_hook_turn(role, true, None);
                    let reason = s.turn_state(role).reason.clone();
                    if s.turn_state(role).state != AgentTurnState::Working {
                        s.set_turn_state(
                            role,
                            TurnStateReport {
                                state: AgentTurnState::Working,
                                reason: reason.or_else(|| Some("agy turn active".to_string())),
                            },
                        );
                    }
                } else if event_name.eq_ignore_ascii_case("Stop") {
                    let idle_now = fully_idle.unwrap_or(true);
                    s.set_agy_hook_turn(role, !idle_now, error);
                    if idle_now {
                        s.clear_dispatch_settling(role);
                    }
                } else {
                    s.set_agy_hook_turn(role, false, None);
                }

                let changed_harness = s.live_harness(role) != Some(&detected);
                upsert_seat_in_ws(s.active_ws_mut(), detected.to_seat_for_role(role));
                s.set_live_harness(role, Some(detected.clone()));
                if event_name.eq_ignore_ascii_case("SessionStart") || changed_harness {
                    let prompt = build_role_system_prompt(role, s.active_ws(), &detected, &bin);
                    if let Some(srv) = s.ipc_server.as_ref() {
                        let role_dir = srv.ctx_dir.join(role.panel_id());
                        let _ = std::fs::create_dir_all(&role_dir);
                        let _ = std::fs::write(role_dir.join("pf-role-system.md"), &prompt);
                    }
                    if !s.is_example_mode() {
                        s.save_personal_now();
                    }
                    (became_live, Some(prompt))
                } else {
                    (became_live, None)
                }
            };
            if attached_now {
                refresh_agent_card_preserving_focus(cards_c, role, st, actions_c, sp);
            }
            sync_chrome();
            if role == Role::Leader {
                refresh_single_card(cards_c, "pit", PanelKind::Pit, st, actions_c, sp);
            }
            if let Some(prompt) = sys_msg {
                PfResponse::ok(json!({ "systemMessage": prompt }))
            } else {
                PfResponse::ok(json!({ "ok": true }))
            }
        }
        PfRequest::DispatchTask {
            worker,
            brief,
            submit_to_terminal,
        } => {
            // Dynamic worker dispatch first (matches by worker id e.g. w-1 or name)
            let dyn_wid = st
                .borrow()
                .active_ws()
                .find_worker(&worker)
                .map(|w| w.id.clone());
            if let Some(wid) = dyn_wid {
                let (task_id, wname, submitted) = {
                    let mut s = st.borrow_mut();
                    let is_ex = s.is_example_mode();
                    let mut task_id = String::new();
                    let mut wname = String::new();
                    if let Some(wr) = s.active_ws_mut().find_worker_mut(&wid) {
                        task_id = format!("t-{}", wr.tasks.len() + 1);
                        wname = wr.name.clone();
                        wr.tasks.push(crate::model::WorkerTask {
                            id: task_id.clone(),
                            brief: brief.clone(),
                            state: if submit_to_terminal {
                                crate::model::WorkerTaskState::Working
                            } else {
                                crate::model::WorkerTaskState::Queued
                            },
                            created_at: local_hhmm_now(),
                            completed_at: None,
                            summary: None,
                            artifact_ids: Vec::new(),
                        });
                        wr.status = crate::model::WorkerLifecycle::Working;
                        wr.status_note = None;
                    }
                    let submitted = if submit_to_terminal
                        && let Some(wsess) = s.worker_sessions.get_mut(&wid)
                    {
                        wsess.send_input(&brief, true);
                        true
                    } else {
                        false
                    };
                    let ws = s.active_ws_mut();
                    let eid = format!("evt-dispatch-{}", ws.events.len() + 1);
                    ws.push_event_dedup(Event {
                        event_id: eid,
                        request_id: format!("req-pf-{task_id}"),
                        from_panel_id: Some("leader".to_string()),
                        to_panel_id: Some("main-worker".to_string()),
                        connection_id: None,
                        from_label: "Leader".to_string(),
                        to_label: wname.clone(),
                        kind: EventKind::Assigned,
                        summary: format!("Leader → {wname}: {brief}"),
                        timestamp: local_hhmm_now(),
                        source: "pf-mcp".to_string(),
                        artifact_ids: Vec::new(),
                        action_used: None,
                    });
                    s.emit_beam("leader", "main-worker", SignalTone::Call);
                    s.emit_beam_delayed("leader", "work-log", SignalTone::Info, 0.25);
                    if !is_ex {
                        s.save_personal_now();
                    }
                    (task_id, wname, submitted)
                };
                (actions_c.refresh_workers)();
                sync_log();
                return PfResponse::ok(json!({
                    "task_id": task_id,
                    "worker_id": wid,
                    "worker_name": wname,
                    "submitted": submitted,
                }));
            }
            let target_role = match resolve_worker_role(&worker) {
                Ok(r) => r,
                Err(err) => return PfResponse::err(err),
            };
            let (target_panel, target_kind, target_label, default_seat_id) =
                if target_role == Role::DeskWorker {
                    (
                        "desk-worker",
                        PanelKind::DeskWorker,
                        "Desk worker",
                        "seat-desk-worker",
                    )
                } else {
                    (
                        "main-worker",
                        PanelKind::MainWorker,
                        "Main worker",
                        "seat-main-worker",
                    )
                };
            let (req_id, worker_sess) = {
                let mut s = st.borrow_mut();
                let is_ex = s.is_example_mode();
                let sess = s.session(target_role).clone();
                let ws = s.active_ws_mut();
                let leader_seat_id = ws
                    .seat_for_role(Role::Leader)
                    .map(|x| x.instance_id.clone())
                    .unwrap_or_else(|| "seat-leader".to_string());
                let assigned_seat_id = ws
                    .seat_for_role(target_role)
                    .map(|x| x.instance_id.clone())
                    .unwrap_or_else(|| default_seat_id.to_string());
                let req_id = format!("req-pf-{}", ws.handoffs.len() + 1);
                let applied_rules: Vec<AppliedRuleSnapshot> = ws
                    .rules
                    .iter()
                    .filter(|r| r.enabled)
                    .map(|r| AppliedRuleSnapshot {
                        rule_id: r.id.clone(),
                        recipient_scope: r.recipient_scope.clone(),
                        text: r.text.clone(),
                    })
                    .collect();
                ws.handoffs.push(Handoff {
                    request_id: req_id.clone(),
                    brief: brief.clone(),
                    requester_seat_id: leader_seat_id,
                    assigned_seat_id,
                    state: HandoffState::Assigned,
                    returned_artifact_ids: Vec::new(),
                    chosen_artifact_id: None,
                    follow_up_note: None,
                    applied_rules,
                });
                let (from_side, to_side) = if target_role == Role::DeskWorker {
                    (Side::Right, Side::Left)
                } else {
                    (Side::Left, Side::Right)
                };
                let conn_id = if let Some(existing) = ws.connections.iter().find(|c| {
                    (c.from.panel_id == "leader" && c.to.panel_id == target_panel)
                        || (c.from.panel_id == target_panel && c.to.panel_id == "leader")
                }) {
                    existing.id.clone()
                } else {
                    ws.upsert_connection(
                        PortAnchor {
                            panel_id: "leader".to_string(),
                            side: from_side,
                            fraction: 0.5,
                        },
                        PortAnchor {
                            panel_id: target_panel.to_string(),
                            side: to_side,
                            fraction: 0.5,
                        },
                        "task handoff",
                        true,
                    )
                };
                let eid = format!("evt-dispatch-{}", ws.events.len() + 1);
                ws.push_event_dedup(Event {
                    event_id: eid,
                    request_id: req_id.clone(),
                    from_panel_id: Some("leader".to_string()),
                    to_panel_id: Some(target_panel.to_string()),
                    connection_id: Some(conn_id),
                    from_label: "Leader".to_string(),
                    to_label: target_label.to_string(),
                    kind: EventKind::Assigned,
                    summary: format!("Leader → {target_label}: {brief}"),
                    timestamp: local_hhmm_now(),
                    source: "pf-mcp".to_string(),
                    artifact_ids: Vec::new(),
                    action_used: None,
                });
                s.emit_beam("leader", target_panel, SignalTone::Call);
                s.emit_beam_delayed("leader", "work-log", SignalTone::Info, 0.25);
                if !is_ex {
                    s.save_personal_now();
                }
                if submit_to_terminal {
                    s.mark_dispatched_turn(target_role);
                }
                (req_id, sess)
            };
            if submit_to_terminal {
                worker_sess.send_input(&brief, true);
            }
            refresh_single_card(cards_c, target_panel, target_kind, st, actions_c, sp);
            sync_log();
            sync_layout();
            PfResponse::ok(json!({
                "request_id": req_id,
                "target": target_panel,
                "submitted_to_terminal": submit_to_terminal,
            }))
        }
        PfRequest::AddRule { scope, text } => {
            let rule = {
                let mut s = st.borrow_mut();
                let is_ex = s.is_example_mode();
                let ws = s.active_ws_mut();
                let next_order = (ws.rules.len() as u32) + 1;
                let r = LeaderRule {
                    id: format!("rule-{next_order}"),
                    author: ws
                        .seat_for_role(Role::Leader)
                        .map(|x| x.display_name.clone())
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| "Leader".to_string()),
                    recipient_scope: scope,
                    order: next_order,
                    text: text.clone(),
                    enabled: true,
                };
                ws.rules.push(r.clone());
                let eid = format!("evt-rule-{}", ws.events.len() + 1);
                ws.push_event_dedup(Event {
                    event_id: eid,
                    request_id: "req-pf-rule".to_string(),
                    from_panel_id: Some("leader".to_string()),
                    to_panel_id: Some("work-log".to_string()),
                    connection_id: Some("conn-leader-log".to_string()),
                    from_label: "Leader".to_string(),
                    to_label: "Rules".to_string(),
                    kind: EventKind::LocalAction,
                    summary: format!("Added rule #{next_order}: {text}"),
                    timestamp: local_hhmm_now(),
                    source: "pf-mcp".to_string(),
                    artifact_ids: Vec::new(),
                    action_used: None,
                });
                s.emit_beam("leader", "work-log", SignalTone::Info);
                if !is_ex {
                    s.save_personal_now();
                }
                r
            };
            refresh_single_card(cards_c, "leader", PanelKind::Leader, st, actions_c, sp);
            sync_log();
            PfResponse::ok(json!({ "rule": rule }))
        }
        PfRequest::ToggleRule { rule_id, enabled } => {
            let found = {
                let mut s = st.borrow_mut();
                let is_ex = s.is_example_mode();
                let mut updated = false;
                if let Some(r) = s.active_ws_mut().rules.iter_mut().find(|r| r.id == rule_id) {
                    r.enabled = enabled;
                    updated = true;
                }
                if updated && !is_ex {
                    s.save_personal_now();
                }
                updated
            };
            if found {
                refresh_single_card(cards_c, "leader", PanelKind::Leader, st, actions_c, sp);
                sync_log();
                PfResponse::ok(json!({ "rule_id": rule_id, "enabled": enabled }))
            } else {
                PfResponse::err(format!("Rule not found: {rule_id}"))
            }
        }
        PfRequest::PostPit { title, note } => {
            let pin = {
                let mut s = st.borrow_mut();
                let is_ex = s.is_example_mode();
                let ws = s.active_ws_mut();
                let p = Pin {
                    id: format!("pin-{}", ws.pins.len() + 1),
                    title: title.clone(),
                    note: note.clone(),
                    artifact_id: None,
                };
                ws.pins.push(p.clone());
                let eid = format!("evt-pit-{}", ws.events.len() + 1);
                ws.push_event_dedup(Event {
                    event_id: eid,
                    request_id: "req-pf-pit".to_string(),
                    from_panel_id: Some("leader".to_string()),
                    to_panel_id: Some("pit".to_string()),
                    connection_id: Some("conn-leader-pit".to_string()),
                    from_label: "Leader".to_string(),
                    to_label: "Pit".to_string(),
                    kind: EventKind::LocalAction,
                    summary: format!("Pinned to Pit: {title}"),
                    timestamp: local_hhmm_now(),
                    source: "pf-mcp".to_string(),
                    artifact_ids: Vec::new(),
                    action_used: None,
                });
                s.emit_beam("leader", "pit", SignalTone::Call);
                if !is_ex {
                    s.save_personal_now();
                }
                p
            };
            refresh_single_card(cards_c, "pit", PanelKind::Pit, st, actions_c, sp);
            sync_log();
            PfResponse::ok(json!({ "pin": pin }))
        }
        PfRequest::AttachFile { path } => {
            let p = Path::new(&path);
            let art_id = {
                let mut s = st.borrow_mut();
                let is_ex = s.is_example_mode();
                let ws = s.active_ws_mut();
                let aid = add_local_artifact(ws, p);
                ws.active_work_artifact_id = Some(aid.clone());
                let eid = format!("evt-attach-{}", ws.events.len() + 1);
                ws.push_event_dedup(Event {
                    event_id: eid,
                    request_id: "req-pf-surface".to_string(),
                    from_panel_id: Some("leader".to_string()),
                    to_panel_id: Some("work-surface".to_string()),
                    connection_id: Some("conn-leader-surface".to_string()),
                    from_label: "Leader".to_string(),
                    to_label: "Work surface".to_string(),
                    kind: EventKind::Delivered,
                    summary: format!("Attached {} on Work surface", p.display()),
                    timestamp: local_hhmm_now(),
                    source: "pf-mcp".to_string(),
                    artifact_ids: vec![aid.clone()],
                    action_used: Some("Attach file".to_string()),
                });
                s.emit_beam("leader", "work-surface", SignalTone::Return);
                if !is_ex {
                    s.save_personal_now();
                }
                aid
            };
            refresh_single_card(
                cards_c,
                "work-surface",
                PanelKind::WorkSurface,
                st,
                actions_c,
                sp,
            );
            sync_log();
            PfResponse::ok(json!({ "artifact_id": art_id }))
        }
        PfRequest::FocusPanel { panel_id } => {
            let valid = st.borrow().active_ws().panel(&panel_id).is_some();
            if valid {
                (actions_c.focus_panel)(panel_id.clone());
                PfResponse::ok(json!({ "focused": panel_id }))
            } else {
                PfResponse::err(format!("Unknown panel_id: {panel_id}"))
            }
        }
        PfRequest::LogEvent { summary } => {
            {
                let mut s = st.borrow_mut();
                let is_ex = s.is_example_mode();
                let ws = s.active_ws_mut();
                let eid = format!("evt-pf-log-{}", ws.events.len() + 1);
                ws.push_event_dedup(Event {
                    event_id: eid,
                    request_id: "req-pf-log".to_string(),
                    from_panel_id: Some("leader".to_string()),
                    to_panel_id: Some("work-log".to_string()),
                    connection_id: Some("conn-leader-log".to_string()),
                    from_label: "Leader".to_string(),
                    to_label: "Work log".to_string(),
                    kind: EventKind::LocalAction,
                    summary: summary.clone(),
                    timestamp: local_hhmm_now(),
                    source: "pf-mcp".to_string(),
                    artifact_ids: Vec::new(),
                    action_used: None,
                });
                s.emit_beam("leader", "work-log", SignalTone::Info);
                if !is_ex {
                    s.save_personal_now();
                }
            }
            sync_log();
            PfResponse::ok(json!({ "logged": summary }))
        }
        PfRequest::SetAutoGreet { enabled } => {
            st.borrow_mut().auto_greet = enabled;
            sync_chrome();
            PfResponse::ok(json!({ "auto_greet": enabled }))
        }
        PfRequest::WorkerAdd { name, created_by } => {
            let bin_path =
                std::env::current_exe().unwrap_or_else(|_| PathBuf::from("productivity-workspace"));
            let creator = if created_by.eq_ignore_ascii_case("leader") {
                crate::model::WorkerCreator::Leader
            } else {
                crate::model::WorkerCreator::User
            };
            let (rec, prompt) = {
                let mut s = st.borrow_mut();
                let is_ex = s.is_example_mode();
                let rec = s.active_ws_mut().add_worker(name.trim(), creator);
                let prompt = crate::workers::build_worker_onboarding_prompt(&rec, &bin_path);
                let eid = format!("evt-worker-add-{}", s.active_ws().events.len() + 1);
                s.active_ws_mut().push_event_dedup(Event {
                    event_id: eid,
                    request_id: format!("req-setup-{}", rec.id),
                    from_panel_id: Some("leader".to_string()),
                    to_panel_id: Some("main-worker".to_string()),
                    connection_id: None,
                    from_label: if creator == crate::model::WorkerCreator::Leader {
                        "Leader".to_string()
                    } else {
                        "Workers".to_string()
                    },
                    to_label: rec.name.clone(),
                    kind: EventKind::Requested,
                    summary: format!(
                        "Created worker {} ({}) — awaiting CLI & model",
                        rec.name, rec.id
                    ),
                    timestamp: local_hhmm_now(),
                    source: "pf-mcp".to_string(),
                    artifact_ids: Vec::new(),
                    action_used: None,
                });
                s.emit_beam("leader", "main-worker", SignalTone::Call);
                if !is_ex {
                    s.save_personal_now();
                }
                (rec, prompt)
            };
            (actions_c.refresh_workers)();
            sync_log();
            PfResponse::ok(json!({
                "worker": rec,
                "next_step": prompt,
            }))
        }
        PfRequest::WorkerSetup {
            worker,
            cli,
            model,
            effort,
            rules,
        } => {
            if CliHarnessKind::parse(&cli).is_none() {
                return PfResponse::err(format!(
                    "Unsupported CLI '{cli}'. Use agy, codex, or claude."
                ));
            }
            let bin_path =
                std::env::current_exe().unwrap_or_else(|_| PathBuf::from("productivity-workspace"));
            let launch_res = {
                let mut s = st.borrow_mut();
                let is_ex = s.is_example_mode();
                let sock_path = s
                    .ipc_server
                    .as_ref()
                    .map(|srv| srv.sock_path.clone())
                    .unwrap_or_else(|| PathBuf::from("/tmp/pf-ipc.sock"));
                let ctx_dir = s.store.root_dir().join("worker-ctx");
                let flags = s.active_ws().worker_cli_flags.clone();
                let Some(wid) = s.active_ws().find_worker(&worker).map(|w| w.id.clone()) else {
                    return PfResponse::err(format!("Unknown worker '{worker}'."));
                };
                if let Some(wr) = s.active_ws_mut().find_worker_mut(&wid) {
                    wr.cli = Some(cli.trim().to_ascii_lowercase());
                    wr.model = model.clone().filter(|m| !m.trim().is_empty());
                    wr.effort = effort.clone().filter(|e| !e.trim().is_empty());
                    if !rules.is_empty() {
                        for r in rules {
                            let clean = r.trim().to_string();
                            if !clean.is_empty() && !wr.rules.contains(&clean) {
                                wr.rules.push(clean);
                            }
                        }
                    }
                    wr.status = crate::model::WorkerLifecycle::Idle;
                    wr.status_note = Some("starting headless…".to_string());
                }
                let rec = s
                    .active_ws()
                    .find_worker(&wid)
                    .cloned()
                    .expect("worker exists");
                let ws_snap = s.active_ws().clone();
                let sess = s.worker_sessions.entry(wid.clone()).or_insert_with(|| {
                    crate::workers::HeadlessWorkerSession::new(
                        wid.clone(),
                        rec.name.clone(),
                        sock_path,
                        ctx_dir,
                    )
                });
                let res = sess.launch_configured(&rec, &ws_snap, &bin_path, &flags);
                if let Some(wr) = s.active_ws_mut().find_worker_mut(&wid) {
                    match &res {
                        Ok(_) => {
                            wr.status = crate::model::WorkerLifecycle::Idle;
                            wr.status_note = None;
                        }
                        Err(err) => {
                            wr.status = crate::model::WorkerLifecycle::Error;
                            wr.status_note = Some(err.clone());
                        }
                    }
                }
                let eid = format!("evt-worker-setup-{}", s.active_ws().events.len() + 1);
                s.active_ws_mut().push_event_dedup(Event {
                    event_id: eid,
                    request_id: format!("req-setup-{wid}"),
                    from_panel_id: Some("leader".to_string()),
                    to_panel_id: Some("main-worker".to_string()),
                    connection_id: None,
                    from_label: "Leader".to_string(),
                    to_label: rec.name.clone(),
                    kind: EventKind::Assigned,
                    summary: format!("Configured {} → {}", rec.name, rec.backend_pill()),
                    timestamp: local_hhmm_now(),
                    source: "pf-mcp".to_string(),
                    artifact_ids: Vec::new(),
                    action_used: None,
                });
                s.emit_beam("leader", "main-worker", SignalTone::Return);
                if !is_ex {
                    s.save_personal_now();
                }
                res.map(|cmd| (rec, cmd))
            };
            (actions_c.refresh_workers)();
            sync_log();
            match launch_res {
                Ok((rec, cmd)) => PfResponse::ok(json!({
                    "worker": rec,
                    "launched": cmd,
                })),
                Err(err) => PfResponse::err(err),
            }
        }
        PfRequest::WorkerRemove { worker } => {
            let removed = {
                let mut s = st.borrow_mut();
                let is_ex = s.is_example_mode();
                let Some(rec) = s.active_ws_mut().remove_worker(&worker) else {
                    return PfResponse::err(format!("Unknown worker '{worker}'."));
                };
                if let Some(mut sess) = s.worker_sessions.remove(&rec.id) {
                    sess.shutdown();
                }
                s.worker_alert_dedup.remove(&rec.id);
                if !is_ex {
                    s.save_personal_now();
                }
                rec
            };
            (actions_c.refresh_workers)();
            PfResponse::ok(json!({ "removed": removed.id, "name": removed.name }))
        }
        PfRequest::SetAutoWorker { enabled } => {
            {
                let mut s = st.borrow_mut();
                s.active_ws_mut().auto_worker_mode = enabled;
                if !s.is_example_mode() {
                    s.save_personal_now();
                }
            }
            (actions_c.refresh_workers)();
            PfResponse::ok(json!({ "auto_worker_mode": enabled }))
        }
        PfRequest::SetWorkerCliFlags { cli, flags } => {
            let key = cli.trim().to_ascii_lowercase();
            let result = {
                let mut s = st.borrow_mut();
                if flags.is_empty() {
                    s.active_ws()
                        .worker_cli_flags
                        .get(&key)
                        .cloned()
                        .unwrap_or_default()
                } else {
                    s.active_ws_mut()
                        .worker_cli_flags
                        .insert(key.clone(), flags.clone());
                    if !s.is_example_mode() {
                        s.save_personal_now();
                    }
                    flags
                }
            };
            PfResponse::ok(json!({ "cli": key, "flags": result }))
        }
        PfRequest::FailoverWorker {
            role: role_str,
            target_id,
            reason,
        } => {
            let role = parse_role_str(&role_str);
            let reason_txt = reason.unwrap_or_else(|| "failover requested".to_string());
            let selected_id = {
                let mut s = st.borrow_mut();
                let now_epoch = unix_now_secs();
                if let Some(tid) = target_id {
                    tid
                } else {
                    let cur_id = s.failover.active_by_role.get(role.panel_id()).cloned();
                    let cur_cli = s.live_harness(role).map(|d| d.cli);
                    if let Some(cid) = cur_id.as_deref() {
                        s.failover.mark_rate_limited(cid, 180, now_epoch);
                    } else if let Some(cli) = cur_cli {
                        s.failover
                            .mark_cli_rate_limited(role.panel_id(), cli, 180, now_epoch);
                    }
                    let Some(next_p) = s
                        .failover
                        .select_next_healthy(cur_id.as_deref(), cur_cli, now_epoch)
                        .cloned()
                    else {
                        return PfResponse::err("No healthy failover profile available");
                    };
                    s.save_failover();
                    next_p.id
                }
            };
            match activate_failover_profile(st, role, &selected_id, &reason_txt, actions_c) {
                Ok(prof) => PfResponse::ok(json!({
                    "role": role.panel_id(),
                    "activated": prof,
                    "command": build_pty_launch_command(&prof),
                })),
                Err(err) => PfResponse::err(err),
            }
        }
        PfRequest::FleetList => {
            let s = st.borrow();
            PfResponse::ok(json!({
                "auto_failover": s.failover.auto_failover,
                "active_for_role": s.failover.active_by_role,
                "profiles": s.failover.profiles,
            }))
        }
        PfRequest::FleetAdd {
            label,
            cli,
            model_override,
            effort_override,
            env_key,
            env_val,
            ssh_host,
            ssh_dir,
        } => {
            let Some(cli_kind) = CliHarnessKind::parse(&cli) else {
                return PfResponse::err(format!("Unsupported CLI: {cli}"));
            };
            let mut env_overrides = Vec::new();
            if let (Some(k), Some(v)) = (env_key, env_val)
                && !k.trim().is_empty()
            {
                env_overrides.push((k.trim().to_string(), v));
            }
            let kind = if ssh_host.as_deref().is_some_and(|h| !h.trim().is_empty()) {
                FleetTargetKind::SshRemote
            } else if !env_overrides.is_empty() {
                FleetTargetKind::CliProfileDir
            } else {
                FleetTargetKind::LocalCli
            };
            let slug: String = label
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() {
                        c.to_ascii_lowercase()
                    } else {
                        '-'
                    }
                })
                .collect();
            let prof = FailoverProfile {
                id: slug.trim_matches('-').to_string(),
                label,
                kind,
                cli: cli_kind,
                model_override,
                effort_override,
                env_overrides,
                ssh_host,
                ssh_dir,
                enabled: true,
                cooldown_until_epoch: 0,
            };
            let mut s = st.borrow_mut();
            s.failover.upsert_profile(prof.clone());
            s.save_failover();
            PfResponse::ok(json!({ "added": prof }))
        }
        PfRequest::SetAutoFailover { enabled } => {
            let mut s = st.borrow_mut();
            s.failover.auto_failover = enabled;
            s.save_failover();
            PfResponse::ok(json!({ "auto_failover": enabled }))
        }
        PfRequest::BridgeListApps { filter } => {
            let apps = scan_installed_desktop_apps();
            let filtered: Vec<_> = match filter.as_deref().map(str::trim).filter(|q| !q.is_empty())
            {
                Some(q) => {
                    let ql = q.to_ascii_lowercase();
                    apps.into_iter()
                        .filter(|a| {
                            a.name.to_ascii_lowercase().contains(&ql)
                                || a.slug.to_ascii_lowercase().contains(&ql)
                                || a.exec_bin.to_ascii_lowercase().contains(&ql)
                        })
                        .collect()
                }
                None => apps.into_iter().take(60).collect(),
            };
            let built = st.borrow().bridge_registry.bridges.clone();
            PfResponse::ok(json!({
                "installed_apps": filtered,
                "bridges": built,
            }))
        }
        PfRequest::BridgeScaffold {
            slug,
            name,
            exec,
            desktop_id,
        } => {
            let root_dir = st.borrow().store.root_dir().to_path_buf();
            match scaffold_rust_bridge(&root_dir, &slug, &name, &exec, &desktop_id) {
                Ok(meta) => {
                    {
                        let mut s = st.borrow_mut();
                        s.reload_bridge_registry();
                        let is_ex = s.is_example_mode();
                        sync_built_bridge_into_ws(s.active_ws_mut(), &meta);
                        if !is_ex {
                            s.save_personal_now();
                        }
                    }
                    refresh_single_card(cards_c, "pit", PanelKind::Pit, st, actions_c, sp);
                    refresh_single_card(
                        cards_c,
                        "app-bridges",
                        PanelKind::AppBridges,
                        st,
                        actions_c,
                        sp,
                    );
                    PfResponse::ok(json!({ "scaffolded": meta }))
                }
                Err(err) => PfResponse::err(err),
            }
        }
        PfRequest::WaitWorker { .. }
        | PfRequest::BridgeBuild { .. }
        | PfRequest::BridgeCall { .. }
        | PfRequest::BossStatus
        | PfRequest::BossOpen { .. }
        | PfRequest::BossAsk { .. }
        | PfRequest::BossStop
        | PfRequest::BossEvidence
        | PfRequest::BossCouncil { .. }
        | PfRequest::ConnectorsList
        | PfRequest::ConnectorCall { .. }
        | PfRequest::LayerHealth => unreachable!("handled asynchronously"),
    }
}

fn apply_topbar_surface_mode(topbar: &gtk::Box, spacer: &gtk::Box, surface: CanvasSurface) {
    match surface {
        CanvasSurface::Solid => {
            topbar.set_halign(gtk::Align::Fill);
            topbar.set_margin_top(0);
            topbar.set_margin_bottom(0);
            topbar.remove_css_class("pw-topbar-pill");
            spacer.set_visible(true);
        }
        CanvasSurface::Transparent => {
            topbar.set_halign(gtk::Align::Center);
            topbar.set_margin_top(8);
            topbar.set_margin_bottom(2);
            topbar.add_css_class("pw-topbar-pill");
            spacer.set_visible(false);
        }
    }
}

fn apply_hyprland_surface_props(surface: CanvasSurface) {
    apply_hyprland_surface_props_force(surface, false);
}

fn apply_hyprland_surface_props_force(surface: CanvasSurface, force: bool) {
    thread_local! {
        static LAST_SURFACE: Cell<Option<CanvasSurface>> = const { Cell::new(None) };
    }
    let changed = LAST_SURFACE.with(|last| {
        if !force && last.get() == Some(surface) {
            false
        } else {
            last.set(Some(surface));
            true
        }
    });
    if !changed {
        return;
    }
    // Keep empty canvas 100% clear and sharp (`no_blur = 1`) so the wallpaper shows through cleanly.
    let (blur, border, shadow) = match surface {
        CanvasSurface::Transparent => ("1", "0", "1"),
        CanvasSurface::Solid => ("unset", "unset", "unset"),
    };
    let lua = format!(
        "hl.dispatch(hl.dsp.window.set_prop({{ prop = \"no_blur\", value = \"{blur}\", window = \"class:in.farhatiqbal.ProductivityWorkspace\" }})); \
         hl.dispatch(hl.dsp.window.set_prop({{ prop = \"border_size\", value = \"{border}\", window = \"class:in.farhatiqbal.ProductivityWorkspace\" }})); \
         hl.dispatch(hl.dsp.window.set_prop({{ prop = \"no_shadow\", value = \"{shadow}\", window = \"class:in.farhatiqbal.ProductivityWorkspace\" }}))"
    );
    let _ = std::process::Command::new("hyprctl")
        .args(["eval", &lua])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

pub(crate) fn infer_workspace_project_dir_pub(ws: &crate::model::WorkspaceData) -> Option<PathBuf> {
    infer_workspace_project_dir(ws)
}

fn infer_workspace_project_dir(ws: &crate::model::WorkspaceData) -> Option<PathBuf> {
    if let Some(aid) = ws.active_work_artifact_id.as_deref()
        && let Some(art) = ws.artifact(aid)
    {
        let p = PathBuf::from(&art.path);
        let start = if p.is_file() {
            p.parent()?.to_path_buf()
        } else {
            p
        };
        for anc in start.ancestors() {
            if anc.join(".git").exists() || anc.join("Cargo.toml").exists() {
                return Some(anc.to_path_buf());
            }
        }
    }
    let self_proj = PathBuf::from("/home/farhat/projects/productivity-workspace");
    if self_proj.exists() {
        return Some(self_proj);
    }
    std::env::current_dir().ok()
}

pub(crate) fn leader_identity_summary(s: &AppState) -> String {
    let turn = format!("{:?}", s.turn_state(Role::Leader).state);
    if let Some(det) = s.live_harness(Role::Leader) {
        format!("{} ({turn})", det.model_badge())
    } else if s.is_leader_live() {
        format!("Live CLI ({turn})")
    } else {
        "Shell idle (no AI Leader harness attached)".to_string()
    }
}

pub(crate) fn connectors_policy_summary(s: &AppState) -> String {
    let parts: Vec<String> = s
        .connectors
        .entries
        .iter()
        .map(|e| {
            let st = if e.enabled { "ON" } else { "OFF" };
            format!("{} {} ({st})", e.id.label(), e.scope.label())
        })
        .collect();
    if parts.is_empty() {
        "none".to_string()
    } else {
        parts.join(", ")
    }
}

pub(crate) fn boss_brief_for_state(s: &AppState) -> String {
    let proj = infer_workspace_project_dir(s.active_ws());
    crate::cdp::build_boss_context_snapshot_full(
        s.active_ws(),
        &leader_identity_summary(s),
        proj.as_deref(),
        &connectors_policy_summary(s),
        s.boss_cdp_opt_in,
    )
}

/// Cross-distro internal GTK4 window capture (`WidgetPaintable` + `Snapshot` + `render_texture`).
/// Works on Hyprland, Sway, GNOME, KDE, X11, and Windows with zero external CLI dependencies.
pub(crate) fn capture_widget_to_png_and_clipboard(
    widget: &gtk::Widget,
    save_path: &std::path::Path,
) -> Result<(i32, i32), String> {
    let win = widget
        .root()
        .and_downcast::<gtk::Window>()
        .ok_or_else(|| "No root GTK window to capture".to_string())?;
    let w = win.width();
    let h = win.height();
    if w <= 0 || h <= 0 {
        return Err("Window has zero dimensions".to_string());
    }
    let renderer = win
        .renderer()
        .ok_or_else(|| "GTK renderer unavailable".to_string())?;
    let paintable = gtk::WidgetPaintable::new(Some(&win));
    let snapshot = gtk::Snapshot::new();
    paintable.snapshot(&snapshot, f64::from(w), f64::from(h));
    let node = snapshot
        .to_node()
        .ok_or_else(|| "Empty widget snapshot".to_string())?;
    let bounds = gtk::graphene::Rect::new(0.0, 0.0, w as f32, h as f32);
    let tex = renderer.render_texture(&node, Some(&bounds));
    if let Some(parent) = save_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    tex.save_to_png(save_path)
        .map_err(|e| format!("Failed saving PNG: {e}"))?;
    widget.clipboard().set_texture(&tex);
    Ok((w, h))
}

fn build_layer_health_json(s: &AppState) -> Value {
    let ws = s.active_ws();
    let pdir = s.boss_profile_dir();
    let cdp_port = crate::cdp::discover_embedded_cdp_port(&pdir);
    let boss_fsm = s
        .active_boss_tab()
        .and_then(|t| s.boss_tab_states.get(&t.id))
        .map(|rt| rt.fsm.label())
        .unwrap_or("Detached");
    let last_frame_rect = s
        .active_boss_tab()
        .and_then(|t| s.app_stage.boss_tab(&t.id))
        .and_then(|e| e.last_frame.as_ref())
        .map(|f| json!({ "root_w": f.root_w, "root_h": f.root_h, "layers": f.layers.len() }));
    let workers_summary: Vec<Value> = ws
        .workers
        .iter()
        .map(|w| json!({ "id": w.id, "name": w.name, "status": w.status.label(), "done": w.done_count() }))
        .collect();
    json!({
        "l6_ui": {
            "focused_panel": s.focused_panel_id,
            "visible_panels": ws.panels.iter().filter(|p| p.visible).count(),
            "connections": ws.connections.len(),
            "surface": format!("{:?}", ws.prefs.canvas_surface),
        },
        "l5_core": {
            "workspace": ws.name,
            "artifacts": ws.artifacts.len(),
            "rules_enabled": ws.rules.iter().filter(|r| r.enabled).count(),
            "events": ws.events.len(),
        },
        "l4_harness": {
            "leader": leader_identity_summary(s),
            "leader_live": s.is_leader_live(),
            "leader_turn": format!("{:?}", s.turn_state(Role::Leader).state),
            "boss_auto_mode": ws.boss_auto_mode,
            "boss_auto_forward_direct": ws.boss_auto_forward_direct,
            "boss_cdp_opt_in": s.boss_cdp_opt_in,
            "boss_fsm": boss_fsm,
            "boss_profile_dir": pdir.display().to_string(),
            "boss_rounds": format!("{}/{}", s.boss_rounds_used, ws.boss_max_rounds.max(1)),
            "boss_last_verdict": s.boss_last_verdict,
            "boss_last_council": s.boss_last_council_summary,
            "workers": workers_summary,
            "failover_profiles": s.failover.profiles.len(),
        },
        "l3_bridges": {
            "ipc_socket": s.ipc_server.as_ref().map(|i| i.sock_path.display().to_string()),
            "cdp_port": cdp_port,
            "connectors": s.connectors.describe_json(),
        },
        "l2_runtime": {
            "wayland_active": s.app_stage.server.is_some(),
            "embedded_tabs": s.app_stage.tabs.len(),
            "boss_viewport": s.app_stage.last_boss_viewport_size,
            "boss_last_frame": last_frame_rect,
        },
        "l1_os_seams": crate::platform::platform_seams_summary(),
    })
}

fn handle_boss_council_async(
    prompt: &str,
    timeout_secs: u64,
    rep_tx: mpsc::SyncSender<PfResponse>,
    st: &SharedState,
    refresh_leader: &Rc<dyn Fn()>,
    sync_log: &Rc<dyn Fn()>,
) {
    let (pdir, tabs, full_prompt, cancel) = {
        let mut s = st.borrow_mut();
        if s.boss_busy {
            let _ = rep_tx.send(PfResponse::err("Boss is busy — wait or click Stop first."));
            return;
        }
        let boss_tabs: Vec<(String, String, String)> = s
            .active_ws()
            .leader_tabs
            .iter()
            .filter(|t| t.kind == crate::model::LeaderTabKind::Boss)
            .filter_map(|t| Some((t.id.clone(), t.label.clone(), t.url.clone()?)))
            .take(2)
            .collect();
        if boss_tabs.is_empty() {
            let _ = rep_tx.send(PfResponse::err("No Boss tabs configured yet."));
            return;
        }
        let proj = infer_workspace_project_dir(s.active_ws());
        let pkt = format!(
            "{}{}{}",
            boss_brief_for_state(&s),
            crate::cdp::build_evidence_packet(s.active_ws(), proj.as_deref(), false),
            prompt
        );
        s.boss_busy = true;
        s.boss_cancel
            .store(false, std::sync::atomic::Ordering::Relaxed);
        s.boss_last_status = Some(format!(
            "Council running across {} tab(s)…",
            boss_tabs.len()
        ));
        (
            s.boss_profile_dir(),
            boss_tabs,
            pkt,
            std::sync::Arc::clone(&s.boss_cancel),
        )
    };
    refresh_leader();

    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let Some(port) = crate::cdp::discover_embedded_cdp_port(&pdir) else {
            let _ = tx.send(Err(
                "Embedded Boss Chrome is not running yet — open a Boss tab first.".to_string(),
            ));
            return;
        };
        let mut handles = Vec::new();
        for (tid, label, url) in tabs {
            let p_copy = full_prompt.clone();
            let c_copy = std::sync::Arc::clone(&cancel);
            handles.push(std::thread::spawn(move || {
                let res = crate::cdp::send_and_wait_boss_reply(
                    port,
                    Some(&url),
                    &p_copy,
                    timeout_secs,
                    &c_copy,
                );
                let verdict = crate::cdp::parse_boss_verdict(&res.reply);
                crate::cdp::CouncilEntry {
                    tab_id: tid,
                    label,
                    url: res.url,
                    state: res.state,
                    verdict,
                    reply: res.reply,
                    elapsed_ms: res.elapsed_ms,
                    reason: res.reason,
                }
            }));
        }
        let entries: Vec<_> = handles.into_iter().filter_map(|h| h.join().ok()).collect();
        let _ = tx.send(Ok(crate::cdp::summarize_council(entries)));
    });

    let st_c = Rc::clone(st);
    let ref_l = Rc::clone(refresh_leader);
    let sync_log_c = Rc::clone(sync_log);
    glib::timeout_add_local(Duration::from_millis(120), move || match rx.try_recv() {
        Ok(Ok(council)) => {
            {
                let mut s = st_c.borrow_mut();
                s.boss_busy = false;
                let summary = format!("Council: {}", council.agreement);
                s.boss_last_council_summary = Some(summary.clone());
                s.boss_last_status = Some(summary.clone());
                let eid = format!("evt-boss-council-{}", s.active_ws().events.len() + 1);
                s.active_ws_mut().push_event_dedup(Event {
                    event_id: eid,
                    request_id: "req-council".to_string(),
                    from_panel_id: Some("leader".to_string()),
                    to_panel_id: Some("work-log".to_string()),
                    connection_id: Some("conn-leader-log".to_string()),
                    from_label: "Council".to_string(),
                    to_label: "Leader".to_string(),
                    kind: EventKind::Returned,
                    summary,
                    timestamp: local_hhmm_now(),
                    source: "boss".to_string(),
                    artifact_ids: Vec::new(),
                    action_used: Some("boss_council".to_string()),
                });
                let tone = if council.agreed {
                    SignalTone::Return
                } else {
                    SignalTone::Alert
                };
                s.emit_beam("leader", "work-log", tone);
            }
            ref_l();
            sync_log_c();
            let _ = rep_tx.send(PfResponse::ok(json!(council)));
            glib::ControlFlow::Break
        }
        Ok(Err(msg)) => {
            st_c.borrow_mut().boss_busy = false;
            st_c.borrow_mut().boss_last_status = Some(msg.clone());
            ref_l();
            let _ = rep_tx.send(PfResponse::err(msg));
            glib::ControlFlow::Break
        }
        Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
        Err(mpsc::TryRecvError::Disconnected) => {
            st_c.borrow_mut().boss_busy = false;
            ref_l();
            let _ = rep_tx.send(PfResponse::err("Council worker disconnected"));
            glib::ControlFlow::Break
        }
    });
}

fn show_layers_health_dialog(
    parent: &gtk::ApplicationWindow,
    state: &SharedState,
    sync_log: &Rc<dyn Fn()>,
    _refresh_leader: &Rc<dyn Fn()>,
) {
    let win = gtk::ApplicationWindow::builder()
        .title("Layers · Live Architecture Health & Replay")
        .transient_for(parent)
        .default_width(720)
        .default_height(560)
        .build();
    win.add_css_class("pw-window-solid");

    let root = gtk::Box::new(gtk::Orientation::Vertical, 10);
    root.set_margin_top(14);
    root.set_margin_bottom(14);
    root.set_margin_start(14);
    root.set_margin_end(14);

    let health = build_layer_health_json(&state.borrow());
    let hdr = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let title = gtk::Label::new(Some("Productivity Workspace — Live 6-Layer Health"));
    title.add_css_class("pw-topbar-title");
    title.set_hexpand(true);
    title.set_halign(gtk::Align::Start);
    let html_btn = gtk::Button::with_label("Open HTML Diagram");
    html_btn.add_css_class("pw-action-btn");
    html_btn.connect_clicked(|_| {
        let path = "/home/farhat/projects/productivity-workspace/docs/architecture-diagram.html";
        let _ = std::process::Command::new("xdg-open").arg(path).spawn();
    });
    hdr.append(&title);
    hdr.append(&html_btn);
    root.append(&hdr);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);
    let col = gtk::Box::new(gtk::Orientation::Vertical, 8);

    let layers = [
        ("L6 · GTK4 Desktop UI", "l6_ui"),
        ("L5 · Pure-Rust Core (frozen)", "l5_core"),
        ("L4 · Multi-Agent Harness", "l4_harness"),
        ("L3 · Protocol Bridges (CDP / IPC / MCP)", "l3_bridges"),
        ("L2 · Embedded Wayland & PTY Runtime", "l2_runtime"),
        ("L1 · OS Platform Seams (Linux → Windows)", "l1_os_seams"),
    ];
    for (lbl, key) in layers {
        let card = gtk::Box::new(gtk::Orientation::Vertical, 4);
        card.add_css_class("pw-connector-row");
        let t = gtk::Label::new(Some(lbl));
        t.add_css_class("pw-worker-name");
        t.set_halign(gtk::Align::Start);
        let body_txt = serde_json::to_string_pretty(&health[key]).unwrap_or_default();
        let b = gtk::Label::new(Some(&body_txt));
        b.add_css_class("pw-mono");
        b.set_halign(gtk::Align::Start);
        b.set_xalign(0.0);
        b.set_wrap(true);
        b.set_selectable(true);
        card.append(&t);
        card.append(&b);
        col.append(&card);
    }

    // Click-to-replay recent Work log traces on the live board
    let replay_hdr = gtk::Label::new(Some("Click-to-Replay Recent Work Log Traces"));
    replay_hdr.add_css_class("pw-worker-name");
    replay_hdr.set_halign(gtk::Align::Start);
    col.append(&replay_hdr);

    let events: Vec<Event> = state
        .borrow()
        .active_ws()
        .events
        .iter()
        .rev()
        .take(10)
        .cloned()
        .collect();
    for ev in events {
        let btn = gtk::Button::with_label(&format!(
            "▶ {}  {} → {}: {}",
            ev.timestamp, ev.from_label, ev.to_label, ev.summary
        ));
        btn.set_has_frame(false);
        btn.add_css_class("pw-connector-row");
        if let Some(child) = btn.child().and_then(|c| c.downcast::<gtk::Label>().ok()) {
            child.set_halign(gtk::Align::Start);
            child.set_ellipsize(gtk::pango::EllipsizeMode::End);
        }
        let st_r = Rc::clone(state);
        let sync_l = Rc::clone(sync_log);
        let from_p = ev
            .from_panel_id
            .clone()
            .unwrap_or_else(|| "leader".to_string());
        let to_p = ev
            .to_panel_id
            .clone()
            .unwrap_or_else(|| "work-log".to_string());
        let ev_id = ev.event_id.clone();
        btn.connect_clicked(move |_| {
            {
                let mut s = st_r.borrow_mut();
                s.active_ws_mut().selected_event_id = Some(ev_id.clone());
                s.emit_beam(&from_p, &to_p, SignalTone::Call);
            }
            sync_l();
        });
        col.append(&btn);
    }

    scroll.set_child(Some(&col));
    root.append(&scroll);
    win.set_child(Some(&root));
    win.present();
}
