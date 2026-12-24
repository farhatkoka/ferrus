//! Pure-Rust, compositor-agnostic `App stage` engine.
//!
//! Manages pinned favorite apps, running embedded Wayland tabs, app launch isolation
//! (so single-instance browsers/editors open INSIDE the card instead of hijacking host windows),
//! and lifecycle of the embedded `EmbeddedWaylandServer`. Works on every Linux desktop/distro.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use crate::bridge_maker::{InstalledApp, split_desktop_exec_tokens};
use crate::wayland_embed::{ComposedFrame, EmbedCommand, EmbeddedWaylandServer};

pub const LAUNCH_DETECT_TIMEOUT: Duration = Duration::from_secs(20);
pub const MAX_DEFAULT_FAVORITES: usize = 7;

/// Result of attaching an embedded Wayland toplevel to `AppStageState`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttachOutcome {
    Attached {
        tab_id: u64,
        owner: TabOwner,
    },
    Dismissed {
        toplevel_id: u64,
        reason: &'static str,
    },
}

/// Returns true for Chromium's unactionable self-update nag dialogs on packaged Linux distros.
#[must_use]
pub fn is_chrome_update_nag(title: &str) -> bool {
    let low = title.trim().to_ascii_lowercase();
    low.contains("can't update chrome")
        || low.contains("cannot update chrome")
        || low == "can't update"
        || low.starts_with("can't update ")
        || low == "update chrome"
        || low.contains("reinstall chrome")
}

/// Identifies which card owns a Wayland embedded tab on the shared compositor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TabOwner {
    AppStage,
    LeaderBoss { tab_id: String },
}

/// A single app tab running inside the `App stage` card or a `Leader` card `Boss` tab.
#[derive(Clone)]
pub struct EmbeddedAppTab {
    pub tab_id: u64,
    pub toplevel_id: Option<u64>,
    pub owner: TabOwner,
    pub desktop_id: String,
    pub label: String,
    pub icon: String,
    pub title: String,
    pub app_id: String,
    pub pid: Option<u32>,
    pub started_at: Instant,
    pub last_frame: Option<ComposedFrame>,
    pub exited_early: bool,
}

impl std::fmt::Debug for EmbeddedAppTab {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EmbeddedAppTab")
            .field("tab_id", &self.tab_id)
            .field("toplevel_id", &self.toplevel_id)
            .field("label", &self.label)
            .field("title", &self.title)
            .field("pid", &self.pid)
            .finish()
    }
}

impl EmbeddedAppTab {
    /// Returns true for terminal emulators that should always render at 1:1 native card pixels.
    #[must_use]
    pub fn is_terminal_app(&self) -> bool {
        let s = format!("{} {} {}", self.desktop_id, self.label, self.app_id).to_ascii_lowercase();
        [
            "alacritty",
            "kitty",
            "foot",
            "ghostty",
            "wezterm",
            "konsole",
            "gnome-terminal",
        ]
        .iter()
        .any(|k| s.contains(k))
    }

    /// Computes the logical Wayland surface size requested for a card viewport `(view_w, view_h)`.
    /// Browsers and desktop GUI apps receive a scaled-up aspect-matched virtual size in compact
    /// cards so their tab bars, URL bars, and toolbars stay fully visible instead of clipping;
    /// Focus view and terminals render at exact 1:1 native pixels.
    #[must_use]
    pub fn configure_size_for_viewport(&self, view_w: i32, view_h: i32) -> (i32, i32) {
        let vw = view_w.max(160);
        let vh = view_h.max(100);
        if self.is_terminal_app() {
            return (vw, vh);
        }
        let scale = (960.0 / f64::from(vw)).max(520.0 / f64::from(vh)).max(1.0);
        (
            (f64::from(vw) * scale).round() as i32,
            (f64::from(vh) * scale).round() as i32,
        )
    }

    #[must_use]
    pub fn short_label(&self) -> String {
        let base = if !self.label.trim().is_empty() {
            self.label.trim()
        } else if !self.title.trim().is_empty() {
            self.title.trim()
        } else if !self.app_id.trim().is_empty() {
            self.app_id.rsplit('.').next().unwrap_or(&self.app_id)
        } else {
            "App"
        };
        base.chars().take(16).collect()
    }

    #[must_use]
    pub fn display_title(&self) -> String {
        if !self.title.trim().is_empty() {
            self.title.trim().to_string()
        } else if !self.label.trim().is_empty() {
            self.label.trim().to_string()
        } else {
            "Embedded app".to_string()
        }
    }

    #[must_use]
    pub fn is_ready(&self) -> bool {
        self.toplevel_id.is_some()
    }
}

/// Pure launch specification returned by `build_embedded_launch_spec`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmbeddedLaunchSpec {
    pub program: String,
    pub args: Vec<String>,
    pub env_set: Vec<(String, String)>,
    pub env_remove: Vec<String>,
}

/// State owned by `AppState` for the embedded Wayland `App stage`.
pub struct AppStageState {
    pub server: Option<EmbeddedWaylandServer>,
    pub server_error: Option<String>,
    pub tabs: Vec<EmbeddedAppTab>,
    pub children: Vec<(u64, Child)>, // (tab_id, child process handle)
    pub active_tab_id: Option<u64>,
    pub show_home: bool,
    pub show_picker: bool,
    pub search_query: String,
    pub status_message: Option<String>,
    pub cached_apps: Option<Vec<InstalledApp>>,
    pub next_tab_id: u64,
    pub last_viewport_size: (i32, i32),
    pub last_sent_size: Option<(u64, i32, i32)>,
    pub last_boss_viewport_size: (i32, i32),
    pub last_boss_sent_size: Option<(u64, i32, i32)>,
    pub last_event_watch: Option<bool>,
}

