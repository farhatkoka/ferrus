use std::cell::{Cell, RefCell};
use std::fs;
use std::path::PathBuf;
use std::rc::Rc;

use gtk::gdk;
use gtk::gio;
use gtk::glib;
use gtk::graphene;
use gtk::pango;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

use crate::harness_layer::{AgentTurnState, DetectedHarness, TurnStateReport};
use crate::model::{Role, Seat};
use crate::pty_term::{DEFAULT_BG, PtyLaunchConfig, PtyTerminal, Rgb, TermCell};

thread_local! {
    static TERM_VIEWS: RefCell<Vec<glib::WeakRef<TerminalView>>> = const { RefCell::new(Vec::new()) };
}

fn notify_all_term_views() {
    TERM_VIEWS.with(|list| {
        let mut views = list.borrow_mut();
        views.retain(|w| {
            if let Some(v) = w.upgrade() {
                v.queue_draw();
                true
            } else {
                false
            }
        });
    });
}

#[derive(Clone)]
struct AgentChromeHandle {
    card_box: glib::WeakRef<gtk::Box>,
    led_dot: glib::WeakRef<gtk::Box>,
    seat_label: glib::WeakRef<gtk::Label>,
    is_compact: bool,
    header_mode: bool,
}

#[derive(Clone)]
pub struct AgentTerminalSession {
    pub role: Role,
    pub pty: Rc<RefCell<Option<PtyTerminal>>>,
    ipc_sock: Rc<RefCell<Option<PathBuf>>>,
    ctx_dir: Rc<RefCell<Option<PathBuf>>>,
    chrome_handles: Rc<RefCell<Vec<AgentChromeHandle>>>,
}

pub type LeaderTerminalSession = AgentTerminalSession;

impl AgentTerminalSession {
    #[must_use]
    pub fn new(role: Role) -> Self {
        Self {
            role,
            pty: Rc::new(RefCell::new(None)),
            ipc_sock: Rc::new(RefCell::new(None)),
            ctx_dir: Rc::new(RefCell::new(None)),
            chrome_handles: Rc::new(RefCell::new(Vec::new())),
        }
    }

    pub fn configure_layer(&self, sock_path: PathBuf, ctx_dir: PathBuf) {
        let _ = fs::create_dir_all(&ctx_dir);
        let rc_path = ctx_dir.join("pf-bashrc");
        let _ = fs::write(&rc_path, pf_bashrc_script());
        *self.ipc_sock.borrow_mut() = Some(sock_path);
        *self.ctx_dir.borrow_mut() = Some(ctx_dir);
    }

    #[must_use]
    pub fn shell_pid(&self) -> Option<i32> {
        self.pty.borrow().as_ref().map(PtyTerminal::child_pid)
    }

    #[must_use]
    pub fn read_screen_text(&self, tail_lines: usize) -> String {
        self.pty
            .borrow()
            .as_ref()
            .map(|p| p.read_screen_text(tail_lines))
            .unwrap_or_default()
    }

    #[must_use]
    pub fn is_tui_active(&self) -> bool {
        self.pty
            .borrow()
            .as_ref()
            .is_some_and(PtyTerminal::is_tui_active)
    }

    #[must_use]
    pub fn has_foreground_child(&self) -> bool {
        self.pty
            .borrow()
            .as_ref()
            .is_some_and(PtyTerminal::has_foreground_child)
    }

    #[must_use]
    pub fn is_alt_screen(&self) -> bool {
        self.pty
            .borrow()
            .as_ref()
            .is_some_and(PtyTerminal::is_alt_screen)
    }

    #[must_use]
    pub fn dimensions(&self) -> (usize, usize) {
        self.pty
            .borrow()
            .as_ref()
            .map_or((64, 18), PtyTerminal::dimensions)
    }

