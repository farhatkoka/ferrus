use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;

use crate::model::CanvasSurface;
use crate::ui::actions::{AppActions, ViewMode};
use crate::ui::panel_content::build_panel_body;
use crate::ui::state::SharedState;

pub fn open_or_raise_popout(
    app: &gtk::Application,
    panel_id: &str,
    state: &SharedState,
    actions: &AppActions,
    scroll_positions: &Rc<RefCell<HashMap<String, f64>>>,
) {
    // Presenting an already-detached panel raises its existing native window without duplicating.
    let existing = state.borrow().popout_windows.get(panel_id).cloned();
    if let Some(win) = existing {
        win.present();
        return;
    }

    let (title, kind, saved_size, surface) = {
        let st = state.borrow();
        let ws = st.active_ws();
        let Some(panel) = ws.panel(panel_id) else {
            return;
        };
        let size = panel.popout_size.unwrap_or((640, 520));
        (
            st.display_panel_title(panel),
            panel.kind,
            size,
            ws.prefs.canvas_surface,
        )
    };

    let win = gtk::ApplicationWindow::builder()
        .application(app)
        .title(format!("{title} · Workspace"))
        .default_width(saved_size.0.max(360))
        .default_height(saved_size.1.max(280))
        .build();

    apply_window_surface_class(&win, surface);

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
    let topbar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    topbar.add_css_class("pw-topbar");

    let lbl = gtk::Label::new(Some(&title));
    lbl.add_css_class("pw-topbar-title");
    lbl.set_hexpand(true);
    lbl.set_halign(gtk::Align::Start);

    let ret_btn = gtk::Button::with_label("Return to board");
    ret_btn.add_css_class("pw-action-btn");
    ret_btn.add_css_class("pw-primary");
    {
        let pid = panel_id.to_string();
        let ret_cb = Rc::clone(&actions.return_panel);
        ret_btn.connect_clicked(move |_| ret_cb(pid.clone()));
    }

    let brand_dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    brand_dot.add_css_class("pw-brand-dot");
    brand_dot.set_valign(gtk::Align::Center);
    topbar.append(&brand_dot);
    topbar.append(&lbl);
    topbar.append(&ret_btn);

    let content_slot = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content_slot.set_vexpand(true);
    content_slot.set_hexpand(true);
    content_slot.add_css_class("pw-panel-card");
    content_slot.set_margin_top(10);
    content_slot.set_margin_bottom(10);
    content_slot.set_margin_start(10);
    content_slot.set_margin_end(10);

    let body = build_panel_body(
        panel_id,
        kind,
        ViewMode::Full,
        state,
        actions,
        scroll_positions,
    );
    content_slot.append(&body);

    root.append(&topbar);
    root.append(&content_slot);
    win.set_child(Some(&root));

    // Close button docks the panel back into the board and persists preferred popout size.
    {
        let pid = panel_id.to_string();
        let st_close = Rc::clone(state);
        let ret_cb = Rc::clone(&actions.return_panel);
        win.connect_close_request(move |w| {
            let (cw, ch) = (w.width(), w.height());
            if cw > 200 && ch > 160 {
                let mut s = st_close.borrow_mut();
                if let Some(p) = s.active_ws_mut().panel_mut(&pid) {
                    p.popout_size = Some((cw, ch));
                }
            }
            let pid_idle = pid.clone();
            let ret_idle = Rc::clone(&ret_cb);
            glib::idle_add_local_once(move || ret_idle(pid_idle));
            glib::Propagation::Proceed
        });
    }

    {
        let mut st = state.borrow_mut();
        st.popout_windows.insert(panel_id.to_string(), win.clone());
        st.detached_panels.insert(panel_id.to_string(), true);
    }

    win.present();
}

pub fn refresh_popout_contents(
    state: &SharedState,
    actions: &AppActions,
    scroll_positions: &Rc<RefCell<HashMap<String, f64>>>,
) {
    let entries: Vec<(String, gtk::ApplicationWindow)> = state
        .borrow()
        .popout_windows
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    for (pid, win) in entries {
        let (title, kind, surface) = {
            let st = state.borrow();
            let ws = st.active_ws();
            let Some(p) = ws.panel(&pid) else {
                continue;
            };
            (st.display_panel_title(p), p.kind, ws.prefs.canvas_surface)
        };
        apply_window_surface_class(&win, surface);
        win.set_title(Some(&format!("{title} · Workspace")));

        if let Some(root) = win.child().and_then(|c| c.downcast::<gtk::Box>().ok())
            && let Some(content_slot) = root
                .last_child()
                .and_then(|c| c.downcast::<gtk::Box>().ok())
        {
            while let Some(ch) = content_slot.first_child() {
                content_slot.remove(&ch);
            }
            let body =
                build_panel_body(&pid, kind, ViewMode::Full, state, actions, scroll_positions);
            content_slot.append(&body);
        }
    }
}

pub fn close_and_dock_popout(panel_id: &str, state: &SharedState) {
    let win_opt = {
        let mut st = state.borrow_mut();
        st.detached_panels.insert(panel_id.to_string(), false);
        st.popout_windows.remove(panel_id)
    };
    if let Some(win) = win_opt {
        let (cw, ch) = (win.width(), win.height());
        if cw > 200 && ch > 160 {
            let mut st = state.borrow_mut();
            if let Some(p) = st.active_ws_mut().panel_mut(panel_id) {
                p.popout_size = Some((cw, ch));
            }
        }
        win.destroy();
    }
}

pub fn close_all_popouts(state: &SharedState) {
    let wins: Vec<(String, gtk::ApplicationWindow)> = {
        let mut st = state.borrow_mut();
        st.detached_panels.clear();
        st.popout_windows.drain().collect()
    };
    for (pid, win) in wins {
        let (cw, ch) = (win.width(), win.height());
        if cw > 200
            && ch > 160
            && let Some(p) = state.borrow_mut().active_ws_mut().panel_mut(&pid)
        {
            p.popout_size = Some((cw, ch));
        }
        win.destroy();
    }
}

pub fn apply_window_surface_class(win: &gtk::ApplicationWindow, surface: CanvasSurface) {
    match surface {
        CanvasSurface::Solid => {
            win.remove_css_class("pw-window-transparent");
            win.add_css_class("pw-window-solid");
        }
        CanvasSurface::Transparent => {
            win.remove_css_class("pw-window-solid");
            win.add_css_class("pw-window-transparent");
        }
    }
}