impl std::fmt::Debug for AppStageState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppStageState")
            .field("server_running", &self.server.is_some())
            .field("tabs", &self.tabs.len())
            .field("active_tab_id", &self.active_tab_id)
            .field("show_home", &self.show_home)
            .field("show_picker", &self.show_picker)
            .finish()
    }
}

impl Default for AppStageState {
    fn default() -> Self {
        Self {
            server: None,
            server_error: None,
            tabs: Vec::new(),
            children: Vec::new(),
            active_tab_id: None,
            show_home: true,
            show_picker: false,
            search_query: String::new(),
            status_message: None,
            cached_apps: None,
            next_tab_id: 1,
            last_viewport_size: (520, 340),
            last_sent_size: None,
            last_boss_viewport_size: (455, 340),
            last_boss_sent_size: None,
            last_event_watch: None,
        }
    }
}

impl AppStageState {
    #[must_use]
    pub fn stage_tabs(&self) -> Vec<EmbeddedAppTab> {
        self.tabs
            .iter()
            .filter(|t| t.owner == TabOwner::AppStage)
            .cloned()
            .collect()
    }

    #[must_use]
    pub fn boss_tab(&self, leader_tab_id: &str) -> Option<&EmbeddedAppTab> {
        // Return the newest window for this Boss tab so OAuth popups show cleanly on top
        // and automatically reveal the main Boss window again when closed.
        self.tabs.iter().rev().find(
            |t| matches!(&t.owner, TabOwner::LeaderBoss { tab_id } if tab_id == leader_tab_id),
        )
    }

    #[must_use]
    pub fn boss_tab_count(&self) -> usize {
        self.tabs
            .iter()
            .filter(|t| matches!(t.owner, TabOwner::LeaderBoss { .. }))
            .count()
    }

    #[must_use]
    pub fn active_tab(&self) -> Option<&EmbeddedAppTab> {
        let id = self.active_tab_id?;
        self.tabs
            .iter()
            .find(|t| t.tab_id == id && t.owner == TabOwner::AppStage)
    }

    pub fn active_tab_mut(&mut self) -> Option<&mut EmbeddedAppTab> {
        let id = self.active_tab_id?;
        self.tabs
            .iter_mut()
            .find(|t| t.tab_id == id && t.owner == TabOwner::AppStage)
    }

    #[must_use]
    pub fn tab_by_toplevel(&self, toplevel_id: u64) -> Option<&EmbeddedAppTab> {
        self.tabs
            .iter()
            .find(|t| t.toplevel_id == Some(toplevel_id))
    }

    pub fn tab_by_toplevel_mut(&mut self, toplevel_id: u64) -> Option<&mut EmbeddedAppTab> {
        self.tabs
            .iter_mut()
            .find(|t| t.toplevel_id == Some(toplevel_id))
    }

    #[must_use]
    pub fn has_running_tab_for_desktop(&self, desktop_id: &str) -> bool {
        !desktop_id.is_empty()
            && self
                .tabs
                .iter()
                .any(|t| t.owner == TabOwner::AppStage && t.desktop_id == desktop_id)
    }

    #[must_use]
    pub fn tab_id_for_desktop(&self, desktop_id: &str) -> Option<u64> {
        if desktop_id.is_empty() {
            return None;
        }
        self.tabs
            .iter()
            .find(|t| t.owner == TabOwner::AppStage && t.desktop_id == desktop_id)
            .map(|t| t.tab_id)
    }

    #[must_use]
    pub fn has_pending_launches(&self) -> bool {
        self.tabs.iter().any(|t| t.toplevel_id.is_none())
    }

    #[must_use]
    pub fn has_tabs(&self) -> bool {
        self.tabs.iter().any(|t| t.owner == TabOwner::AppStage)
    }

