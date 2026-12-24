use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gtk::gdk;
use gtk::prelude::*;

use crate::geometry::{BoardTransform, clamp_move_rect, clamp_resize_rect};
use crate::model::{BoardRect, PanelKind, PanelState, Role};
use crate::ui::actions::{AppActions, ViewMode};
use crate::ui::card_beam::CardBeamOverlay;
use crate::ui::panel_content::build_panel_body;
use crate::ui::state::SharedState;
use crate::ui::terminal_view::format_header_seat_pill;

const SNAP_THRESHOLD: f64 = 4.5;

#[derive(Clone)]
pub struct PanelCardView {
    pub panel_id: String,
    pub root: gtk::Overlay,
    pub beam: CardBeamOverlay,
    card_box: gtk::Box,
    title_btn: gtk::Button,
    title_label: gtk::Label,
    subtitle_label: Option<gtk::Label>,
    subtitle_btn: Option<gtk::Button>,
    leader_tabs_slot: Option<gtk::Box>,
    popout_menu_btn: gtk::Button,
    body_slot: gtk::Box,
    resize_grip: gtk::Box,
}

impl PanelCardView {
    #[must_use]
    pub fn new(
        panel: &PanelState,
        state: &SharedState,
        actions: &AppActions,
        transform_ref: &Rc<Cell<BoardTransform>>,
        scroll_positions: &Rc<RefCell<HashMap<String, f64>>>,
    ) -> Self {
        let panel_id = panel.id.as_str();
        let kind = panel.kind;
        let slot = panel.slot;
        let display_title = state.borrow().display_panel_title(panel);
        let root = gtk::Overlay::new();
        root.set_overflow(gtk::Overflow::Hidden);

        let card_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        card_box.add_css_class("pw-panel-card");
        card_box.set_hexpand(true);
        card_box.set_vexpand(true);

        // Unified single-line header (32 px)
        let header_box = gtk::Box::new(gtk::Orientation::Horizontal, 3);
        header_box.add_css_class("pw-panel-header");

        let is_example = state.borrow().is_example_mode();
        let role_opt = match kind {
            PanelKind::Leader => Some(Role::Leader),
            PanelKind::MainWorker if is_example => Some(Role::MainWorker),
            PanelKind::DeskWorker if is_example => Some(Role::DeskWorker),
            _ => None,
        };

        let led_dot = role_opt.map(|_| {
            let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            dot.add_css_class("pw-led");
            dot.add_css_class("pw-led-idle");
            dot.set_valign(gtk::Align::Center);
            dot
        });

        let title_btn = gtk::Button::new();
        title_btn.set_has_frame(false);
        title_btn.add_css_class("pw-panel-title-btn");
        title_btn.set_hexpand(true);
        title_btn.update_property(&[gtk::accessible::Property::Label(&format!(
            "Panel {slot}: {display_title}"
        ))]);

        let title_inner = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        if let Some(dot) = &led_dot {
            title_inner.append(dot);
        }
        let title_label = gtk::Label::new(Some(&display_title));
        title_label.add_css_class("pw-panel-title");
        title_label.set_halign(gtk::Align::Start);
        title_label.set_ellipsize(gtk::pango::EllipsizeMode::End);
        title_inner.append(&title_label);
        title_btn.set_child(Some(&title_inner));

        // Optional inline seat/status pill inside the card header for agent cards
        let subtitle_label = role_opt.map(|role| {
            let s = state.borrow();
            let seat = s.active_ws().seat_for_role(role);
            let live = s.live_harness(role);
            let ts = s.turn_state(role);
            let pill_txt = format_header_seat_pill(seat, live, Some(ts));
            let pill = gtk::Label::new(Some(&pill_txt));
            pill.add_css_class("pw-panel-subtitle");
            pill.set_ellipsize(gtk::pango::EllipsizeMode::End);
            pill.set_valign(gtk::Align::Center);
            s.session(role)
                .register_chrome(&card_box, led_dot.as_ref(), &pill, true, true);
            pill
        });

        // Panel menu button using crisp GTK symbolic icon
        let menu_btn = gtk::MenuButton::new();
        menu_btn.add_css_class("pw-panel-menu-btn");
        let menu_icon = gtk::Image::from_icon_name("view-more-horizontal-symbolic");
        menu_icon.set_pixel_size(14);
        menu_btn.set_child(Some(&menu_icon));
        menu_btn.set_has_frame(false);
        menu_btn.update_property(&[gtk::accessible::Property::Label(&format!(
            "{display_title} menu"
        ))]);

        let popover = gtk::Popover::new();
        let pop_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
        pop_box.set_margin_top(4);
        pop_box.set_margin_bottom(4);
        pop_box.set_margin_start(4);
        pop_box.set_margin_end(4);

        let focus_btn = make_menu_item("Focus (Enter)");
        let popout_menu_btn = make_menu_item("Pop out");
        let move_keys_btn = make_menu_item("Move with keys");
        let resize_keys_btn = make_menu_item("Resize with keys");
        let conn_btn = make_menu_item("Connections…");
        let hide_btn = make_menu_item("Hide panel");

        for b in [
            &focus_btn,
            &popout_menu_btn,
            &move_keys_btn,
            &resize_keys_btn,
            &conn_btn,
            &hide_btn,
        ] {
            pop_box.append(b);
        }

        // Quick harness switcher inside agent panel menus too
        if let Some(role) = role_opt {
            pop_box.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
            let seat_item = make_menu_item("Assign seat…");
            {
                let cb = Rc::clone(&actions.open_assign_seat_dialog);
                let pop = popover.clone();
                seat_item.connect_clicked(move |_| {
                    pop.popdown();
                    cb(role);
                });
            }
            pop_box.append(&seat_item);
            let switch_row = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            switch_row.set_margin_top(4);
            switch_row.set_margin_start(6);
            switch_row.set_margin_end(6);
            for cli in ["agy", "codex", "claude"] {
                let b = gtk::Button::with_label(cli);
                b.add_css_class("pw-term-chip");
                b.set_hexpand(true);
                let st_c = Rc::clone(state);
                let cli_s = cli.to_string();
                let pop = popover.clone();
                let sync_log = Rc::clone(&actions.sync_work_log);
                b.connect_clicked(move |_| {
                    pop.popdown();
                    let sess = st_c.borrow().session(role).clone();
                    sess.send_command(&cli_s);
                    sync_log();
                });
                switch_row.append(&b);
            }
            pop_box.append(&switch_row);
        }

        popover.set_child(Some(&pop_box));
        menu_btn.set_popover(Some(&popover));

        // Menu actions
        {
            let pid = panel_id.to_string();
            let cb = Rc::clone(&actions.focus_panel);
            let pop = popover.clone();
            focus_btn.connect_clicked(move |_| {
                pop.popdown();
                cb(pid.clone());
            });
        }
        {
            let pid = panel_id.to_string();
            let st_c = Rc::clone(state);
            let pop_cb = Rc::clone(&actions.popout_panel);
            let ret_cb = Rc::clone(&actions.return_panel);
            let pop = popover.clone();
            popout_menu_btn.connect_clicked(move |_| {
                pop.popdown();
                let detached = st_c
                    .borrow()
                    .detached_panels
                    .get(&pid)
                    .copied()
                    .unwrap_or(false);
                if detached {
                    ret_cb(pid.clone());
                } else {
                    pop_cb(pid.clone());
                }
            });
        }
        {
            let pid = panel_id.to_string();
            let cb = Rc::clone(&actions.start_keyboard_op);
            let pop = popover.clone();
            move_keys_btn.connect_clicked(move |_| {
                pop.popdown();
                cb(pid.clone(), false);
            });
        }
        {
            let pid = panel_id.to_string();
            let cb = Rc::clone(&actions.start_keyboard_op);
            let pop = popover.clone();
            resize_keys_btn.connect_clicked(move |_| {
                pop.popdown();
                cb(pid.clone(), true);
            });
        }
        {
            let pid = panel_id.to_string();
            let cb = Rc::clone(&actions.open_connections_dialog);
            let pop = popover.clone();
            conn_btn.connect_clicked(move |_| {
                pop.popdown();
                cb(pid.clone());
            });
        }
        {
            let pid = panel_id.to_string();
            let cb = Rc::clone(&actions.hide_panel);
            let pop = popover.clone();
            hide_btn.connect_clicked(move |_| {
                pop.popdown();
                cb(pid.clone());
            });
        }

        // For Leader (Personal board), Chrome-style tabs + Auto/Fwd live right inside this
        // single 32px top header bar instead of wasting a second stacked row underneath.
        let use_unified_leader_bar = kind == PanelKind::Leader && !is_example;
        if use_unified_leader_bar {
            header_box.add_css_class("pw-leader-unified-header");
        }

        let leader_tabs_slot = use_unified_leader_bar.then(|| {
            let slot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
            slot.set_hexpand(true);
            slot.set_valign(gtk::Align::Fill);
            slot.append(&crate::ui::panel_content::build_leader_tab_bar(
                true, state, actions,
            ));
            header_box.append(&slot);
            title_btn.set_visible(false);
            slot
        });

        header_box.append(&title_btn);
        let subtitle_btn = subtitle_label.as_ref().map(|pill| {
            let pill_btn = gtk::Button::new();
            pill_btn.set_has_frame(false);
            pill_btn.add_css_class("pw-panel-sub-btn");
            pill_btn.set_tooltip_text(Some("Click to configure seat or CLI"));
            pill_btn.set_child(Some(pill));
            if let Some(role) = role_opt {
                let cb = Rc::clone(&actions.open_assign_seat_dialog);
                pill_btn.connect_clicked(move |_| cb(role));
            }
            if use_unified_leader_bar {
                pill_btn.set_visible(false);
            }
            header_box.append(&pill_btn);
            pill_btn
        });
        header_box.append(&menu_btn);

        // Body container
        let body_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
        body_slot.set_vexpand(true);
        body_slot.set_hexpand(true);

        let initial_body = build_panel_body(
            panel_id,
            kind,
            ViewMode::Compact,
            state,
            actions,
            scroll_positions,
        );
        body_slot.append(&initial_body);

        card_box.append(&header_box);
        card_box.append(&body_slot);
        root.set_child(Some(&card_box));

        // GPU perimeter overlay: specular glass rim, cursor hover glint, working comet, arrival flash
        let beam = CardBeamOverlay::new();
        root.add_overlay(&beam);
        {
            let motion = gtk::EventControllerMotion::new();
            let beam_enter = beam.clone();
            motion.connect_enter(move |_, x, y| {
                beam_enter.set_hover(x, y);
            });
            let beam_move = beam.clone();
            motion.connect_motion(move |_, x, y| {
                beam_move.set_hover(x, y);
            });
            let beam_leave = beam.clone();
            motion.connect_leave(move |_| {
                beam_leave.clear_hover();
            });
            card_box.add_controller(motion);
        }

        // Bottom-right resize grip overlay (fades in on card hover)
        let resize_grip = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        resize_grip.add_css_class("pw-resize-grip");
        resize_grip.set_halign(gtk::Align::End);
        resize_grip.set_valign(gtk::Align::End);
        let grip_lbl = gtk::Label::new(Some("◢"));
        grip_lbl.set_pixel_size_hint();
        resize_grip.append(&grip_lbl);
        root.add_overlay(&resize_grip);

        // Select/raise on any press inside card
        {
            let pid = panel_id.to_string();
            let sel_cb = Rc::clone(&actions.select_panel);
            let press = gtk::GestureClick::new();
            press.set_propagation_phase(gtk::PropagationPhase::Capture);
            press.connect_pressed(move |_, _, _, _| {
                sel_cb(pid.clone());
            });
            card_box.add_controller(press);
        }

        // Double-click header to focus
        {
            let pid = panel_id.to_string();
            let focus_cb = Rc::clone(&actions.focus_panel);
            let dbl = gtk::GestureClick::new();
            dbl.set_button(1);
            dbl.connect_pressed(move |_, n_press, _, _| {
                if n_press == 2 {
                    focus_cb(pid.clone());
                }
            });
            header_box.add_controller(dbl);
        }

        // Keyboard shortcuts on header button (Enter -> focus, Shift+F10 -> menu)
        {
            let pid = panel_id.to_string();
            let focus_cb = Rc::clone(&actions.focus_panel);
            let pop = popover.clone();
            let key_ctrl = gtk::EventControllerKey::new();
            key_ctrl.connect_key_pressed(move |_, key, _, mods| {
                if key == gdk::Key::Return || key == gdk::Key::KP_Enter {
                    focus_cb(pid.clone());
                    return gtk::glib::Propagation::Stop;
                }
                if (key == gdk::Key::F10 && mods.contains(gdk::ModifierType::SHIFT_MASK))
                    || key == gdk::Key::Menu
                {
                    pop.popup();
                    return gtk::glib::Propagation::Stop;
                }
                gtk::glib::Propagation::Proceed
            });
            title_btn.add_controller(key_ctrl);
        }

        // Header drag to move with root-relative pointer tracking (zero moving-widget feedback jitter)
        {
            let pid = panel_id.to_string();
            let st_drag = Rc::clone(state);
            let tr_drag = Rc::clone(transform_ref);
            let sync_layout = Rc::clone(&actions.sync_layout_only);
            let push_undo = Rc::clone(&actions.push_undo);
            let card_drag = card_box.clone();
            let title_ref = title_btn.clone();

            let drag = gtk::GestureDrag::new();
            drag.set_button(1);
            let orig_rect: Rc<Cell<Option<BoardRect>>> = Rc::new(Cell::new(None));
            let start_surface_pt: Rc<Cell<Option<(f64, f64)>>> = Rc::new(Cell::new(None));
            let moved: Rc<Cell<bool>> = Rc::new(Cell::new(false));
            let last_rect: Rc<Cell<Option<BoardRect>>> = Rc::new(Cell::new(None));

            let orig_b = Rc::clone(&orig_rect);
            let sr_b = Rc::clone(&start_surface_pt);
            let moved_b = Rc::clone(&moved);
            let lr_b = Rc::clone(&last_rect);
            let st_b = Rc::clone(&st_drag);
            let pid_b = pid.clone();
            drag.connect_drag_begin(move |gesture, _, _| {
                moved_b.set(false);
                sr_b.set(event_surface_pos(gesture));
                let rect = st_b.borrow().active_ws().panel(&pid_b).map(|p| p.rect);
                orig_b.set(rect);
                lr_b.set(rect);
            });

            let orig_u = Rc::clone(&orig_rect);
            let sr_u = Rc::clone(&start_surface_pt);
            let moved_u = Rc::clone(&moved);
            let lr_u = Rc::clone(&last_rect);
            let st_u = Rc::clone(&st_drag);
            let pid_u = pid.clone();
            let cb_u = card_drag.clone();
            drag.connect_drag_update(move |gesture, dx, dy| {
                let Some(start_rect) = orig_u.get() else {
                    return;
                };
                let (real_dx, real_dy) = match (sr_u.get(), event_surface_pos(gesture)) {
                    (Some((ox, oy)), Some((cx, cy))) => (cx - ox, cy - oy),
                    _ => (dx, dy),
                };
                if !moved_u.get() {
                    if real_dx.hypot(real_dy) < 4.0 {
                        return;
                    }
                    moved_u.set(true);
                    cb_u.add_css_class("pw-panel-dragging");
                    push_undo();
                }
                let scale = tr_drag.get().scale.max(0.2);
                let raw = BoardRect {
                    x: (start_rect.x + real_dx / scale).round(),
                    y: (start_rect.y + real_dy / scale).round(),
                    w: start_rect.w,
                    h: start_rect.h,
                };
                let disable_snap = gesture
                    .current_event_state()
                    .contains(gdk::ModifierType::SHIFT_MASK);
                let changed = {
                    let mut s = st_u.borrow_mut();
                    let (snapped, guides) = if disable_snap {
                        (raw, Vec::new())
                    } else {
                        let others: Vec<BoardRect> = s
                            .active_ws()
                            .panels
                            .iter()
                            .filter(|p| p.visible && p.id != pid_u)
                            .map(|p| p.rect)
                            .collect();
                        compute_snap_and_guides(raw, &others)
                    };
                    let clamped = clamp_move_rect(snapped);
                    let guides_changed = s.drag_guides != guides;
                    let rect_changed = lr_u.get().is_none_or(|prev| {
                        (prev.x - clamped.x).abs() >= 0.5 || (prev.y - clamped.y).abs() >= 0.5
                    });
                    if rect_changed || guides_changed {
                        if let Some(p) = s.active_ws_mut().panel_mut(&pid_u) {
                            p.rect = clamped;
                        }
                        s.drag_guides = guides;
                        lr_u.set(Some(clamped));
                        true
                    } else {
                        false
                    }
                };
                if changed {
                    sync_layout();
                }
            });

            let moved_e = Rc::clone(&moved);
            let orig_e = Rc::clone(&orig_rect);
            let sr_e = Rc::clone(&start_surface_pt);
            let st_e = Rc::clone(&st_drag);
            let sync_e = Rc::clone(&actions.sync_layout_only);
            let cb_e = card_drag;
            drag.connect_drag_end(move |_, _, _| {
                orig_e.set(None);
                sr_e.set(None);
                cb_e.remove_css_class("pw-panel-dragging");
                let had_move = moved_e.replace(false);
                {
                    let mut s = st_e.borrow_mut();
                    s.drag_guides.clear();
                    if had_move {
                        s.save_personal_now();
                    }
                }
                // Only update layout & clear guides — never rebuild all 8 card bodies / PTYs on drop!
                sync_e();
            });

            if use_unified_leader_bar {
                header_box.add_controller(drag);
            } else {
                title_ref.add_controller(drag);
            }
        }

        // Bottom-right corner drag to resize with surface-relative pointer tracking
        {
            let pid = panel_id.to_string();
            let st_res = Rc::clone(state);
            let tr_res = Rc::clone(transform_ref);
            let sync_layout = Rc::clone(&actions.sync_layout_only);
            let push_undo = Rc::clone(&actions.push_undo);
            let card_res = card_box.clone();
            let grip_ref = resize_grip.clone();

            let drag = gtk::GestureDrag::new();
            drag.set_button(1);
            let orig_rect: Rc<Cell<Option<BoardRect>>> = Rc::new(Cell::new(None));
            let start_surface_pt: Rc<Cell<Option<(f64, f64)>>> = Rc::new(Cell::new(None));
            let resized: Rc<Cell<bool>> = Rc::new(Cell::new(false));
            let last_rect: Rc<Cell<Option<BoardRect>>> = Rc::new(Cell::new(None));

            let orig_b = Rc::clone(&orig_rect);
            let sr_b = Rc::clone(&start_surface_pt);
            let res_b = Rc::clone(&resized);
            let lr_b = Rc::clone(&last_rect);
            let st_b = Rc::clone(&st_res);
            let pid_b = pid.clone();
            drag.connect_drag_begin(move |gesture, _, _| {
                res_b.set(false);
                sr_b.set(event_surface_pos(gesture));
                let rect = st_b.borrow().active_ws().panel(&pid_b).map(|p| p.rect);
                orig_b.set(rect);
                lr_b.set(rect);
            });

            let orig_u = Rc::clone(&orig_rect);
            let sr_u = Rc::clone(&start_surface_pt);
            let res_u = Rc::clone(&resized);
            let lr_u = Rc::clone(&last_rect);
            let st_u = Rc::clone(&st_res);
            let pid_u = pid.clone();
            let cb_u = card_res.clone();
            drag.connect_drag_update(move |gesture, dx, dy| {
                let Some(start_rect) = orig_u.get() else {
                    return;
                };
                let (real_dx, real_dy) = match (sr_u.get(), event_surface_pos(gesture)) {
                    (Some((ox, oy)), Some((cx, cy))) => (cx - ox, cy - oy),
                    _ => (dx, dy),
                };
                if !res_u.get() {
                    if real_dx.hypot(real_dy) < 2.0 {
                        return;
                    }
                    res_u.set(true);
                    cb_u.add_css_class("pw-panel-dragging");
                    push_undo();
                }
                let scale = tr_res.get().scale.max(0.2);
                let next = clamp_resize_rect(BoardRect {
                    x: start_rect.x,
                    y: start_rect.y,
                    w: (start_rect.w + real_dx / scale).round(),
                    h: (start_rect.h + real_dy / scale).round(),
                });
                let rect_changed = lr_u.get().is_none_or(|prev| {
                    (prev.w - next.w).abs() >= 0.5 || (prev.h - next.h).abs() >= 0.5
                });
                if rect_changed {
                    if let Some(p) = st_u.borrow_mut().active_ws_mut().panel_mut(&pid_u) {
                        p.rect = next;
                    }
                    lr_u.set(Some(next));
                    sync_layout();
                }
            });

            let res_e = Rc::clone(&resized);
            let orig_e = Rc::clone(&orig_rect);
            let sr_e = Rc::clone(&start_surface_pt);
            let st_e = Rc::clone(&st_res);
            let cb_e = card_res;
            drag.connect_drag_end(move |_, _, _| {
                orig_e.set(None);
                sr_e.set(None);
                cb_e.remove_css_class("pw-panel-dragging");
                if res_e.replace(false) {
                    st_e.borrow_mut().save_personal_now();
                }
            });

            grip_ref.add_controller(drag);
        }

        Self {
            panel_id: panel_id.to_string(),
            root,
            beam,
            card_box,
            title_btn,
            title_label,
            subtitle_label,
            subtitle_btn,
            leader_tabs_slot,
            popout_menu_btn,
            body_slot,
            resize_grip,
        }
    }