    #[must_use]
    pub fn ms_since_last_output(&self) -> u64 {
        self.pty
            .borrow()
            .as_ref()
            .map_or(u64::MAX, PtyTerminal::ms_since_last_output)
    }

    pub fn register_chrome(
        &self,
        card_box: &gtk::Box,
        led_dot: Option<&gtk::Box>,
        seat_label: &gtk::Label,
        is_compact: bool,
        header_mode: bool,
    ) {
        let mut list = self.chrome_handles.borrow_mut();
        list.retain(|h| h.card_box.upgrade().is_some() && h.seat_label.upgrade().is_some());
        list.push(AgentChromeHandle {
            card_box: card_box.downgrade(),
            led_dot: led_dot.map_or_else(glib::WeakRef::new, glib::object::ObjectExt::downgrade),
            seat_label: seat_label.downgrade(),
            is_compact,
            header_mode,
        });
    }

    pub fn update_chrome(
        &self,
        seat: Option<&Seat>,
        live: Option<&DetectedHarness>,
        turn_state: Option<&TurnStateReport>,
        auto_greet: bool,
    ) {
        let mut list = self.chrome_handles.borrow_mut();
        list.retain(|h| {
            let (Some(frame), Some(lbl)) = (h.card_box.upgrade(), h.seat_label.upgrade()) else {
                return false;
            };
            let state = turn_state.map(|t| t.state);
            set_css_class(&frame, "pw-card-live", live.is_some());
            set_css_class(
                &frame,
                "pw-card-working",
                state == Some(AgentTurnState::Working),
            );
            set_css_class(
                &frame,
                "pw-card-blocked",
                state == Some(AgentTurnState::Blocked),
            );
            set_css_class(
                &frame,
                "pw-card-quota",
                state == Some(AgentTurnState::RateLimited),
            );

            if let Some(led) = h.led_dot.upgrade() {
                let (is_live, is_working, is_blocked, is_quota) = (
                    live.is_some(),
                    state == Some(AgentTurnState::Working),
                    state == Some(AgentTurnState::Blocked),
                    state == Some(AgentTurnState::RateLimited),
                );
                set_css_class(&led, "pw-led-working", is_working);
                set_css_class(&led, "pw-led-blocked", is_blocked);
                set_css_class(&led, "pw-led-quota", is_quota);
                set_css_class(
                    &led,
                    "pw-led-live",
                    is_live && !is_working && !is_blocked && !is_quota,
                );
                set_css_class(
                    &led,
                    "pw-led-idle",
                    !is_live && !is_working && !is_blocked && !is_quota,
                );
            }

            if h.header_mode {
                let (is_live, is_working, is_blocked, is_quota) = (
                    live.is_some(),
                    state == Some(AgentTurnState::Working),
                    state == Some(AgentTurnState::Blocked),
                    state == Some(AgentTurnState::RateLimited),
                );
                set_css_class(&lbl, "pw-sub-working", is_working);
                set_css_class(&lbl, "pw-sub-blocked", is_blocked);
                set_css_class(&lbl, "pw-sub-quota", is_quota);
                set_css_class(
                    &lbl,
                    "pw-sub-live",
                    is_live && !is_working && !is_blocked && !is_quota,
                );
                lbl.set_text(&format_header_seat_pill(seat, live, turn_state));
            } else {
                lbl.set_text(&format_role_badge(
                    self.role,
                    seat,
                    live,
                    turn_state,
                    auto_greet,
                    h.is_compact,
                ));
            }
            true
        });
    }