    #[must_use]
    pub fn installed_apps(&mut self) -> &[InstalledApp] {
        if self.cached_apps.is_none() {
            let mut apps = crate::bridge_maker::scan_installed_desktop_apps();
            apps.sort_by(|a, b| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            });
            self.cached_apps = Some(apps);
        }
        self.cached_apps.as_deref().unwrap_or(&[])
    }

    pub fn alloc_tab_id(&mut self) -> u64 {
        let id = self.next_tab_id;
        self.next_tab_id = self.next_tab_id.saturating_add(1);
        id
    }

    pub fn ensure_server(
        &mut self,
        dmabuf_formats: Vec<(u32, u64)>,
    ) -> Result<&EmbeddedWaylandServer, String> {
        if self.server.is_none() {
            match EmbeddedWaylandServer::start(dmabuf_formats) {
                Ok(srv) => {
                    self.server = Some(srv);
                    self.server_error = None;
                }
                Err(err) => {
                    self.server_error = Some(err.clone());
                    return Err(err);
                }
            }
        }
        Ok(self.server.as_ref().expect("server initialized"))
    }

    pub fn attach_toplevel(
        &mut self,
        toplevel_id: u64,
        client_pid: Option<u32>,
        title: String,
        app_id: String,
    ) -> AttachOutcome {
        // Never allow Chrome's self-update nag bubble to hijack App stage or Leader Boss.
        if is_chrome_update_nag(&title) {
            return AttachOutcome::Dismissed {
                toplevel_id,
                reason: "chrome-update-nag",
            };
        }

        // First match by exact spawned PID against an unattached pending tab.
        if let Some(pid) = client_pid
            && let Some(tab) = self
                .tabs
                .iter_mut()
                .find(|t| t.toplevel_id.is_none() && t.pid == Some(pid))
        {
            tab.toplevel_id = Some(toplevel_id);
            if !title.trim().is_empty() {
                tab.title = title;
            }
            if !app_id.trim().is_empty() {
                tab.app_id = app_id;
            }
            let tid = tab.tab_id;
            let owner = tab.owner.clone();
            if owner == TabOwner::AppStage {
                self.active_tab_id = Some(tid);
                self.show_home = false;
                self.show_picker = false;
                self.status_message = None;
            }
            return AttachOutcome::Attached { tab_id: tid, owner };
        }

        // Next match any oldest pending tab (handles Chromium single-instance handoff).
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.toplevel_id.is_none()) {
            tab.toplevel_id = Some(toplevel_id);
            if client_pid.is_some() {
                tab.pid = client_pid;
            }
            if !title.trim().is_empty() {
                tab.title = title;
            }
            if !app_id.trim().is_empty() {
                tab.app_id = app_id;
            }
            let tid = tab.tab_id;
            let owner = tab.owner.clone();
            if owner == TabOwner::AppStage {
                self.active_tab_id = Some(tid);
                self.show_home = false;
                self.show_picker = false;
                self.status_message = None;
            }
            return AttachOutcome::Attached { tab_id: tid, owner };
        }

        // Keep secondary windows spawned by a Boss Chrome (e.g. Google OAuth popups) inside
        // that Boss tab instead of leaking into App stage.
        if let Some(pid) = client_pid
            && let Some(parent_boss_owner) = self
                .tabs
                .iter()
                .find(|t| t.pid == Some(pid) && matches!(t.owner, TabOwner::LeaderBoss { .. }))
                .map(|t| t.owner.clone())
        {
            let tab_id = self.alloc_tab_id();
            let label = if !title.trim().is_empty() {
                title.clone()
            } else {
                "Sign in".to_string()
            };
            self.tabs.push(EmbeddedAppTab {
                tab_id,
                toplevel_id: Some(toplevel_id),
                owner: parent_boss_owner.clone(),
                desktop_id: "boss-popup".to_string(),
                label,
                icon: String::new(),
                title,
                app_id,
                pid: client_pid,
                started_at: Instant::now(),
                last_frame: None,
                exited_early: false,
            });
            return AttachOutcome::Attached {
                tab_id,
                owner: parent_boss_owner,
            };
        }

        // Otherwise create a new tab inside App stage (e.g. app opened a secondary window).
        let tab_id = self.alloc_tab_id();
        let label = if !title.trim().is_empty() {
            title.clone()
        } else if !app_id.trim().is_empty() {
            app_id.rsplit('.').next().unwrap_or(&app_id).to_string()
        } else {
            "App".to_string()
        };
        self.tabs.push(EmbeddedAppTab {
            tab_id,
            toplevel_id: Some(toplevel_id),
            owner: TabOwner::AppStage,
            desktop_id: String::new(),
            label,
            icon: String::new(),
            title,
            app_id,
            pid: client_pid,
            started_at: Instant::now(),
            last_frame: None,
            exited_early: false,
        });
        self.active_tab_id = Some(tab_id);
        self.show_home = false;
        self.show_picker = false;
        AttachOutcome::Attached {
            tab_id,
            owner: TabOwner::AppStage,
        }
    }

    pub fn remove_boss_tab(&mut self, leader_tab_id: &str) -> Vec<EmbeddedAppTab> {
        let matching_ids: Vec<u64> = self
            .tabs
            .iter()
            .filter(
                |t| matches!(&t.owner, TabOwner::LeaderBoss { tab_id } if tab_id == leader_tab_id),
            )
            .map(|t| t.tab_id)
            .collect();
        let mut removed = Vec::new();
        for tid in matching_ids {
            if let Some(tab) = self.remove_tab(tid) {
                removed.push(tab);
            }
        }
        removed
    }

    pub fn remove_tab(&mut self, tab_id: u64) -> Option<EmbeddedAppTab> {
        let idx = self.tabs.iter().position(|t| t.tab_id == tab_id)?;
        let removed = self.tabs.remove(idx);
        if let Some(tl_id) = removed.toplevel_id
            && let Some(srv) = &self.server
        {
            srv.send(EmbedCommand::CloseToplevel { toplevel_id: tl_id });
        }
        if let Some(pos) = self.children.iter().position(|(id, _)| *id == tab_id) {
            let (_, mut child) = self.children.remove(pos);
            graceful_stop_child(&mut child, Duration::from_millis(800));
        }
        if self.active_tab_id == Some(tab_id) {
            self.active_tab_id = self
                .tabs
                .iter()
                .rev()
                .find(|t| t.owner == TabOwner::AppStage)
                .map(|t| t.tab_id);
            self.last_sent_size = None;
            if self.active_tab_id.is_none() {
                self.show_home = true;
            }
        }
        Some(removed)
    }

    pub fn remove_by_toplevel(&mut self, toplevel_id: u64) -> Option<TabOwner> {
        let (tab_id, owner) = self
            .tabs
            .iter()
            .find(|t| t.toplevel_id == Some(toplevel_id))
            .map(|t| (t.tab_id, t.owner.clone()))?;
        self.tabs.retain(|t| t.tab_id != tab_id);
        if let Some(pos) = self.children.iter().position(|(id, _)| *id == tab_id) {
            let (_, mut child) = self.children.remove(pos);
            let _ = child.try_wait();
        }
        if self.active_tab_id == Some(tab_id) {
            self.active_tab_id = self
                .tabs
                .iter()
                .rev()
                .find(|t| t.owner == TabOwner::AppStage)
                .map(|t| t.tab_id);
            self.last_sent_size = None;
            if self.active_tab_id.is_none() {
                self.show_home = true;
            }
        }
        Some(owner)
    }

    /// Reaps any exited child processes so pending launches report a real failure instead of spinning.
    pub fn reap_children(&mut self) -> bool {
        let mut changed = false;
        let mut exited_ids = Vec::new();
        for (tab_id, child) in &mut self.children {
            if let Ok(Some(_status)) = child.try_wait() {
                exited_ids.push(*tab_id);
            }
        }
        for tid in exited_ids {
            self.children.retain(|(id, _)| *id != tid);
            if let Some(tab) = self.tabs.iter_mut().find(|t| t.tab_id == tid)
                && tab.toplevel_id.is_none()
            {
                let lbl = tab.label.clone();
                // Allow a short grace window for wrapper scripts that fork and exit 0.
                if tab.started_at.elapsed() >= Duration::from_secs(2) {
                    tab.exited_early = true;
                    self.status_message =
                        Some(format!("{lbl} exited before opening a Wayland window."));
                    self.tabs.retain(|t| t.tab_id != tid);
                    if self.active_tab_id == Some(tid) {
                        self.active_tab_id = self.tabs.last().map(|t| t.tab_id);
                        self.show_home = true;
                    }
                    changed = true;
                }
            }
        }
        // Expire stale pending tabs past LAUNCH_DETECT_TIMEOUT.
        let timed_out: Vec<(u64, String)> = self
            .tabs
            .iter()
            .filter(|t| t.toplevel_id.is_none() && t.started_at.elapsed() >= LAUNCH_DETECT_TIMEOUT)
            .map(|t| (t.tab_id, t.label.clone()))
            .collect();
        for (tid, lbl) in timed_out {
            self.tabs.retain(|t| t.tab_id != tid);
            self.status_message = Some(format!("{lbl} did not open a native Wayland window."));
            if self.active_tab_id == Some(tid) {
                self.active_tab_id = self.tabs.last().map(|t| t.tab_id);
                self.show_home = true;
            }
            changed = true;
        }
        changed
    }

    pub fn shutdown_all(&mut self) {
        if let Some(srv) = &self.server {
            for tab in &self.tabs {
                if let Some(tl_id) = tab.toplevel_id {
                    srv.send(EmbedCommand::CloseToplevel { toplevel_id: tl_id });
                }
            }
        }
        self.tabs.clear();
        self.active_tab_id = None;
        for (_, mut child) in std::mem::take(&mut self.children) {
            graceful_stop_child(&mut child, Duration::from_millis(900));
        }
        // Drop server last so thread joins cleanly after children stop.
        self.server.take();
    }
}