    pub fn refresh_leader_header(&self, state: &SharedState, actions: &AppActions) {
        let Some(slot) = &self.leader_tabs_slot else {
            return;
        };
        let detached = state
            .borrow()
            .detached_panels
            .get(&self.panel_id)
            .copied()
            .unwrap_or(false);
        if detached {
            slot.set_visible(false);
            self.title_btn.set_visible(true);
            return;
        }
        while let Some(child) = slot.first_child() {
            slot.remove(&child);
        }
        slot.append(&crate::ui::panel_content::build_leader_tab_bar(
            true, state, actions,
        ));
        slot.set_visible(true);
        self.title_btn.set_visible(false);
    }

    pub fn focus_header(&self) {
        self.title_btn.grab_focus();
    }

    pub fn update_chrome(
        &self,
        title: &str,
        selected: bool,
        detached: bool,
        visible: bool,
        width: f64,
    ) {
        if self.root.get_visible() != visible {
            self.root.set_visible(visible);
        }
        if self.title_label.text() != title {
            self.title_label.set_text(title);
        }
        // Keep the unified Leader header clean (tabs + Auto + Fwd + menu).
        let show_sub = !detached && width >= 220.0 && self.leader_tabs_slot.is_none();
        if let Some(sub) = &self.subtitle_label
            && sub.is_visible() != show_sub
        {
            sub.set_visible(show_sub);
        }
        if let Some(btn) = &self.subtitle_btn
            && btn.is_visible() != show_sub
        {
            btn.set_visible(show_sub);
        }
        if self.card_box.has_css_class("pw-panel-selected") != selected {
            if selected {
                self.card_box.add_css_class("pw-panel-selected");
            } else {
                self.card_box.remove_css_class("pw-panel-selected");
            }
        }
        if self.card_box.has_css_class("pw-panel-detached") != detached {
            if detached {
                self.card_box.add_css_class("pw-panel-detached");
                self.popout_menu_btn.set_label("Return here");
                self.resize_grip.set_visible(false);
            } else {
                self.card_box.remove_css_class("pw-panel-detached");
                self.popout_menu_btn.set_label("Pop out");
                self.resize_grip.set_visible(true);
            }
        }
    }