    pub fn ensure_started(&self) {
        if self.pty.borrow().is_some() {
            return;
        }
        let cwd = std::env::current_dir()
            .ok()
            .map(|p| p.to_string_lossy().into_owned());
        let rcfile_path = self
            .ctx_dir
            .borrow()
            .as_ref()
            .map(|d| d.join("pf-bashrc"))
            .filter(|p| p.exists())
            .map(|p| p.to_string_lossy().into_owned());

        let role_slug = self.role.panel_id().to_string();
        let mut env_vars = vec![
            ("PF_LAYER_ACTIVE".to_string(), "1".to_string()),
            ("PF_ROLE".to_string(), role_slug.clone()),
            ("PF_PANEL_ID".to_string(), role_slug),
        ];
        if let Some(sock) = self.ipc_sock.borrow().as_ref() {
            env_vars.push((
                "PF_IPC_SOCK".to_string(),
                sock.to_string_lossy().into_owned(),
            ));
        }
        if let Some(ctx) = self.ctx_dir.borrow().as_ref() {
            env_vars.push((
                "PF_CONTEXT_DIR".to_string(),
                ctx.to_string_lossy().into_owned(),
            ));
        }
        if let Ok(exe) = std::env::current_exe() {
            env_vars.push(("PF_BIN".to_string(), exe.to_string_lossy().into_owned()));
        }

        let cfg = PtyLaunchConfig {
            cwd,
            rcfile_path,
            env_vars,
        };
        match PtyTerminal::spawn_shell_with_config(64, 18, cfg, || {
            glib::idle_add_once(notify_all_term_views);
        }) {
            Ok(term) => {
                *self.pty.borrow_mut() = Some(term);
            }
            Err(err) => {
                eprintln!("Failed to spawn {} PTY: {err}", self.role.label());
            }
        }
    }

    pub fn restart_shell(&self) {
        *self.pty.borrow_mut() = None;
        self.ensure_started();
        notify_all_term_views();
    }

    pub fn send_command(&self, cmd: &str) {
        self.send_input(cmd, true);
    }

    /// Sends text into the live PTY; delays `\\r` briefly in alt-screen TUIs so submit triggers cleanly.
    pub fn send_input(&self, text: &str, press_enter: bool) {
        self.ensure_started();
        let tui = self.is_tui_active();
        if let Some(pty) = self.pty.borrow().as_ref() {
            if !tui && !text.contains('\n') {
                if press_enter {
                    pty.send_line(text);
                } else {
                    pty.write_bytes(text.as_bytes());
                }
            } else {
                pty.write_paste_payload(text);
                if press_enter {
                    let pty_rc = Rc::clone(&self.pty);
                    glib::timeout_add_local_once(std::time::Duration::from_millis(90), move || {
                        if let Some(p) = pty_rc.borrow().as_ref() {
                            p.write_bytes(b"\r");
                        }
                        notify_all_term_views();
                    });
                }
            }
        }
        notify_all_term_views();
    }

    pub fn send_ctrl_c(&self) {
        if let Some(pty) = self.pty.borrow().as_ref() {
            pty.write_bytes(b"\x03");
        }
    }

    pub fn shutdown(&self) {
        *self.pty.borrow_mut() = None;
    }
}

fn set_css_class(widget: &impl WidgetExt, class: &str, active: bool) {
    if active {
        widget.add_css_class(class);
    } else {
        widget.remove_css_class(class);
    }
}

#[must_use]
pub fn format_header_seat_pill(
    seat: Option<&Seat>,
    live: Option<&DetectedHarness>,
    turn_state: Option<&TurnStateReport>,
) -> String {
    if let Some(det) = live {
        return match turn_state.map(|t| t.state) {
            Some(AgentTurnState::Blocked) => format!("blocked · {}", det.model_badge()),
            Some(AgentTurnState::RateLimited) => format!("quota · {}", det.model_badge()),
            _ => det.model_badge(),
        };
    }
    if let Some(s) = seat
        && s.is_assigned()
    {
        return s
            .model_label
            .as_deref()
            .filter(|m| !m.trim().is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| s.display_name.clone());
    }
    "idle".to_string()
}