#[must_use]
pub fn build_launch_command_argv(exec_or_cmd: &str) -> Vec<String> {
    split_desktop_exec_tokens(exec_or_cmd)
        .into_iter()
        .filter(|tok| !(tok.starts_with('%') && tok.len() == 2))
        .collect()
}

/// Resolves the user's favorite `desktop_id` list against installed apps, seeding smart
/// defaults on first run when `saved_ids` is empty.
#[must_use]
pub fn resolve_favorite_apps(apps: &[InstalledApp], saved_ids: &[String]) -> Vec<InstalledApp> {
    if !saved_ids.is_empty() {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        for id in saved_ids {
            if let Some(app) = apps
                .iter()
                .find(|a| a.desktop_id == *id && seen.insert(a.desktop_id.clone()))
            {
                out.push(app.clone());
            }
        }
        if !out.is_empty() {
            return out;
        }
    }
    default_favorite_apps(apps)
}

#[must_use]
pub fn default_favorite_apps(apps: &[InstalledApp]) -> Vec<InstalledApp> {
    let keywords = [
        "google-chrome",
        "chrome",
        "firefox",
        "blender",
        "antigravity-ide",
        "antigravity",
        "codex",
        "obsidian",
        "alacritty",
        "kitty",
        "nautilus",
        "files",
        "thunar",
        "gimp",
        "vlc",
    ];
    let mut picked = Vec::new();
    let mut seen = HashSet::new();
    for kw in keywords {
        if picked.len() >= MAX_DEFAULT_FAVORITES {
            break;
        }
        if let Some(app) = apps.iter().find(|a| {
            let id_l = a.desktop_id.to_ascii_lowercase();
            let slug_l = a.slug.to_ascii_lowercase();
            let name_l = a.name.to_ascii_lowercase();
            !seen.contains(&a.desktop_id)
                && !name_l.contains("url handler")
                && !name_l.contains("url launcher")
                && (id_l.contains(kw) || slug_l.contains(kw) || name_l.contains(kw))
        }) {
            seen.insert(app.desktop_id.clone());
            picked.push(app.clone());
        }
    }
    picked
}

