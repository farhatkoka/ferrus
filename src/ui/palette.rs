use std::cell::RefCell;
use std::rc::Rc;

use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::prelude::*;

use crate::files::{mount_disk_label, unmounted_artifact_disk_labels};
use crate::model::{CanvasSurface, PanelKind, Role};
use crate::ui::actions::AppActions;
use crate::ui::state::SharedState;

#[derive(Clone)]
struct PaletteItem {
    title: String,
    subtitle: String,
    icon: &'static str,
    shortcut: &'static str,
    run: Rc<dyn Fn()>,
}

pub fn show_command_palette(
    parent: &gtk::ApplicationWindow,
    state: &SharedState,
    actions: &AppActions,
) {
    let win = gtk::Window::builder()
        .transient_for(parent)
        .modal(true)
        .decorated(false)
        .default_width(540)
        .default_height(380)
        .resizable(false)
        .build();
    win.add_css_class("pw-palette-window");

    let items = build_palette_items(&win, state, actions);

    let root = gtk::Box::new(gtk::Orientation::Vertical, 0);

    let hdr = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    hdr.add_css_class("pw-palette-header");
    let search_icon = gtk::Image::from_icon_name("system-search-symbolic");
    search_icon.set_pixel_size(15);
    search_icon.set_opacity(0.60);
    search_icon.set_margin_start(6);

    let entry = gtk::Entry::new();
    entry.add_css_class("pw-palette-entry");
    entry.set_hexpand(true);
    entry.set_placeholder_text(Some("Search panels, actions, bridges, drives…"));

    let esc_hint = gtk::Label::new(Some("Esc"));
    esc_hint.add_css_class("pw-kbd-hint");
    esc_hint.set_valign(gtk::Align::Center);
    esc_hint.set_margin_end(6);

    hdr.append(&search_icon);
    hdr.append(&entry);
    hdr.append(&esc_hint);
    root.append(&hdr);

    let scroll = gtk::ScrolledWindow::new();
    scroll.set_vexpand(true);
    scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
    let list_box = gtk::Box::new(gtk::Orientation::Vertical, 2);
    list_box.set_margin_top(6);
    list_box.set_margin_bottom(8);
    list_box.set_margin_start(8);
    list_box.set_margin_end(8);
    scroll.set_child(Some(&list_box));
    root.append(&scroll);

    win.set_child(Some(&root));

    let filtered: Rc<RefCell<Vec<PaletteItem>>> = Rc::new(RefCell::new(items.clone()));
    let selected_idx: Rc<std::cell::Cell<usize>> = Rc::new(std::cell::Cell::new(0));

    let rebuild: Rc<dyn Fn(&str)> = {
        let lb = list_box.clone();
        let all_items = items.clone();
        let filt_ref = Rc::clone(&filtered);
        let sel_ref = Rc::clone(&selected_idx);
        let w_close = win.clone();
        Rc::new(move |query: &str| {
            while let Some(c) = lb.first_child() {
                lb.remove(&c);
            }
            let q = query.trim().to_ascii_lowercase();
            let mut next = Vec::new();
            for it in &all_items {
                if q.is_empty()
                    || it.title.to_ascii_lowercase().contains(&q)
                    || it.subtitle.to_ascii_lowercase().contains(&q)
                {
                    next.push(it.clone());
                }
            }
            let sel = if next.is_empty() {
                0
            } else {
                sel_ref.get().min(next.len() - 1)
            };
            sel_ref.set(sel);

            if next.is_empty() {
                let empty = gtk::Label::new(Some("No matching commands"));
                empty.add_css_class("pw-muted-text");
                empty.set_margin_top(20);
                lb.append(&empty);
            } else {
                for (idx, it) in next.iter().enumerate() {
                    let btn = gtk::Button::new();
                    btn.set_has_frame(false);
                    btn.add_css_class("pw-palette-row");
                    if idx == sel {
                        btn.add_css_class("pw-palette-selected");
                    }
                    let row = gtk::Box::new(gtk::Orientation::Horizontal, 10);
                    let ic = gtk::Image::from_icon_name(it.icon);
                    ic.set_pixel_size(14);
                    ic.add_css_class("pw-row-icon");

                    let col = gtk::Box::new(gtk::Orientation::Vertical, 1);
                    col.set_hexpand(true);
                    let tl = gtk::Label::new(Some(&it.title));
                    tl.add_css_class("pw-body-text");
                    tl.set_halign(gtk::Align::Start);
                    let sl = gtk::Label::new(Some(&it.subtitle));
                    sl.add_css_class("pw-muted-text");
                    sl.set_halign(gtk::Align::Start);
                    sl.set_ellipsize(gtk::pango::EllipsizeMode::End);
                    col.append(&tl);
                    col.append(&sl);

                    row.append(&ic);
                    row.append(&col);
                    if !it.shortcut.is_empty() {
                        let sc = gtk::Label::new(Some(it.shortcut));
                        sc.add_css_class("pw-kbd-hint");
                        sc.set_valign(gtk::Align::Center);
                        row.append(&sc);
                    }
                    btn.set_child(Some(&row));

                    let run = Rc::clone(&it.run);
                    let wc = w_close.clone();
                    btn.connect_clicked(move |_| {
                        wc.close();
                        run();
                    });
                    lb.append(&btn);
                }
            }
            *filt_ref.borrow_mut() = next;
        })
    };

    rebuild("");

    {
        let rb = Rc::clone(&rebuild);
        let sel_ref = Rc::clone(&selected_idx);
        entry.connect_changed(move |e| {
            sel_ref.set(0);
            rb(&e.text());
        });
    }

    {
        let filt_ref = Rc::clone(&filtered);
        let sel_ref = Rc::clone(&selected_idx);
        let wc = win.clone();
        entry.connect_activate(move |_| {
            let run_opt = filt_ref
                .borrow()
                .get(sel_ref.get())
                .map(|it| Rc::clone(&it.run));
            if let Some(run) = run_opt {
                wc.close();
                run();
            }
        });
    }

    {
        let rb = Rc::clone(&rebuild);
        let e_ref = entry.clone();
        let filt_ref = Rc::clone(&filtered);
        let sel_ref = Rc::clone(&selected_idx);
        let wc = win.clone();
        let key_ctrl = gtk::EventControllerKey::new();
        key_ctrl.set_propagation_phase(gtk::PropagationPhase::Capture);
        key_ctrl.connect_key_pressed(move |_, key, _, _| match key {
            gdk::Key::Escape => {
                wc.close();
                glib::Propagation::Stop
            }
            gdk::Key::Down => {
                let len = filt_ref.borrow().len();
                if len > 0 {
                    sel_ref.set((sel_ref.get() + 1) % len);
                    rb(&e_ref.text());
                }
                glib::Propagation::Stop
            }
            gdk::Key::Up => {
                let len = filt_ref.borrow().len();
                if len > 0 {
                    sel_ref.set(if sel_ref.get() == 0 {
                        len - 1
                    } else {
                        sel_ref.get() - 1
                    });
                    rb(&e_ref.text());
                }
                glib::Propagation::Stop
            }
            _ => glib::Propagation::Proceed,
        });
        win.add_controller(key_ctrl);
    }

    win.present();
    entry.grab_focus();
}