#[must_use]
pub fn format_role_badge(
    role: Role,
    seat: Option<&Seat>,
    live: Option<&DetectedHarness>,
    turn_state: Option<&TurnStateReport>,
    auto_greet: bool,
    is_compact: bool,
) -> String {
    let tag = match role {
        Role::Leader => "LEADER",
        Role::MainWorker => "MAIN",
        Role::DeskWorker => "DESK",
    };

    if let Some(det) = live {
        let st = turn_state.map(|t| t.state);
        if is_compact {
            return match st {
                Some(AgentTurnState::Blocked) => format!("! BLOCKED · {}", det.model_badge()),
                Some(AgentTurnState::RateLimited) => format!("! QUOTA · {}", det.model_badge()),
                Some(AgentTurnState::Working) => format!("~ {} · working", det.model_badge()),
                Some(AgentTurnState::ReadyForTurn) => format!("✓ {}", det.model_badge()),
                _ => format!("● {}", det.model_badge()),
            };
        }
        let state_note = match turn_state {
            Some(t)
                if matches!(
                    t.state,
                    AgentTurnState::Blocked | AgentTurnState::RateLimited
                ) =>
            {
                if let Some(reason) = t.reason.as_deref() {
                    format!("{} ({reason})", t.state.label())
                } else {
                    t.state.label().to_string()
                }
            }
            Some(t) => t.state.label().to_string(),
            None => "live".to_string(),
        };
        return format!(
            "PF {tag} · {} ({}) · {state_note}",
            det.display_name,
            det.model_badge(),
        );
    }

    let seat_summary = if let Some(s) = seat
        && s.is_assigned()
    {
        s.model_label
            .as_deref()
            .filter(|m| !m.trim().is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| s.display_name.clone())
    } else if role == Role::Leader {
        "ready".to_string()
    } else {
        "worker ready".to_string()
    };

    if is_compact {
        seat_summary
    } else {
        let greet = if auto_greet { "on" } else { "off" };
        format!("PF {tag} · {seat_summary} · auto-greet:{greet} · type agy/codex/claude")
    }
}

pub fn pf_bashrc_script() -> &'static str {
    r#"# Productivity Workspace (PF) Leader Layer bash hook
if [ -f "$HOME/.bashrc" ]; then
  source "$HOME/.bashrc"
fi
case ":$PATH:" in
  *":$HOME/.local/bin:"*) ;;
  *) export PATH="$HOME/.local/bin:$PATH" ;;
esac
if [ -z "${AGENT_BROWSER_EXECUTABLE_PATH:-}" ] && [ -x /opt/google/chrome/google-chrome ]; then
  export AGENT_BROWSER_EXECUTABLE_PATH="/opt/google/chrome/google-chrome"
fi

# Capture user aliases (e.g. agy flags or claude=cc-agy) before replacing them with functions.
_PF_ALIAS_agy="${BASH_ALIASES[agy]:-}"
_PF_ALIAS_codex="${BASH_ALIASES[codex]:-}"
_PF_ALIAS_claude="${BASH_ALIASES[claude]:-}"
_PF_ALIAS_opencode="${BASH_ALIASES[opencode]:-}"
unalias agy codex claude opencode 2>/dev/null || true