/// Builds a Wayland-isolated launch command so apps connect to our embedded compositor socket
/// and never hijack an existing host browser/editor window.
#[must_use]
pub fn build_embedded_launch_spec(
    exec_or_cmd: &str,
    hint_slug: &str,
    socket_name: &str,
    state_root: &Path,
) -> Option<EmbeddedLaunchSpec> {
    let argv = build_launch_command_argv(exec_or_cmd);
    let (program, rest) = argv.split_first()?;
    let mut args: Vec<String> = rest.to_vec();

    let prog_l = Path::new(program)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(program)
        .to_ascii_lowercase();
    let hint_l = hint_slug.to_ascii_lowercase();
    let profiles_root = state_root.join("stage-profiles");

    let is_chromium = prog_l.contains("chrome")
        || prog_l.contains("chromium")
        || prog_l.contains("brave")
        || prog_l.contains("vivaldi")
        || hint_l.contains("chrome")
        || hint_l.contains("chromium");
    let is_firefox = prog_l.contains("firefox")
        || prog_l.contains("zen")
        || prog_l.contains("librewolf")
        || hint_l.contains("firefox");
    let is_electron = prog_l.contains("obsidian")
        || prog_l.contains("antigravity")
        || prog_l.contains("codex")
        || prog_l == "code"
        || hint_l.contains("obsidian")
        || hint_l.contains("antigravity")
        || hint_l.contains("codex");

    let mut launch_program = program.clone();
    if is_chromium {
        // App Stage Chrome is strictly isolated in `stage-profiles/chrome` and bypasses distro
        // wrapper scripts (which source `~/.config/chrome-flags.conf` and can inject host flags
        // like `--remote-debugging-port=9222`) so browsing and Google Sign-In stay unflagged.
        if let Some(direct) = direct_chromium_binary_for(&prog_l) {
            launch_program = direct;
        }
        let profile_dir = profiles_root.join("chrome");
        args.retain(|a| {
            !a.starts_with("--remote-debugging-") && !a.starts_with("--remote-allow-origins")
        });
        if !args.iter().any(|a| a.starts_with("--ozone-platform")) {
            args.push("--ozone-platform=wayland".to_string());
        }
        if !args.iter().any(|a| a.starts_with("--user-data-dir")) {
            args.push(format!("--user-data-dir={}", profile_dir.display()));
        }
        if !args.iter().any(|a| a == "--new-window") {
            args.push("--new-window".to_string());
        }
        args.push("--no-first-run".to_string());
        args.push("--no-default-browser-check".to_string());
        args.push("--disable-component-update".to_string());
        args.push("--check-for-update-interval=31536000".to_string());
        args.push("--hide-crash-restore-bubble".to_string());
        args.push("--disable-session-crashed-bubble".to_string());
    } else if is_firefox {
        let profile_dir = profiles_root.join("firefox");
        if !args.iter().any(|a| a == "-no-remote") {
            args.push("-no-remote".to_string());
        }
        if !args.iter().any(|a| a == "-new-instance") {
            args.push("-new-instance".to_string());
        }
        if !args.iter().any(|a| a == "-profile" || a == "--profile") {
            args.push("-profile".to_string());
            args.push(profile_dir.display().to_string());
        }
    } else if is_electron {
        if !args.iter().any(|a| a.starts_with("--ozone-platform")) {
            args.push("--ozone-platform=wayland".to_string());
        }
        if !args.iter().any(|a| a == "--new-window") {
            args.push("--new-window".to_string());
        }
        if (prog_l.contains("antigravity") || prog_l == "code")
            && !args.iter().any(|a| a.starts_with("--user-data-dir"))
        {
            args.push(format!(
                "--user-data-dir={}",
                profiles_root.join("antigravity").display()
            ));
        }
    }

    let env_set = vec![
        ("WAYLAND_DISPLAY".to_string(), socket_name.to_string()),
        ("XDG_SESSION_TYPE".to_string(), "wayland".to_string()),
        ("GDK_BACKEND".to_string(), "wayland".to_string()),
        ("QT_QPA_PLATFORM".to_string(), "wayland".to_string()),
        ("MOZ_ENABLE_WAYLAND".to_string(), "1".to_string()),
        (
            "ELECTRON_OZONE_PLATFORM_HINT".to_string(),
            "wayland".to_string(),
        ),
        ("SDL_VIDEODRIVER".to_string(), "wayland".to_string()),
        ("NIXOS_OZONE_WL".to_string(), "1".to_string()),
        ("_JAVA_AWT_WM_NONREPARENTING".to_string(), "1".to_string()),
    ];
    let env_remove = vec!["DISPLAY".to_string()];

    Some(EmbeddedLaunchSpec {
        program: launch_program,
        args,
        env_set,
        env_remove,
    })
}

/// Resolves a Chromium-family wrapper script name (e.g. `google-chrome-stable`) to its direct
/// ELF binary so distro wrappers never inject `~/.config/chrome-flags.conf` (`--remote-debugging-port=9222`)
/// into isolated App Stage browser windows.
#[must_use]
fn direct_chromium_binary_for(prog_l: &str) -> Option<String> {
    let candidates: &[&str] = if prog_l.contains("brave") {
        &["/usr/lib/brave-browser/brave", "/opt/brave.com/brave/brave"]
    } else if prog_l.contains("vivaldi") {
        &["/opt/vivaldi/vivaldi-bin"]
    } else if prog_l.contains("edge") {
        &["/opt/microsoft/msedge/msedge"]
    } else if prog_l.contains("ungoogled") {
        &["/usr/lib/ungoogled-chromium/chromium"]
    } else if prog_l.contains("chromium") {
        &[
            "/usr/lib/ungoogled-chromium/chromium",
            "/usr/lib/chromium/chromium",
            "/usr/lib64/chromium-browser/chromium-browser",
            "/usr/lib/chromium-browser/chromium-browser",
        ]
    } else {
        &[
            "/opt/google/chrome/chrome",
            "/opt/google/chrome/google-chrome",
        ]
    };
    for p in candidates {
        if Path::new(p).is_file() {
            return Some((*p).to_string());
        }
    }
    detect_chromium_binary()
}