    pub fn refresh_body(
        &self,
        kind: PanelKind,
        state: &SharedState,
        actions: &AppActions,
        scroll_positions: &Rc<RefCell<HashMap<String, f64>>>,
    ) {
        while let Some(child) = self.body_slot.first_child() {
            self.body_slot.remove(&child);
        }
        let body = build_panel_body(
            &self.panel_id,
            kind,
            ViewMode::Compact,
            state,
            actions,
            scroll_positions,
        );
        self.body_slot.append(&body);
    }
}

trait GripHintExt {
    fn set_pixel_size_hint(&self);
}

impl GripHintExt for gtk::Label {
    fn set_pixel_size_hint(&self) {
        self.add_css_class("pw-mono");
        self.set_valign(gtk::Align::End);
        self.set_halign(gtk::Align::End);
    }
}

/// Reads the hardware pointer position directly in stationary top-level `gdk::Surface`
/// coordinates so moving or resizing the dragged widget itself can never oscillate or double-count.
fn event_surface_pos(gesture: &gtk::GestureDrag) -> Option<(f64, f64)> {
    if let Some(pos) = gesture.current_event().and_then(|e| e.position()) {
        return Some(pos);
    }
    let widget = gesture.widget()?;
    let surface = widget.native()?.surface()?;
    let device = gesture.current_event_device()?;
    surface.device_position(&device).map(|(x, y, _)| (x, y))
}