_pf_run_harness() {
  local cli="$1"
  shift
  local alias_val=""
  case "$cli" in
    agy) alias_val="$_PF_ALIAS_agy" ;;
    codex) alias_val="$_PF_ALIAS_codex" ;;
    claude) alias_val="$_PF_ALIAS_claude" ;;
    opencode) alias_val="$_PF_ALIAS_opencode" ;;
  esac

  local target_cmd="$cli"
  local -a alias_prefix=()
  if [ -n "$alias_val" ]; then
    local -a alias_parts=()
    read -ra alias_parts <<< "$alias_val"
    if [ "${#alias_parts[@]}" -gt 0 ]; then
      target_cmd="${alias_parts[0]}"
      if [ "${#alias_parts[@]}" -gt 1 ]; then
        alias_prefix=("${alias_parts[@]:1}")
      fi
    fi
  fi

  local real_bin=""
  real_bin="$(type -P "$target_cmd" 2>/dev/null || true)"
  if [ -z "$real_bin" ]; then
    printf 'pf: %s not found in PATH\n' "$target_cmd" >&2
    return 127
  fi
  if [ -n "${PF_NO_SHIM:-}" ] || [ -z "${PF_BIN:-}" ] || [ ! -x "${PF_BIN}" ]; then
    command "$real_bin" "${alias_prefix[@]}" "$@"
    return $?
  fi
  local lid="launch-$$-$RANDOM"
  local prep_prefix=""
  prep_prefix="$("$PF_BIN" ctl prepare-harness "$cli" "$PWD" "$lid" -- "${alias_prefix[@]}" "$@" 2>/dev/null || true)"
  if [ -n "$prep_prefix" ] && [ -n "${PF_CONTEXT_DIR:-}" ] && [ -f "$PF_CONTEXT_DIR/$prep_prefix.argv" ]; then
    local -a pf_argv=()
    local -a pf_env=()
    local item
    while IFS= read -r -d '' item; do
      pf_argv+=("$item")
    done < "$PF_CONTEXT_DIR/$prep_prefix.argv"
    if [ -f "$PF_CONTEXT_DIR/$prep_prefix.env" ]; then
      while IFS= read -r -d '' item; do
        pf_env+=("$item")
      done < "$PF_CONTEXT_DIR/$prep_prefix.env"
    fi
    rm -f "$PF_CONTEXT_DIR/$prep_prefix.argv" "$PF_CONTEXT_DIR/$prep_prefix.env"
    local rc=0
    if [ "${#pf_env[@]}" -gt 0 ]; then
      env "${pf_env[@]}" "$real_bin" "${pf_argv[@]}"
      rc=$?
    else
      "$real_bin" "${pf_argv[@]}"
      rc=$?
    fi
    "$PF_BIN" ctl harness-ended "$cli" "$rc" >/dev/null 2>&1 || true
    return $rc
  fi
  command "$real_bin" "${alias_prefix[@]}" "$@"
}