/// Cross-distro Chromium-family binary lookup for the embedded `Boss` Web AI tab.
/// Honors `PW_CHROME_BIN` first, then prefers open-source Chromium / direct ELF binaries
/// (avoiding distro wrapper scripts reading `~/.config/chrome-flags.conf` host flags like
/// `--remote-debugging-port=9222`), then falls back to `PATH`.
#[must_use]
pub fn detect_chromium_binary() -> Option<String> {
    if let Ok(custom) = std::env::var("PW_CHROME_BIN") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() && Path::new(trimmed).is_file() {
            return Some(trimmed.to_string());
        }
    }
    let direct_paths = [
        "/usr/lib/ungoogled-chromium/chromium",
        "/usr/lib/chromium/chromium",
        "/usr/lib64/chromium-browser/chromium-browser",
        "/usr/lib/chromium-browser/chromium-browser",
        "/opt/google/chrome/chrome",
        "/opt/google/chrome/google-chrome",
        "/usr/lib/brave-browser/brave",
        "/opt/brave.com/brave/brave",
        "/opt/vivaldi/vivaldi-bin",
        "/opt/microsoft/msedge/msedge",
    ];
    for p in direct_paths {
        if Path::new(p).is_file() {
            return Some(p.to_string());
        }
    }
    let candidates = [
        "ungoogled-chromium",
        "chromium",
        "chromium-browser",
        "google-chrome-stable",
        "google-chrome",
        "brave",
        "brave-browser",
        "vivaldi-stable",
        "vivaldi",
        "microsoft-edge-stable",
        "microsoft-edge",
    ];
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        for name in candidates {
            let p = dir.join(name);
            if p.is_file() {
                if let Some(s) = p.to_str()
                    && s.contains("/.local/bin/")
                {
                    continue;
                }
                return Some(p.to_string_lossy().into_owned());
            }
        }
    }
    None
}

/// Sends SIGTERM first so Chromium can flush `Preferences` (`exit_type: "Normal"`) instead of
/// triggering the `"Restore pages?"` crash dialog on the next launch, then SIGKILLs if needed.
fn graceful_stop_child(child: &mut Child, max_wait: Duration) {
    let pid = child.id();
    // SAFETY: `pid` came from an active `std::process::Child` owned by this process.
    unsafe {
        libc::kill(pid as libc::pid_t, libc::SIGTERM);
    }
    let start = Instant::now();
    while start.elapsed() < max_wait {
        if let Ok(Some(_)) = child.try_wait() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let _ = child.kill();
    let _ = child.wait();
}

/// Resets Chromium's crash flag (`profile.exit_type` / `profile.exited_cleanly`) in
/// `<profile_dir>/Default/Preferences` when no live instance owns the profile lock, so hard
/// restarts or power cuts never nag users with `"Restore pages?"`.
pub fn clear_chromium_crash_flag(profile_dir: &Path) {
    let lock_path = profile_dir.join("SingletonLock");
    if lock_path.symlink_metadata().is_ok() {
        return;
    }
    let prefs_path = profile_dir.join("Default").join("Preferences");
    let Ok(raw) = std::fs::read_to_string(&prefs_path) else {
        return;
    };
    let Ok(mut doc) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return;
    };
    let Some(obj) = doc.as_object_mut() else {
        return;
    };
    let profile = obj
        .entry("profile")
        .or_insert_with(|| serde_json::json!({}));
    let Some(pobj) = profile.as_object_mut() else {
        return;
    };
    let mut dirty = false;
    if pobj.get("exit_type").and_then(serde_json::Value::as_str) != Some("Normal") {
        pobj.insert(
            "exit_type".to_string(),
            serde_json::Value::String("Normal".to_string()),
        );
        dirty = true;
    }
    if pobj
        .get("exited_cleanly")
        .and_then(serde_json::Value::as_bool)
        != Some(true)
    {
        pobj.insert("exited_cleanly".to_string(), serde_json::Value::Bool(true));
        dirty = true;
    }
    if !dirty {
        return;
    }
    if let Ok(encoded) = serde_json::to_string(&doc) {
        let tmp = prefs_path.with_extension("pw-tmp");
        if std::fs::write(&tmp, encoded).is_ok() {
            let _ = std::fs::rename(&tmp, &prefs_path);
        }
    }
}

/// Removes Chromium `SingletonLock` / `SingletonSocket` / `SingletonCookie` inside our isolated
/// profile directory ONLY when the PID recorded in `SingletonLock` is no longer running.
pub fn clean_stale_chromium_singleton(profile_dir: &Path) {
    let lock_path = profile_dir.join("SingletonLock");
    let Ok(target) = std::fs::read_link(&lock_path) else {
        return;
    };
    let target_s = target.to_string_lossy();
    let Some((_, pid_str)) = target_s.rsplit_once('-') else {
        return;
    };
    let Ok(pid) = pid_str.parse::<u32>() else {
        return;
    };
    let proc_dir = PathBuf::from(format!("/proc/{pid}"));
    if !proc_dir.exists() {
        let _ = std::fs::remove_file(&lock_path);
        let _ = std::fs::remove_file(profile_dir.join("SingletonSocket"));
        let _ = std::fs::remove_file(profile_dir.join("SingletonCookie"));
    }
}