fn build_palette_items(
    win: &gtk::Window,
    state: &SharedState,
    actions: &AppActions,
) -> Vec<PaletteItem> {
    let mut items = Vec::new();
    let _ = win;

    // Smart unmounted drive actions first when artifacts point to unmounted disks
    let unmounted = unmounted_artifact_disk_labels(state.borrow().active_ws());
    for label in unmounted {
        let sync = Rc::clone(&actions.sync_all);
        let lbl_c = label.clone();
        items.push(PaletteItem {
            title: format!("Mount {label} drive"),
            subtitle: format!("Restore missing files under /run/media/.../{label}"),
            icon: "drive-harddisk-symbolic",
            shortcut: "",
            run: Rc::new(move || {
                let l = lbl_c.clone();
                let sync_d = Rc::clone(&sync);
                glib::MainContext::default().spawn_local(async move {
                    let _ = gio::spawn_blocking(move || mount_disk_label(&l)).await;
                    sync_d();
                });
            }),
        });
    }

    // Primary actions
    let leader_live = state.borrow().is_leader_live();
    if !leader_live {
        let cb = Rc::clone(&actions.start_default_leader);
        items.push(PaletteItem {
            title: "Start Leader".to_string(),
            subtitle: "Launch assigned Leader CLI and unlock Bridger".to_string(),
            icon: "media-playback-start-symbolic",
            shortcut: "",
            run: cb,
        });
    } else {
        let cb = Rc::clone(&actions.open_add_app_bridge_dialog);
        items.push(PaletteItem {
            title: "Connect app (Bridger)".to_string(),
            subtitle: "Scaffold a new pure-Rust app bridge via Leader".to_string(),
            icon: "list-add-symbolic",
            shortcut: "",
            run: cb,
        });
    }

    {
        let cb = Rc::clone(&actions.apply_tidy_layout);
        items.push(PaletteItem {
            title: "Tidy studio layout".to_string(),
            subtitle: "Align all 10 panels into a balanced 4-column grid".to_string(),
            icon: "view-grid-symbolic",
            shortcut: "",
            run: cb,
        });
    }
    {
        let st_c = Rc::clone(state);
        let save_s = Rc::clone(&actions.save_and_sync);
        let is_trans =
            state.borrow().active_ws().prefs.canvas_surface == CanvasSurface::Transparent;
        items.push(PaletteItem {
            title: if is_trans {
                "Switch to solid matte canvas".to_string()
            } else {
                "Switch to transparent canvas".to_string()
            },
            subtitle: "Toggle between clear see-through wallpaper and solid matte".to_string(),
            icon: "weather-clear-night-symbolic",
            shortcut: "",
            run: Rc::new(move || {
                {
                    let mut s = st_c.borrow_mut();
                    let next = match s.active_ws().prefs.canvas_surface {
                        CanvasSurface::Solid => CanvasSurface::Transparent,
                        CanvasSurface::Transparent => CanvasSurface::Solid,
                    };
                    s.active_ws_mut().prefs.canvas_surface = next;
                }
                save_s();
            }),
        });
    }
    {
        let cb = Rc::clone(&actions.open_failover_dialog);
        items.push(PaletteItem {
            title: "Open Failover & fleet".to_string(),
            subtitle: "Manage accounts, SSH targets, and quota cooldowns".to_string(),
            icon: "network-server-symbolic",
            shortcut: "",
            run: cb,
        });
    }
    {
        let cb = Rc::clone(&actions.open_file_for_work_surface);
        items.push(PaletteItem {
            title: "Open file on Work surface…".to_string(),
            subtitle: "Attach a local image, Markdown doc, or project file".to_string(),
            icon: "document-open-symbolic",
            shortcut: "",
            run: cb,
        });
    }
    {
        let cb = Rc::clone(&actions.open_pin_dialog);
        items.push(PaletteItem {
            title: "Pin note or file…".to_string(),
            subtitle: "Save a standing note or artifact pin".to_string(),
            icon: "bookmark-new-symbolic",
            shortcut: "",
            run: cb,
        });
    }
    {
        let st_c = Rc::clone(state);
        let save_s = Rc::clone(&actions.save_and_sync);
        items.push(PaletteItem {
            title: "Restore sketch layout".to_string(),
            subtitle: "Reset panel rectangles to the original drawing".to_string(),
            icon: "edit-undo-symbolic",
            shortcut: "",
            run: Rc::new(move || {
                st_c.borrow_mut().restore_sketch_layout();
                save_s();
            }),
        });
    }
    if !state.borrow().undo_stack.is_empty() {
        let st_c = Rc::clone(state);
        let save_s = Rc::clone(&actions.save_and_sync);
        items.push(PaletteItem {
            title: "Undo last layout change".to_string(),
            subtitle: "Revert the previous move, resize, hide, or tidy".to_string(),
            icon: "edit-undo-symbolic",
            shortcut: "",
            run: Rc::new(move || {
                if st_c.borrow_mut().pop_undo() {
                    save_s();
                }
            }),
        });
    }

    // Focus any of the 10 panels
    let panel_shortcuts = [
        "Ctrl+1", "Ctrl+2", "Ctrl+3", "Ctrl+4", "Ctrl+5", "Ctrl+6", "Ctrl+7", "Ctrl+8", "Ctrl+9",
        "Ctrl+0",
    ];
    let panel_list: Vec<(String, String, &'static str)> = {
        let s = state.borrow();
        let ws = s.active_ws();
        PanelKind::ALL
            .into_iter()
            .filter_map(|k| ws.panel(k.default_id()))
            .map(|p| {
                let sc = panel_shortcuts
                    .get(p.slot.saturating_sub(1) as usize)
                    .copied()
                    .unwrap_or("");
                (p.id.clone(), s.display_panel_title(p), sc)
            })
            .collect()
    };
    for (pid, title, sc) in panel_list {
        let focus_cb = Rc::clone(&actions.focus_panel);
        let pid_c = pid.clone();
        items.push(PaletteItem {
            title: format!("Focus {title}"),
            subtitle: format!("Expand {title} to fill the workspace"),
            icon: "view-fullscreen-symbolic",
            shortcut: sc,
            run: Rc::new(move || focus_cb(pid_c.clone())),
        });
    }

    // Seat pickers
    for (role, label) in [
        (Role::Leader, "Leader"),
        (Role::MainWorker, "Main worker"),
        (Role::DeskWorker, "Desk worker"),
    ] {
        let cb = Rc::clone(&actions.open_assign_seat_dialog);
        items.push(PaletteItem {
            title: format!("Assign {label} seat…"),
            subtitle: format!("Pick CLI profile, model, or instance ID for {label}"),
            icon: "avatar-default-symbolic",
            shortcut: "",
            run: Rc::new(move || cb(role)),
        });
    }

    items
}
