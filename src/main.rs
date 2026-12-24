use std::cell::RefCell;
use std::rc::Rc;

use gtk::gio;
use gtk::glib;
use gtk::prelude::*;

use productivity_workspace::pf_ipc::{run_ctl_cli, run_mcp_stdio};
use productivity_workspace::ui::board::{BoardHandle, build_and_present};
use productivity_workspace::ui::style::install_app_css;

const APP_ID: &str = "in.farhatiqbal.ProductivityWorkspace";

fn main() -> glib::ExitCode {
    let raw_args: Vec<String> = std::env::args().collect();
    if raw_args.iter().any(|a| a == "--mcp") {
        let code = run_mcp_stdio();
        return glib::ExitCode::from(code.clamp(0, 255) as u8);
    }
    if raw_args.get(1).map(String::as_str) == Some("ctl") {
        let code = run_ctl_cli(&raw_args[2..]);
        return glib::ExitCode::from(code.clamp(0, 255) as u8);
    }

    let app = gtk::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::HANDLES_COMMAND_LINE)
        .build();

    app.add_main_option(
        "example",
        glib::Char::from(b'e'),
        glib::OptionFlags::NONE,
        glib::OptionArg::None,
        "Open directly into the offline Window study example replay",
        None,
    );

    let board_handle: Rc<RefCell<Option<BoardHandle>>> = Rc::new(RefCell::new(None));

    app.connect_startup(|_| {
        install_app_css();
    });

    let handle_activate = Rc::clone(&board_handle);
    app.connect_activate(move |app| {
        build_and_present(app, false, &handle_activate);
    });

    let handle_cmd = Rc::clone(&board_handle);
    app.connect_command_line(move |app, cmd| {
        let start_example = cmd.options_dict().contains("example");
        build_and_present(app, start_example, &handle_cmd);
        glib::ExitCode::SUCCESS
    });

    app.run()
}