/// Builds a Wayland-isolated chromeless (`--app=<url>`) launch command for the `Leader` card's
/// `Boss` Web AI tab, isolated in `stage-profiles/boss` (separate from App Stage Chrome's
/// `stage-profiles/chrome`). Defaults to a clean unflagged browser (`enable_cdp = false`) so
/// Google Sign-In works normally; when the user opts in (`enable_cdp = true`), CDP binds
/// strictly to `127.0.0.1` with an ephemeral port and never passes `--remote-allow-origins=*`.
#[must_use]
pub fn build_boss_launch_spec(
    program: &str,
    url: &str,
    socket_name: &str,
    state_root: &Path,
    enable_cdp: bool,
) -> EmbeddedLaunchSpec {
    let profile_dir = state_root.join("stage-profiles").join("boss");
    let mut args = vec![
        "--ozone-platform=wayland".to_string(),
        format!("--user-data-dir={}", profile_dir.display()),
        format!("--app={url}"),
        "--no-first-run".to_string(),
        "--no-default-browser-check".to_string(),
        "--disable-component-update".to_string(),
        "--check-for-update-interval=31536000".to_string(),
        "--hide-crash-restore-bubble".to_string(),
        "--disable-session-crashed-bubble".to_string(),
    ];
    if enable_cdp {
        args.push("--remote-debugging-address=127.0.0.1".to_string());
        args.push("--remote-debugging-port=0".to_string());
    }
    let env_set = vec![
        ("WAYLAND_DISPLAY".to_string(), socket_name.to_string()),
        ("XDG_SESSION_TYPE".to_string(), "wayland".to_string()),
        ("GDK_BACKEND".to_string(), "wayland".to_string()),
        (
            "ELECTRON_OZONE_PLATFORM_HINT".to_string(),
            "wayland".to_string(),
        ),
        ("NIXOS_OZONE_WL".to_string(), "1".to_string()),
    ];
    let env_remove = vec!["DISPLAY".to_string()];
    EmbeddedLaunchSpec {
        program: program.to_string(),
        args,
        env_set,
        env_remove,
    }
}