agy()      { _pf_run_harness agy "$@"; }
codex()    { _pf_run_harness codex "$@"; }
claude()   { _pf_run_harness claude "$@"; }
opencode() { _pf_run_harness opencode "$@"; }
"#
}

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct TerminalView {
        pub session: RefCell<Option<LeaderTerminalSession>>,
        pub compact_mode: Cell<bool>,
        pub last_grid_size: Cell<(usize, usize)>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for TerminalView {
        const NAME: &'static str = "PwTerminalView";
        type Type = super::TerminalView;
        type ParentType = gtk::Widget;
    }

    impl ObjectImpl for TerminalView {}

    impl WidgetImpl for TerminalView {
        fn snapshot(&self, snapshot: &gtk::Snapshot) {
            let obj = self.obj();
            let width = obj.width() as f64;
            let height = obj.height() as f64;
            if width <= 4.0 || height <= 4.0 {
                return;
            }

            let bg_rgba = gdk::RGBA::new(DEFAULT_BG.r, DEFAULT_BG.g, DEFAULT_BG.b, 0.96);
            snapshot.append_color(
                &bg_rgba,
                &graphene::Rect::new(0.0, 0.0, width as f32, height as f32),
            );

            let Some(session) = self.session.borrow().clone() else {
                return;
            };
            let _ = session.pty.borrow().as_ref().map(|p| p.take_dirty());

            let pad_x = 6.0;
            let pad_y = 4.0;
            let font_pt = if self.compact_mode.get() || width < 340.0 {
                8.2
            } else {
                10.0
            };

            let pango_ctx = obj.pango_context();
            let mut desc = pango::FontDescription::from_string("JetBrainsMono Nerd Font");
            desc.set_size((font_pt * f64::from(pango::SCALE)) as i32);

            let layout = pango::Layout::new(&pango_ctx);
            layout.set_font_description(Some(&desc));
            layout.set_text("M");
            let (_, log_rect) = layout.pixel_extents();
            let cell_w = (log_rect.width() as f64).max(6.0);
            let cell_h = (log_rect.height() as f64).max(11.0);

            let cols = (((width - pad_x * 2.0) / cell_w).floor() as usize).max(16);
            let rows = (((height - pad_y * 2.0) / cell_h).floor() as usize).max(4);

            if self.last_grid_size.get() != (cols, rows) {
                self.last_grid_size.set((cols, rows));
                let sess_c = session.clone();
                glib::idle_add_local_once(move || {
                    if let Some(pty) = sess_c.pty.borrow().as_ref() {
                        pty.resize(cols, rows);
                    }
                });
            }

            let pty_guard = session.pty.borrow();
            let Some(pty) = pty_guard.as_ref() else {
                return;
            };
            let Ok(grid) = pty.grid.lock() else {
                return;
            };

            let draw_rows = rows.min(grid.rows);
            let draw_cols = cols.min(grid.cols);

            for r in 0..draw_rows {
                let row_cells = grid.visible_row(r);
                let y = pad_y + (r as f64) * cell_h;

                // Draw background cells first
                for (c, cell) in row_cells.iter().take(draw_cols).enumerate() {
                    let bg_opt = if cell.style.inverse {
                        Some(cell.style.fg)
                    } else {
                        cell.style.bg
                    };
                    if let Some(bg) = bg_opt {
                        let x = pad_x + (c as f64) * cell_w;
                        snapshot.append_color(
                            &rgb_to_rgba(bg, 1.0),
                            &graphene::Rect::new(x as f32, y as f32, cell_w as f32, cell_h as f32),
                        );
                    }
                }

                // Coalesce contiguous text runs with matching foreground & bold style
                let mut c = 0;
                while c < draw_cols {
                    let first = row_cells[c];
                    if first.ch == ' ' && !first.style.inverse {
                        c += 1;
                        continue;
                    }
                    let fg = resolved_fg(first);
                    let bold = first.style.bold;
                    let start_c = c;
                    let mut text = String::new();
                    while c < draw_cols {
                        let cell = row_cells[c];
                        let cfg = resolved_fg(cell);
                        if cfg != fg || cell.style.bold != bold {
                            break;
                        }
                        if cell.ch == ' ' && !cell.style.inverse {
                            // Allow single space inside run if followed by matching char
                            let next_matches = row_cells.get(c + 1).is_some_and(|n| {
                                n.ch != ' ' && resolved_fg(*n) == fg && n.style.bold == bold
                            });
                            if !next_matches {
                                break;
                            }
                        }
                        text.push(cell.ch);
                        c += 1;
                    }
                    if !text.is_empty() {
                        let mut run_desc = desc.clone();
                        if bold {
                            run_desc.set_weight(pango::Weight::Bold);
                        }
                        layout.set_font_description(Some(&run_desc));
                        layout.set_text(&text);

                        let x = pad_x + (start_c as f64) * cell_w;
                        snapshot.save();
                        snapshot.translate(&graphene::Point::new(x as f32, y as f32));
                        snapshot.append_layout(&layout, &rgb_to_rgba(fg, 1.0));
                        snapshot.restore();
                    }
                }
            }

            // Cursor rendering (hidden while scrolled back)
            if grid.cursor_visible && grid.scroll_offset == 0 {
                let cr = grid.cursor_row.min(draw_rows.saturating_sub(1));
                let cc = grid.cursor_col.min(draw_cols.saturating_sub(1));
                let cx = (pad_x + (cc as f64) * cell_w) as f32;
                let cy = (pad_y + (cr as f64) * cell_h) as f32;
                let cw = cell_w as f32;
                let ch = cell_h as f32;
                if obj.has_focus() {
                    let cur_rgba = gdk::RGBA::new(0.949, 0.514, 0.420, 0.72);
                    snapshot.append_color(&cur_rgba, &graphene::Rect::new(cx, cy, cw, ch));
                } else {
                    let cur_rgba = gdk::RGBA::new(0.686, 0.396, 0.337, 0.80);
                    snapshot
                        .append_color(&cur_rgba, &graphene::Rect::new(cx, cy + ch - 2.0, cw, 2.0));
                }
            }
        }
    }
}

