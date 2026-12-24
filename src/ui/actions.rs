use std::rc::Rc;

use crate::model::{PanelKind, Role};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewMode {
    Compact,
    Full,
}

#[derive(Clone)]
pub struct AppActions {
    pub sync_all: Rc<dyn Fn()>,
    pub sync_layout_only: Rc<dyn Fn()>,
    pub sync_work_log: Rc<dyn Fn()>,
    pub sync_leader_chrome: Rc<dyn Fn()>,
    pub save_and_sync: Rc<dyn Fn()>,
    pub select_panel: Rc<dyn Fn(String)>,
    pub focus_panel: Rc<dyn Fn(String)>,
    pub exit_focus: Rc<dyn Fn()>,
    pub popout_panel: Rc<dyn Fn(String)>,
    pub return_panel: Rc<dyn Fn(String)>,
    pub hide_panel: Rc<dyn Fn(String)>,
    pub start_keyboard_op: Rc<dyn Fn(String, bool)>,
    pub open_connections_dialog: Rc<dyn Fn(String)>,
    pub open_assign_seat_dialog: Rc<dyn Fn(Role)>,
    pub open_file_for_work_surface: Rc<dyn Fn()>,
    pub open_pin_dialog: Rc<dyn Fn()>,
    pub open_add_app_bridge_dialog: Rc<dyn Fn()>,
    pub open_failover_dialog: Rc<dyn Fn()>,
    pub locate_artifact: Rc<dyn Fn(String)>,
    pub open_pit_or_rules_for_panel: Rc<dyn Fn(PanelKind)>,
    pub select_event: Rc<dyn Fn(String)>,
    pub select_artifact_on_work_surface: Rc<dyn Fn(String)>,
    pub choose_example_artifact: Rc<dyn Fn(String)>,
    pub ask_for_another_example: Rc<dyn Fn(String)>,
    pub start_default_leader: Rc<dyn Fn()>,
    pub open_command_palette: Rc<dyn Fn()>,
    pub apply_tidy_layout: Rc<dyn Fn()>,
    pub refresh_app_stage: Rc<dyn Fn()>,
    pub sync_app_stage: Rc<dyn Fn()>,
    pub refresh_leader: Rc<dyn Fn()>,
    pub open_boss_tab: Rc<dyn Fn(String)>,
    pub refresh_workers: Rc<dyn Fn()>,
    pub refresh_connectors: Rc<dyn Fn()>,
    pub open_layers_dialog: Rc<dyn Fn()>,
    pub run_boss_council: Rc<dyn Fn(String)>,
    pub push_undo: Rc<dyn Fn()>,
    pub schedule_autosave: Rc<dyn Fn()>,
}