pub fn spawn_embedded_app(spec: &EmbeddedLaunchSpec) -> Result<Child, String> {
    // Ensure isolated profile dirs exist and clean any stale Chromium locks before spawning.
    for arg in &spec.args {
        if let Some(dir) = arg.strip_prefix("--user-data-dir=") {
            let p = Path::new(dir);
            let _ = std::fs::create_dir_all(p);
            clean_stale_chromium_singleton(p);
            clear_chromium_crash_flag(p);
        }
    }
    if let Some(pos) = spec
        .args
        .iter()
        .position(|a| a == "-profile" || a == "--profile")
        && let Some(dir) = spec.args.get(pos + 1)
    {
        let _ = std::fs::create_dir_all(dir);
    }

    let mut cmd = Command::new(&spec.program);
    cmd.args(&spec.args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for key in &spec.env_remove {
        cmd.env_remove(key);
    }
    for (k, v) in &spec.env_set {
        cmd.env(k, v);
    }
    cmd.spawn()
        .map_err(|e| format!("Failed to launch {}: {e}", spec.program))
}

/// Resolves an app icon string (either themed icon name or absolute file path) into a `PathBuf`
/// when it points to an existing local image/SVG file.
#[must_use]
pub fn icon_file_path(icon: &str) -> Option<PathBuf> {
    let trimmed = icon.trim();
    if trimmed.is_empty() {
        return None;
    }
    let p = Path::new(trimmed);
    (p.is_absolute() && p.exists()).then(|| p.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_isolated_wayland_launch_specs_for_chrome_firefox_and_alacritty() {
        let root = Path::new("/tmp/pf-test");

        let chrome = build_embedded_launch_spec(
            "/usr/bin/google-chrome-stable %U",
            "google-chrome",
            "pf-stage-1",
            root,
        )
        .expect("chrome spec");
        assert!(
            chrome
                .args
                .contains(&"--ozone-platform=wayland".to_string())
        );
        assert!(chrome.args.contains(&"--new-window".to_string()));
        assert!(
            chrome
                .args
                .iter()
                .any(|a| a.starts_with("--user-data-dir=/tmp/pf-test/stage-profiles/chrome"))
        );
        assert!(chrome.env_remove.contains(&"DISPLAY".to_string()));
        assert!(
            chrome
                .env_set
                .contains(&("WAYLAND_DISPLAY".to_string(), "pf-stage-1".to_string()))
        );

        let ff = build_embedded_launch_spec(
            "/usr/lib/firefox/firefox %u",
            "firefox",
            "pf-stage-1",
            root,
        )
        .expect("firefox spec");
        assert!(ff.args.contains(&"-no-remote".to_string()));
        assert!(ff.args.contains(&"-new-instance".to_string()));

        let term = build_embedded_launch_spec("alacritty", "alacritty", "pf-stage-1", root)
            .expect("alacritty spec");
        assert_eq!(term.program, "alacritty");
        assert!(term.args.is_empty());
        assert!(term.env_remove.contains(&"DISPLAY".to_string()));
    }

    #[test]
    fn strips_desktop_exec_placeholders() {
        let argv = build_launch_command_argv("/usr/bin/blender %f --factory-startup");
        assert_eq!(argv, vec!["/usr/bin/blender", "--factory-startup"]);
    }

    #[test]
    fn scales_browser_viewport_and_keeps_terminal_native() {
        let term = EmbeddedAppTab {
            tab_id: 1,
            toplevel_id: Some(1),
            owner: TabOwner::AppStage,
            desktop_id: "Alacritty.desktop".to_string(),
            label: "Alacritty".to_string(),
            icon: String::new(),
            title: String::new(),
            app_id: "Alacritty".to_string(),
            pid: None,
            started_at: Instant::now(),
            last_frame: None,
            exited_early: false,
        };
        assert_eq!(term.configure_size_for_viewport(482, 234), (482, 234));

        let chrome = EmbeddedAppTab {
            tab_id: 2,
            toplevel_id: Some(2),
            owner: TabOwner::AppStage,
            desktop_id: "google-chrome.desktop".to_string(),
            label: "Google Chrome".to_string(),
            icon: String::new(),
            title: String::new(),
            app_id: "google-chrome".to_string(),
            pid: None,
            started_at: Instant::now(),
            last_frame: None,
            exited_early: false,
        };
        let (cw, ch) = chrome.configure_size_for_viewport(482, 234);
        assert!(cw >= 960 && ch >= 520);
        // Focus view uses native 1:1 resolution.
        assert_eq!(chrome.configure_size_for_viewport(1400, 780), (1400, 780));
    }

    #[test]
    fn builds_boss_launch_spec_with_isolated_profile_and_hardened_cdp() {
        let root = Path::new("/tmp/pf-boss-test");
        let clean_spec = build_boss_launch_spec(
            "/usr/bin/google-chrome-stable",
            "https://gemini.google.com/app",
            "pf-stage-1",
            root,
            false,
        );
        assert!(
            clean_spec
                .args
                .contains(&"--user-data-dir=/tmp/pf-boss-test/stage-profiles/boss".to_string())
        );
        assert!(
            clean_spec
                .args
                .contains(&"--app=https://gemini.google.com/app".to_string())
        );
        assert!(
            !clean_spec
                .args
                .iter()
                .any(|a| a.starts_with("--remote-debugging-"))
        );
        assert!(
            !clean_spec
                .args
                .iter()
                .any(|a| a.starts_with("--remote-allow-origins"))
        );
        assert!(
            !clean_spec
                .args
                .iter()
                .any(|a| a.starts_with("--simulate-outdated-no-au"))
        );
        assert!(clean_spec.env_remove.contains(&"DISPLAY".to_string()));
        assert!(
            clean_spec
                .env_set
                .contains(&("WAYLAND_DISPLAY".to_string(), "pf-stage-1".to_string()))
        );

        let cdp_spec = build_boss_launch_spec(
            "/usr/bin/google-chrome-stable",
            "https://gemini.google.com/app",
            "pf-stage-1",
            root,
            true,
        );
        assert!(
            cdp_spec
                .args
                .contains(&"--remote-debugging-address=127.0.0.1".to_string())
        );
        assert!(
            cdp_spec
                .args
                .contains(&"--remote-debugging-port=0".to_string())
        );
        assert!(
            !cdp_spec
                .args
                .iter()
                .any(|a| a.starts_with("--remote-allow-origins"))
        );

        let stage_chrome =
            build_embedded_launch_spec("/opt/google/chrome/chrome", "chrome", "pf-stage-1", root)
                .unwrap();
        assert!(
            stage_chrome
                .args
                .contains(&"--user-data-dir=/tmp/pf-boss-test/stage-profiles/chrome".to_string())
        );
        assert!(
            !stage_chrome
                .args
                .iter()
                .any(|a| a.starts_with("--remote-debugging-"))
        );
        assert!(
            !stage_chrome
                .args
                .iter()
                .any(|a| a.starts_with("--remote-allow-origins"))
        );
    }

    #[test]
    fn dismisses_chrome_update_nag_and_routes_boss_popups_away_from_app_stage() {
        let mut stage = AppStageState::default();
        assert!(is_chrome_update_nag("Can't update Chrome"));
        assert!(is_chrome_update_nag("Can't update ..."));
        assert!(!is_chrome_update_nag("Google Gemini"));

        // Register a live Boss Chrome tab on PID 4242.
        let emb_id = stage.alloc_tab_id();
        stage.tabs.push(EmbeddedAppTab {
            tab_id: emb_id,
            toplevel_id: Some(10),
            owner: TabOwner::LeaderBoss {
                tab_id: "boss-1".to_string(),
            },
            desktop_id: "boss-web-ai".to_string(),
            label: "ChatGPT".to_string(),
            icon: String::new(),
            title: "ChatGPT".to_string(),
            app_id: "boss-chrome".to_string(),
            pid: Some(4242),
            started_at: Instant::now(),
            last_frame: None,
            exited_early: false,
        });

        // Update nag must be dismissed and never appear in AppStage.
        assert_eq!(
            stage.attach_toplevel(
                11,
                Some(4242),
                "Can't update Chrome".to_string(),
                "google-chrome".to_string()
            ),
            AttachOutcome::Dismissed {
                toplevel_id: 11,
                reason: "chrome-update-nag"
            }
        );
        assert!(stage.stage_tabs().is_empty());

        // Google OAuth popup from Boss PID must stay inside LeaderBoss (never hijack AppStage).
        let popup_out = stage.attach_toplevel(
            12,
            Some(4242),
            "Sign in - Google Accounts".to_string(),
            "google-chrome".to_string(),
        );
        assert!(matches!(
            popup_out,
            AttachOutcome::Attached {
                owner: TabOwner::LeaderBoss { ref tab_id },
                ..
            } if tab_id == "boss-1"
        ));
        assert!(stage.stage_tabs().is_empty());
        assert_eq!(
            stage.boss_tab("boss-1").and_then(|t| t.toplevel_id),
            Some(12)
        );

        // Closing the popup automatically exposes the main ChatGPT window underneath.
        stage.remove_by_toplevel(12);
        assert_eq!(
            stage.boss_tab("boss-1").and_then(|t| t.toplevel_id),
            Some(10)
        );
    }

    #[test]
    fn clears_chromium_crash_restore_flag_safely() {
        let dir = std::env::temp_dir().join(format!("pw-crash-flag-{}", std::process::id()));
        let def = dir.join("Default");
        std::fs::create_dir_all(&def).unwrap();
        let prefs = def.join("Preferences");
        std::fs::write(
            &prefs,
            r#"{"profile":{"exit_type":"Crashed","exited_cleanly":false,"name":"Test"}}"#,
        )
        .unwrap();
        clear_chromium_crash_flag(&dir);
        let parsed: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&prefs).unwrap()).unwrap();
        assert_eq!(parsed["profile"]["exit_type"], "Normal");
        assert_eq!(parsed["profile"]["exited_cleanly"], true);
        assert_eq!(parsed["profile"]["name"], "Test");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