fn compute_snap_and_guides(raw: BoardRect, others: &[BoardRect]) -> (BoardRect, Vec<(bool, f64)>) {
    let mut x = raw.x;
    let mut y = raw.y;
    let mut best_dx = SNAP_THRESHOLD + 0.01;
    let mut best_dy = SNAP_THRESHOLD + 0.01;
    let mut snap_x: Option<f64> = None;
    let mut snap_y: Option<f64> = None;

    let my_xs = [raw.x, raw.x + raw.w * 0.5, raw.x + raw.w];
    let my_ys = [raw.y, raw.y + raw.h * 0.5, raw.y + raw.h];

    for o in others {
        let tgt_xs = [o.x, o.x + o.w * 0.5, o.x + o.w];
        for (mi, &mx) in my_xs.iter().enumerate() {
            for &tx in &tgt_xs {
                let d = (tx - mx).abs();
                if d < best_dx {
                    best_dx = d;
                    x = match mi {
                        0 => tx,
                        1 => tx - raw.w * 0.5,
                        _ => tx - raw.w,
                    };
                    snap_x = Some(tx);
                }
            }
        }
        let tgt_ys = [o.y, o.y + o.h * 0.5, o.y + o.h];
        for (mi, &my) in my_ys.iter().enumerate() {
            for &ty in &tgt_ys {
                let d = (ty - my).abs();
                if d < best_dy {
                    best_dy = d;
                    y = match mi {
                        0 => ty,
                        1 => ty - raw.h * 0.5,
                        _ => ty - raw.h,
                    };
                    snap_y = Some(ty);
                }
            }
        }
    }

    let mut guides = Vec::new();
    if let Some(gx) = snap_x {
        guides.push((true, gx));
    }
    if let Some(gy) = snap_y {
        guides.push((false, gy));
    }
    (BoardRect::new(x, y, raw.w, raw.h), guides)
}

fn make_menu_item(label: &str) -> gtk::Button {
    let btn = gtk::Button::with_label(label);
    btn.set_has_frame(false);
    btn.add_css_class("pw-row-item");
    if let Some(lbl) = btn.child().and_then(|c| c.downcast::<gtk::Label>().ok()) {
        lbl.set_halign(gtk::Align::Start);
        lbl.add_css_class("pw-body-text");
    }
    btn
}