glib::wrapper! {
    pub struct TerminalView(ObjectSubclass<imp::TerminalView>)
        @extends gtk::Widget,
        @implements gtk::Accessible, gtk::Buildable, gtk::ConstraintTarget;
}

impl TerminalView {
    #[must_use]
    pub fn new(session: &LeaderTerminalSession, compact_mode: bool) -> Self {
        session.ensure_started();
        let obj: Self = glib::Object::new();
        *obj.imp().session.borrow_mut() = Some(session.clone());
        obj.imp().compact_mode.set(compact_mode);
        obj.set_focusable(true);
        obj.set_can_focus(true);
        obj.set_hexpand(true);
        obj.set_vexpand(true);
        obj.update_property(&[gtk::accessible::Property::Label("Leader live terminal")]);

        TERM_VIEWS.with(|list| {
            list.borrow_mut().push(obj.downgrade());
        });

        // Click to focus terminal directly
        let obj_click = obj.clone();
        let click = gtk::GestureClick::new();
        click.set_button(1);
        click.connect_pressed(move |_, _, _, _| {
            obj_click.grab_focus();
            obj_click.queue_draw();
        });
        obj.add_controller(click);

        // Scrollback wheel
        let sess_scroll = session.clone();
        let obj_scroll = obj.clone();
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        scroll.connect_scroll(move |_, _, dy| {
            if let Some(pty) = sess_scroll.pty.borrow().as_ref() {
                let lines = if dy < 0.0 { 3 } else { -3 };
                pty.scroll_view(lines);
                obj_scroll.queue_draw();
            }
            glib::Propagation::Stop
        });
        obj.add_controller(scroll);

        // Keyboard input -> PTY master stdin
        let sess_key = session.clone();
        let obj_key = obj.clone();
        let key_ctrl = gtk::EventControllerKey::new();
        key_ctrl.connect_key_pressed(move |_, key, _, mods| {
            // Leave Ctrl+1..8 for workspace slot switching
            if mods.contains(gdk::ModifierType::CONTROL_MASK)
                && matches!(
                    key,
                    gdk::Key::_1
                        | gdk::Key::_2
                        | gdk::Key::_3
                        | gdk::Key::_4
                        | gdk::Key::_5
                        | gdk::Key::_6
                        | gdk::Key::_7
                        | gdk::Key::_8
                )
            {
                return glib::Propagation::Proceed;
            }

            // Ctrl+Shift+V or Shift+Insert pastes clipboard text into PTY
            let paste_combo = (mods.contains(gdk::ModifierType::CONTROL_MASK)
                && mods.contains(gdk::ModifierType::SHIFT_MASK)
                && (key == gdk::Key::V || key == gdk::Key::v))
                || (mods.contains(gdk::ModifierType::SHIFT_MASK) && key == gdk::Key::Insert);
            if paste_combo {
                let sess_p = sess_key.clone();
                obj_key
                    .clipboard()
                    .read_text_async(gio::Cancellable::NONE, move |res| {
                        if let Ok(Some(txt)) = res
                            && let Some(pty) = sess_p.pty.borrow().as_ref()
                        {
                            let bp = pty.grid.lock().map(|g| g.bracketed_paste).unwrap_or(false);
                            if bp {
                                pty.write_bytes(b"\x1b[200~");
                                pty.write_bytes(txt.as_bytes());
                                pty.write_bytes(b"\x1b[201~");
                            } else {
                                pty.write_bytes(txt.as_bytes());
                            }
                        }
                    });
                return glib::Propagation::Stop;
            }

            let app_cursor = sess_key
                .pty
                .borrow()
                .as_ref()
                .and_then(|p| p.grid.lock().ok().map(|g| g.app_cursor_keys))
                .unwrap_or(false);

            if let Some(bytes) = encode_key_event(key, mods, app_cursor) {
                if let Some(pty) = sess_key.pty.borrow().as_ref() {
                    pty.write_bytes(&bytes);
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        obj.add_controller(key_ctrl);

        obj
    }
}

fn resolved_fg(cell: TermCell) -> Rgb {
    let base = if cell.style.inverse {
        cell.style.bg.unwrap_or(DEFAULT_BG)
    } else {
        cell.style.fg
    };
    if cell.style.dim {
        Rgb {
            r: base.r * 0.62,
            g: base.g * 0.62,
            b: base.b * 0.62,
        }
    } else {
        base
    }
}

fn rgb_to_rgba(c: Rgb, alpha: f32) -> gdk::RGBA {
    gdk::RGBA::new(c.r, c.g, c.b, alpha)
}

#[must_use]
fn encode_key_event(key: gdk::Key, mods: gdk::ModifierType, app_cursor: bool) -> Option<Vec<u8>> {
    let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
    let alt = mods.contains(gdk::ModifierType::ALT_MASK);

    let seq: Vec<u8> = match key {
        gdk::Key::Return | gdk::Key::KP_Enter => b"\r".to_vec(),
        gdk::Key::BackSpace => b"\x7f".to_vec(),
        gdk::Key::Tab => b"\t".to_vec(),
        gdk::Key::ISO_Left_Tab => b"\x1b[Z".to_vec(),
        gdk::Key::Escape => b"\x1b".to_vec(),
        gdk::Key::Up => {
            if app_cursor {
                b"\x1bOA".to_vec()
            } else {
                b"\x1b[A".to_vec()
            }
        }
        gdk::Key::Down => {
            if app_cursor {
                b"\x1bOB".to_vec()
            } else {
                b"\x1b[B".to_vec()
            }
        }
        gdk::Key::Right => {
            if app_cursor {
                b"\x1bOC".to_vec()
            } else {
                b"\x1b[C".to_vec()
            }
        }
        gdk::Key::Left => {
            if app_cursor {
                b"\x1bOD".to_vec()
            } else {
                b"\x1b[D".to_vec()
            }
        }
        gdk::Key::Home => b"\x1b[H".to_vec(),
        gdk::Key::End => b"\x1b[F".to_vec(),
        gdk::Key::Delete => b"\x1b[3~".to_vec(),
        gdk::Key::Page_Up => b"\x1b[5~".to_vec(),
        gdk::Key::Page_Down => b"\x1b[6~".to_vec(),
        _ => {
            let ch = key.to_unicode()?;
            if ctrl {
                let lower = ch.to_ascii_lowercase();
                if lower.is_ascii_lowercase() {
                    let ctrl_byte = (lower as u8) - b'a' + 1;
                    vec![ctrl_byte]
                } else {
                    match lower {
                        ' ' | '@' => vec![0x00],
                        '[' => vec![0x1b],
                        '\\' => vec![0x1c],
                        ']' => vec![0x1d],
                        '^' => vec![0x1e],
                        '_' => vec![0x1f],
                        _ => return None,
                    }
                }
            } else {
                let mut buf = [0u8; 4];
                ch.encode_utf8(&mut buf).as_bytes().to_vec()
            }
        }
    };

    if alt && !seq.is_empty() && seq[0] != 0x1b {
        let mut out = Vec::with_capacity(seq.len() + 1);
        out.push(0x1b);
        out.extend_from_slice(&seq);
        Some(out)
    } else {
        Some(seq)
    }
}
