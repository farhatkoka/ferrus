use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::model::{AppBridge, BridgeAction, BridgeStatus, WorkspaceData};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstalledApp {
    pub desktop_id: String,
    pub slug: String,
    pub name: String,
    pub exec: String,
    pub exec_bin: String,
    pub comment: String,
    pub categories: String,
    pub icon: String,
    #[serde(default)]
    pub wm_class: String,
    #[serde(default)]
    pub is_electron: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BridgeBuildState {
    Requested,
    Scaffolded,
    Ready,
    Failed,
}

impl BridgeBuildState {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Requested => "Requested",
            Self::Scaffolded => "Rust scaffolded",
            Self::Ready => "Rust bridge ready",
            Self::Failed => "Build failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BridgeActionSpec {
    pub name: String,
    pub inputs: String,
    pub expected_output: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuiltBridgeMeta {
    pub slug: String,
    pub name: String,
    pub exec: String,
    pub desktop_id: String,
    #[serde(default)]
    pub wm_class: String,
    #[serde(default)]
    pub is_electron: bool,
    pub crate_dir: String,
    #[serde(default)]
    pub binary_path: Option<String>,
    pub status: BridgeBuildState,
    #[serde(default)]
    pub build_error: Option<String>,
    #[serde(default)]
    pub uses_blender_rpc: bool,
    #[serde(default)]
    pub actions: Vec<BridgeActionSpec>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BridgeRegistry {
    pub bridges: Vec<BuiltBridgeMeta>,
}

impl BridgeRegistry {
    #[must_use]
    pub fn bridges_root(state_root: &Path) -> PathBuf {
        state_root.join("bridges")
    }

    #[must_use]
    pub fn file_path(state_root: &Path) -> PathBuf {
        Self::bridges_root(state_root).join("registry.json")
    }

    #[must_use]
    pub fn load_or_default(state_root: &Path) -> Self {
        let p = Self::file_path(state_root);
        let Ok(raw) = fs::read_to_string(p) else {
            return Self::default();
        };
        serde_json::from_str(&raw).unwrap_or_default()
    }

    pub fn save(&self, state_root: &Path) -> std::io::Result<()> {
        let root = Self::bridges_root(state_root);
        fs::create_dir_all(&root)?;
        let p = Self::file_path(state_root);
        let tmp = root.join("registry.json.tmp");
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        fs::write(&tmp, json)?;
        fs::rename(tmp, p)
    }

    pub fn upsert(&mut self, meta: BuiltBridgeMeta) {
        if let Some(existing) = self.bridges.iter_mut().find(|b| b.slug == meta.slug) {
            *existing = meta;
        } else {
            self.bridges.push(meta);
        }
    }

    #[must_use]
    pub fn get(&self, slug: &str) -> Option<&BuiltBridgeMeta> {
        self.bridges.iter().find(|b| b.slug == slug)
    }
}

#[must_use]
pub fn slugify_app(input: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in input.trim().to_ascii_lowercase().chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "app".to_string()
    } else {
        out
    }
}

/// Splits a shell-quoted `.desktop` `Exec` command into tokens while preserving quoted segments.
#[must_use]
pub fn split_desktop_exec_tokens(exec: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut escape = false;

    for ch in exec.chars() {
        if escape {
            cur.push(ch);
            escape = false;
            continue;
        }
        match ch {
            '\\' if !in_single => escape = true,
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            c if c.is_whitespace() && !in_single && !in_double => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[must_use]
pub fn strip_desktop_exec_placeholders(exec: &str) -> String {
    let mut kept = Vec::new();
    for tok in split_desktop_exec_tokens(exec) {
        if tok.starts_with('%') && tok.len() == 2 {
            continue;
        }
        if tok.contains(' ') {
            let escaped = tok.replace('"', "\\\"");
            kept.push(format!("\"{escaped}\""));
        } else {
            kept.push(tok);
        }
    }
    kept.join(" ")
}

#[must_use]
pub fn extract_flatpak_app_id(exec: &str) -> Option<String> {
    let toks = split_desktop_exec_tokens(exec);
    let first_stem = toks
        .first()
        .and_then(|s| Path::new(s).file_stem())
        .and_then(|s| s.to_str())?;
    if !first_stem.eq_ignore_ascii_case("flatpak") {
        return None;
    }
    for tok in toks.iter().skip(1) {
        if tok == "run" || tok.starts_with('-') || tok.starts_with("@@") {
            continue;
        }
        if tok.contains('.') {
            return Some(tok.clone());
        }
    }
    None
}

#[must_use]
pub fn detect_electron_or_chromium(slug: &str, name: &str, exec: &str, wm_class: &str) -> bool {
    let hay = format!("{slug} {name} {exec} {wm_class}").to_ascii_lowercase();
    [
        "electron",
        "chromium",
        "google-chrome",
        "brave",
        "obsidian",
        "vscode",
        "visual studio code",
        "code --",
        "cursor",
        "discord",
        "slack",
        "spotify",
        "postman",
        "notion",
        "figma",
        "zettlr",
    ]
    .iter()
    .any(|kw| hay.contains(kw))
}

#[must_use]
pub fn parse_desktop_file(path: &Path) -> Option<InstalledApp> {
    let raw = fs::read_to_string(path).ok()?;
    let mut in_entry = false;
    let mut name = None;
    let mut exec = None;
    let mut comment = String::new();
    let mut categories = String::new();
    let mut icon = String::new();
    let mut wm_class = String::new();
    let mut no_display = false;
    let mut hidden = false;
    let mut app_type = String::new();

    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if trimmed.starts_with('[') {
            in_entry = trimmed == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        match key {
            "Type" => app_type = val.to_string(),
            "NoDisplay" => no_display = val.eq_ignore_ascii_case("true"),
            "Hidden" => hidden = val.eq_ignore_ascii_case("true"),
            "Name" if name.is_none() => name = Some(val.to_string()),
            "Exec" if exec.is_none() => exec = Some(strip_desktop_exec_placeholders(val)),
            "Comment" if comment.is_empty() => comment = val.to_string(),
            "Categories" if categories.is_empty() => categories = val.to_string(),
            "Icon" if icon.is_empty() => icon = val.to_string(),
            "StartupWMClass" if wm_class.is_empty() => wm_class = val.to_string(),
            _ => {}
        }
    }

    if no_display || hidden || (!app_type.is_empty() && app_type != "Application") {
        return None;
    }
    let name = name?;
    let exec = exec?;
    if exec.is_empty() {
        return None;
    }
    let toks = split_desktop_exec_tokens(&exec);
    let exec_bin = toks.first().cloned().unwrap_or_else(|| exec.clone());
    let desktop_id = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("app.desktop")
        .to_string();

    if wm_class.is_empty()
        && let Some(fp_id) = extract_flatpak_app_id(&exec)
    {
        wm_class = fp_id;
    }

    let bin_stem = Path::new(&exec_bin)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(&name);
    let slug = if !bin_stem.is_empty()
        && !matches!(
            bin_stem,
            "env" | "sh" | "bash" | "gtk-launch" | "flatpak" | "xdg-open"
        ) {
        slugify_app(bin_stem)
    } else if !wm_class.is_empty() {
        slugify_app(wm_class.rsplit('.').next().unwrap_or(&wm_class))
    } else {
        slugify_app(&name)
    };
    let is_electron = detect_electron_or_chromium(&slug, &name, &exec, &wm_class);

    Some(InstalledApp {
        desktop_id,
        slug,
        name,
        exec,
        exec_bin,
        comment,
        categories,
        icon,
        wm_class,
        is_electron,
    })
}

#[must_use]
pub fn scan_installed_desktop_apps() -> Vec<InstalledApp> {
    let mut dirs = vec![
        PathBuf::from("/usr/share/applications"),
        PathBuf::from("/usr/local/share/applications"),
        PathBuf::from("/var/lib/flatpak/exports/share/applications"),
    ];
    if let Some(home) = std::env::var_os("HOME") {
        let hp = PathBuf::from(home);
        dirs.push(hp.join(".local/share/flatpak/exports/share/applications"));
        dirs.push(hp.join(".local/share/applications"));
    }

    // Later directories (~/.local/share/applications) override system entries cleanly by desktop_id.
    let mut by_id: BTreeMap<String, InstalledApp> = BTreeMap::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) != Some("desktop") {
                continue;
            }
            if let Some(app) = parse_desktop_file(&p) {
                by_id.insert(app.desktop_id.clone(), app);
            }
        }
    }

    let mut list: Vec<InstalledApp> = by_id.into_values().collect();
    list.sort_by_key(|a| a.name.to_lowercase());

    // Deduplicate identical app names if needed while preserving distinct desktop IDs.
    let mut seen_slugs: HashSet<String> = HashSet::new();
    for app in &mut list {
        if !seen_slugs.insert(app.slug.clone()) {
            app.slug = slugify_app(
                app.desktop_id
                    .strip_suffix(".desktop")
                    .unwrap_or(&app.desktop_id),
            );
            seen_slugs.insert(app.slug.clone());
        }
    }
    list
}

#[must_use]
pub fn is_blender_app(slug: &str, exec: &str) -> bool {
    slug.to_ascii_lowercase().contains("blender")
        || Path::new(exec)
            .file_name()
            .and_then(|s| s.to_str())
            .is_some_and(|n| n.to_ascii_lowercase().contains("blender"))
}

pub fn scaffold_rust_bridge(
    state_root: &Path,
    slug: &str,
    name: &str,
    exec: &str,
    desktop_id: &str,
) -> Result<BuiltBridgeMeta, String> {
    let clean_slug = slugify_app(slug);
    let crate_dir = BridgeRegistry::bridges_root(state_root).join(&clean_slug);
    let src_dir = crate_dir.join("src");
    fs::create_dir_all(&src_dir).map_err(|e| format!("Failed creating crate dir: {e}"))?;

    let matched_app = scan_installed_desktop_apps()
        .into_iter()
        .find(|a| (!desktop_id.is_empty() && a.desktop_id == desktop_id) || a.slug == clean_slug);
    let wm_class = matched_app
        .as_ref()
        .map(|a| a.wm_class.clone())
        .or_else(|| extract_flatpak_app_id(exec))
        .unwrap_or_default();
    let is_electron = matched_app.as_ref().is_some_and(|a| a.is_electron)
        || detect_electron_or_chromium(&clean_slug, name, exec, &wm_class);

    let uses_blender = is_blender_app(&clean_slug, exec);
    let pkg_name = format!("pf-bridge-{clean_slug}");
    let cargo_toml = format!(
        "[package]\nname = \"{pkg_name}\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\n[profile.release]\nopt-level = 2\n"
    );
    fs::write(crate_dir.join("Cargo.toml"), cargo_toml)
        .map_err(|e| format!("Failed writing Cargo.toml: {e}"))?;

    if uses_blender {
        fs::write(crate_dir.join("pf_blender_bridge.py"), BLENDER_RPC_PY)
            .map_err(|e| format!("Failed writing Blender RPC script: {e}"))?;
    }

    let blender_py_path = crate_dir.join("pf_blender_bridge.py");
    let main_rs = render_bridge_main_rs(
        &clean_slug,
        name,
        exec,
        desktop_id,
        &wm_class,
        is_electron,
        uses_blender,
        &blender_py_path,
    );
    fs::write(src_dir.join("main.rs"), main_rs)
        .map_err(|e| format!("Failed writing src/main.rs: {e}"))?;

    let actions = default_actions_for_bridge(uses_blender);
    let meta = BuiltBridgeMeta {
        slug: clean_slug,
        name: name.to_string(),
        exec: exec.to_string(),
        desktop_id: desktop_id.to_string(),
        wm_class,
        is_electron,
        crate_dir: crate_dir.to_string_lossy().into_owned(),
        binary_path: None,
        status: BridgeBuildState::Scaffolded,
        build_error: None,
        uses_blender_rpc: uses_blender,
        actions,
    };

    let mut reg = BridgeRegistry::load_or_default(state_root);
    reg.upsert(meta.clone());
    reg.save(state_root)
        .map_err(|e| format!("Failed saving registry: {e}"))?;
    Ok(meta)
}

fn resolve_bridge_target_dir(state_root: &Path) -> PathBuf {
    let is_temp = state_root.starts_with("/tmp");
    if !is_temp {
        let storage_dir = PathBuf::from("/home/farhat/storage/cargo-targets");
        if storage_dir.exists() && fs::create_dir_all(storage_dir.join("pf-bridges")).is_ok() {
            return storage_dir.join("pf-bridges");
        }
    }
    BridgeRegistry::bridges_root(state_root).join("target")
}

pub fn build_and_register_bridge(state_root: &Path, slug: &str) -> Result<BuiltBridgeMeta, String> {
    let clean_slug = slugify_app(slug);
    let mut reg = BridgeRegistry::load_or_default(state_root);
    let mut meta = reg
        .get(&clean_slug)
        .cloned()
        .ok_or_else(|| format!("Bridge '{clean_slug}' is not scaffolded yet"))?;

    let crate_dir = PathBuf::from(&meta.crate_dir);
    if !crate_dir.join("Cargo.toml").exists() {
        return Err(format!("Missing Cargo.toml in {}", crate_dir.display()));
    }

    let target_dir = resolve_bridge_target_dir(state_root);
    let output = Command::new("cargo")
        .args(["build", "--release", "--offline"])
        .current_dir(&crate_dir)
        .env("CARGO_TARGET_DIR", &target_dir)
        .output()
        .map_err(|e| format!("Failed running cargo: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        meta.status = BridgeBuildState::Failed;
        meta.build_error = Some(stderr.clone());
        reg.upsert(meta);
        let _ = reg.save(state_root);
        return Err(format!("Cargo build failed:\n{stderr}"));
    }

    let bin_path = target_dir
        .join("release")
        .join(format!("pf-bridge-{clean_slug}"));
    if !bin_path.exists() {
        return Err(format!("Built binary missing at {}", bin_path.display()));
    }

    let manifest_out = Command::new(&bin_path)
        .arg("--manifest")
        .output()
        .map_err(|e| format!("Failed executing {}: {e}", bin_path.display()))?;
    if manifest_out.status.success()
        && let Ok(val) = serde_json::from_slice::<Value>(&manifest_out.stdout)
        && let Some(arr) = val.get("actions").and_then(Value::as_array)
    {
        let parsed: Vec<BridgeActionSpec> = arr
            .iter()
            .filter_map(|item| {
                Some(BridgeActionSpec {
                    name: item.get("name")?.as_str()?.to_string(),
                    inputs: item
                        .get("inputs")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    expected_output: item
                        .get("expected_output")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                })
            })
            .collect();
        if !parsed.is_empty() {
            meta.actions = parsed;
        }
    }

    meta.binary_path = Some(bin_path.to_string_lossy().into_owned());
    meta.status = BridgeBuildState::Ready;
    meta.build_error = None;
    reg.upsert(meta.clone());
    reg.save(state_root)
        .map_err(|e| format!("Failed saving registry: {e}"))?;
    Ok(meta)
}

pub fn invoke_bridge_action(
    state_root: &Path,
    slug: &str,
    action: &str,
    args_json: &Value,
) -> Result<Value, String> {
    let clean_slug = slugify_app(slug);
    let reg = BridgeRegistry::load_or_default(state_root);
    let meta = reg
        .get(&clean_slug)
        .ok_or_else(|| format!("Bridge '{clean_slug}' not found"))?;
    let bin = meta
        .binary_path
        .as_deref()
        .ok_or_else(|| format!("Bridge '{clean_slug}' is not compiled yet"))?;

    let args_str = serde_json::to_string(args_json).unwrap_or_else(|_| "{}".to_string());
    let output = Command::new(bin)
        .args(["call", action, &args_str])
        .output()
        .map_err(|e| format!("Failed running {bin}: {e}"))?;

    let stdout_str = String::from_utf8_lossy(&output.stdout);
    if let Ok(val) = serde_json::from_str::<Value>(stdout_str.trim()) {
        if val.get("ok").and_then(Value::as_bool) == Some(false) {
            let err = val
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("Bridge action returned error");
            return Err(err.to_string());
        }
        return Ok(val);
    }

    if output.status.success() {
        Ok(json!({ "ok": true, "raw": stdout_str.trim() }))
    } else {
        let stderr = String::from_utf8_lossy(&output.stderr);
        Err(format!("Bridge call failed: {stderr} {stdout_str}"))
    }
}

/// Synchronizes a registered/built Rust bridge into `WorkspaceData::bridges`.
pub fn sync_built_bridge_into_ws(ws: &mut WorkspaceData, meta: &BuiltBridgeMeta) {
    let bridge_id = format!("bridge-{}", meta.slug);
    let mapped_status = match meta.status {
        BridgeBuildState::Ready => BridgeStatus::Local,
        BridgeBuildState::Requested | BridgeBuildState::Scaffolded | BridgeBuildState::Failed => {
            BridgeStatus::Unconfigured
        }
    };
    let actions: Vec<BridgeAction> = meta
        .actions
        .iter()
        .map(|a| BridgeAction {
            name: a.name.clone(),
            inputs: a.inputs.clone(),
            expected_output: a.expected_output.clone(),
        })
        .collect();

    if let Some(existing) = ws
        .bridges
        .iter_mut()
        .find(|b| b.id == bridge_id || b.name.eq_ignore_ascii_case(&meta.name))
    {
        existing.name = meta.name.clone();
        existing.status = mapped_status;
        if !actions.is_empty() {
            existing.actions = actions;
        }
    } else {
        ws.bridges.push(AppBridge {
            id: bridge_id.clone(),
            name: meta.name.clone(),
            status: mapped_status,
            actions,
        });
    }
    // Keep ready bridges surfaced ahead of unconfigured stubs while preserving Project files first.
    ws.bridges.sort_by_key(|b| {
        if b.id == "bridge-project-files" {
            0u8
        } else if b.status == BridgeStatus::Unconfigured {
            2u8
        } else {
            1u8
        }
    });
    ws.selected_bridge_id = Some(bridge_id);
}

fn spec(name: &str, inputs: &str, expected_output: &str) -> BridgeActionSpec {
    BridgeActionSpec {
        name: name.to_string(),
        inputs: inputs.to_string(),
        expected_output: expected_output.to_string(),
    }
}

fn default_actions_for_bridge(uses_blender: bool) -> Vec<BridgeActionSpec> {
    let mut list = vec![
        spec(
            "probe",
            "{}",
            "Auto-profiles Hyprland window, D-Bus services, AT-SPI skeleton, and CLI capabilities",
        ),
        spec(
            "launch",
            "{\"args\":\"...\",\"a11y\":true}",
            "Launches full Exec command (+ Electron accessibility flag when applicable)",
        ),
        spec(
            "status",
            "{}",
            "Hyprland window geometry (x,y,w,h,pid,class) and RPC availability",
        ),
        spec(
            "focus",
            "{}",
            "Focuses window natively on Hyprland (fallback AT-SPI focus-window)",
        ),
        spec(
            "screenshot",
            "{\"output_path\":\"...\"}",
            "Instant window PNG via grim/AT-SPI surfaced on Work surface",
        ),
        spec(
            "cli_run",
            "{\"args\":\"...\"}",
            "Tier 0: Executes app CLI flags and returns stdout/stderr",
        ),
        spec(
            "dbus_call",
            "{\"dest\":\"...\",\"path\":\"...\",\"method\":\"...\"}",
            "Tier 0: Calls session D-Bus method via gdbus",
        ),
        spec(
            "ui_skeleton",
            "{}",
            "Tier 1: Shallow AT-SPI container tree (~80% fewer tokens)",
        ),
        spec(
            "ui_tree",
            "{\"root\":\"@ref\",\"include_bounds\":true}",
            "Tier 1: AT-SPI interactive elements (optionally scoped to container)",
        ),
        spec(
            "ui_click",
            "{\"name\":\"...\",\"role\":\"button\"}",
            "Tier 1: Headless semantic AT-SPI click",
        ),
        spec(
            "ui_type",
            "{\"name\":\"...\",\"text\":\"...\"}",
            "Tier 1: Sets textfield value cleanly via AT-SPI",
        ),
        spec(
            "ui_wait",
            "{\"kind\":\"window|element|text|ms\",\"value\":\"...\",\"timeout_ms\":5000}",
            "Tier 1: Deterministic wait without sleep guessing",
        ),
        spec(
            "press_key",
            "{\"combo\":\"ctrl+s\"}",
            "Tier 2: Kernel uinput Wayland hotkey (fallback AT-SPI press)",
        ),
        spec(
            "type_text",
            "{\"text\":\"...\"}",
            "Tier 2: Wayland clipboard paste (wl-copy + Ctrl+V)",
        ),
        spec(
            "pointer_tap",
            "{\"rel_x\":0.5,\"rel_y\":0.5,\"button\":\"left\",\"count\":1,\"verify_diff\":true}",
            "Tier 2: Hyprland + kernel uinput tap (window-relative or xy) + optional pixel diff",
        ),
        spec(
            "pointer_drag",
            "{\"from_x\":0.5,\"from_y\":0.5,\"to_x\":0.7,\"to_y\":0.4,\"button\":\"middle\",\"modifiers\":\"shift\",\"verify_diff\":true}",
            "Tier 2: Kernel uinput interpolated drag for viewports/sliders/canvases",
        ),
        spec(
            "pointer_scroll",
            "{\"rel_x\":0.5,\"rel_y\":0.5,\"dy\":-3,\"dx\":0,\"modifiers\":\"\"}",
            "Tier 2: Kernel uinput vertical/horizontal wheel scroll at window target",
        ),
        spec(
            "pixel_check",
            "{\"rel_x\":0.05,\"rel_y\":0.05,\"rel_w\":0.9,\"rel_h\":0.9,\"wait_ms\":250}",
            "Tier 3: Zero-token pure-Rust PPM pixel-diff verification via grim",
        ),
        spec(
            "ui_batch",
            "{\"steps\":[{\"action\":\"pointer_tap\",\"args\":{...}}]}",
            "Executes multi-step tap/drag/scroll/hotkey macro with single HID device",
        ),
    ];
    if uses_blender {
        list.extend([
            spec(
                "start_rpc",
                "{\"blend_file\":\"...\"}",
                "Tier 0: Launches Blender + persistent bpy TCP server on 127.0.0.1:47291",
            ),
            spec(
                "scene_info",
                "{}",
                "Tier 0: Objects, cameras, scene, render engine JSON",
            ),
            spec(
                "run_bpy",
                "{\"code\":\"...\"}",
                "Tier 0: Runs arbitrary bpy Python in Blender main thread",
            ),
            spec(
                "import_reference",
                "{\"path\":\"...\",\"name\":\"Ref\"}",
                "Tier 0: Imports image empty plane into Blender scene",
            ),
            spec(
                "render_preview",
                "{\"output_path\":\"...\"}",
                "Tier 0: Renders scene PNG to Work surface",
            ),
        ]);
    }
    list
}

fn rust_raw_lit(s: &str) -> String {
    format!("r######\"{s}\"######")
}

#[allow(clippy::too_many_arguments)]
fn render_bridge_main_rs(
    slug: &str,
    name: &str,
    exec: &str,
    desktop_id: &str,
    wm_class: &str,
    is_electron: bool,
    uses_blender: bool,
    blender_py_path: &Path,
) -> String {
    let toks = split_desktop_exec_tokens(exec);
    let app_bin = toks.first().map(String::as_str).unwrap_or(exec);
    let b_str = |b: bool| if b { "true" } else { "false" };

    BRIDGE_MAIN_TEMPLATE
        .replace("__BRIDGE_SLUG_LIT__", &rust_raw_lit(slug))
        .replace("__APP_NAME_LIT__", &rust_raw_lit(name))
        .replace("__APP_EXEC_LIT__", &rust_raw_lit(exec))
        .replace("__APP_BIN_LIT__", &rust_raw_lit(app_bin))
        .replace("__DESKTOP_ID_LIT__", &rust_raw_lit(desktop_id))
        .replace("__WM_CLASS_LIT__", &rust_raw_lit(wm_class))
        .replace("__IS_ELECTRON_BOOL__", b_str(is_electron))
        .replace("__USES_BLENDER_BOOL__", b_str(uses_blender))
        .replace(
            "__BLENDER_PY_PATH_LIT__",
            &rust_raw_lit(&blender_py_path.to_string_lossy()),
        )
}

const BRIDGE_MAIN_TEMPLATE: &str = r########"// Auto-generated bulletproof pure-Rust PF App Bridge (4-tier hybrid controller)
// Tier 0: Direct RPC / D-Bus / CLI | Tier 1: Semantic AT-SPI (agent-desktop)
// Tier 2: Hyprland + Kernel /dev/uinput HID | Tier 3: Zero-token pure-Rust PPM pixel diff
#![allow(dead_code)]

use std::env;
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::os::unix::io::AsRawFd;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const BRIDGE_SLUG: &str = __BRIDGE_SLUG_LIT__;
const APP_NAME: &str = __APP_NAME_LIT__;
const APP_EXEC: &str = __APP_EXEC_LIT__;
const APP_BIN: &str = __APP_BIN_LIT__;
const DESKTOP_ID: &str = __DESKTOP_ID_LIT__;
const WM_CLASS: &str = __WM_CLASS_LIT__;
const IS_ELECTRON: bool = __IS_ELECTRON_BOOL__;
const USES_BLENDER_RPC: bool = __USES_BLENDER_BOOL__;
const BLENDER_PY_PATH: &str = __BLENDER_PY_PATH_LIT__;
const BLENDER_ADDR: &str = "127.0.0.1:47291";

unsafe extern "C" {
    fn ioctl(fd: i32, request: u64, ...) -> i32;
}

#[repr(C)]
struct InputEvent {
    tv_sec: i64,
    tv_usec: i64,
    kind: u16,
    code: u16,
    value: i32,
}

#[repr(C)]
struct UinputSetup {
    bustype: u16,
    vendor: u16,
    product: u16,
    version: u16,
    name: [u8; 80],
    ff_effects_max: u32,
}

const _: () = assert!(std::mem::size_of::<InputEvent>() == 24);
const _: () = assert!(std::mem::size_of::<UinputSetup>() == 92);

const EV_SYN: u16 = 0x00;
const EV_KEY: u16 = 0x01;
const EV_REL: u16 = 0x02;
const SYN_REPORT: u16 = 0x00;
const REL_X: u16 = 0x00;
const REL_Y: u16 = 0x01;
const REL_HWHEEL: u16 = 0x06;
const REL_WHEEL: u16 = 0x08;
const BTN_LEFT: u16 = 0x110;
const BTN_RIGHT: u16 = 0x111;
const BTN_MIDDLE: u16 = 0x112;

const UI_SET_EVBIT: u64 = 0x4004_5564;
const UI_SET_KEYBIT: u64 = 0x4004_5565;
const UI_SET_RELBIT: u64 = 0x4004_5566;
const UI_DEV_SETUP: u64 = 0x405c_5503;
const UI_DEV_CREATE: u64 = 0x5501;
const UI_DEV_DESTROY: u64 = 0x5502;

struct UinputHid {
    file: std::fs::File,
}

impl UinputHid {
    fn open() -> Result<Self, String> {
        let file = OpenOptions::new()
            .write(true)
            .open("/dev/uinput")
            .map_err(|e| format!("Cannot open /dev/uinput ({e}); physical fallback disabled"))?;
        let fd = file.as_raw_fd();
        // SAFETY: `fd` is an open `/dev/uinput` descriptor; ioctl codes & UinputSetup match x86_64 Linux ABI.
        unsafe {
            ioctl(fd, UI_SET_EVBIT, u64::from(EV_KEY));
            ioctl(fd, UI_SET_EVBIT, u64::from(EV_REL));
            for code in [BTN_LEFT, BTN_RIGHT, BTN_MIDDLE] {
                ioctl(fd, UI_SET_KEYBIT, u64::from(code));
            }
            for code in 1u64..=127u64 {
                ioctl(fd, UI_SET_KEYBIT, code);
            }
            for rel in [REL_X, REL_Y, REL_HWHEEL, REL_WHEEL] {
                ioctl(fd, UI_SET_RELBIT, u64::from(rel));
            }
            let mut setup = UinputSetup {
                bustype: 0x06,
                vendor: 0x1234,
                product: 0x5678,
                version: 1,
                name: [0; 80],
                ff_effects_max: 0,
            };
            let label = b"pf-bridge-hid";
            setup.name[..label.len()].copy_from_slice(label);
            if ioctl(fd, UI_DEV_SETUP, &setup as *const UinputSetup) < 0 {
                return Err("UI_DEV_SETUP ioctl failed".to_string());
            }
            if ioctl(fd, UI_DEV_CREATE) < 0 {
                return Err("UI_DEV_CREATE ioctl failed".to_string());
            }
        }
        std::thread::sleep(Duration::from_millis(85));
        Ok(Self { file })
    }

    fn emit(&mut self, kind: u16, code: u16, value: i32) {
        let ev = InputEvent {
            tv_sec: 0,
            tv_usec: 0,
            kind,
            code,
            value,
        };
        // SAFETY: `InputEvent` is `#[repr(C)]` 24-byte POD.
        let bytes = unsafe {
            std::slice::from_raw_parts((&ev as *const InputEvent).cast::<u8>(), std::mem::size_of::<InputEvent>())
        };
        let _ = self.file.write_all(bytes);
    }

    fn syn(&mut self) {
        self.emit(EV_SYN, SYN_REPORT, 0);
        let _ = self.file.flush();
    }

    fn click_btn(&mut self, btn: u16, count: u32, modifiers: &[u16]) {
        for &m in modifiers {
            self.emit(EV_KEY, m, 1);
        }
        if !modifiers.is_empty() {
            self.syn();
            std::thread::sleep(Duration::from_millis(12));
        }
        for idx in 0..count.max(1) {
            self.emit(EV_KEY, btn, 1);
            self.syn();
            std::thread::sleep(Duration::from_millis(24));
            self.emit(EV_KEY, btn, 0);
            self.syn();
            if idx + 1 < count {
                std::thread::sleep(Duration::from_millis(55));
            }
        }
        for &m in modifiers.iter().rev() {
            self.emit(EV_KEY, m, 0);
        }
        if !modifiers.is_empty() {
            self.syn();
        }
    }

    fn drag_rel(&mut self, btn: u16, dx: i32, dy: i32, steps: i32, duration_ms: u64, modifiers: &[u16]) {
        let total_steps = steps.clamp(4, 120);
        let step_ms = (duration_ms.max(40) / (total_steps as u64)).max(4);
        for &m in modifiers {
            self.emit(EV_KEY, m, 1);
        }
        self.emit(EV_KEY, btn, 1);
        self.syn();
        std::thread::sleep(Duration::from_millis(25));

        let mut sent_x = 0;
        let mut sent_y = 0;
        for i in 1..=total_steps {
            let target_x = (dx * i) / total_steps;
            let target_y = (dy * i) / total_steps;
            let rx = target_x - sent_x;
            let ry = target_y - sent_y;
            sent_x = target_x;
            sent_y = target_y;
            if rx != 0 {
                self.emit(EV_REL, REL_X, rx);
            }
            if ry != 0 {
                self.emit(EV_REL, REL_Y, ry);
            }
            self.syn();
            std::thread::sleep(Duration::from_millis(step_ms));
        }

        self.emit(EV_KEY, btn, 0);
        for &m in modifiers.iter().rev() {
            self.emit(EV_KEY, m, 0);
        }
        self.syn();
    }

    fn wheel(&mut self, dy: i32, dx: i32, modifiers: &[u16]) {
        for &m in modifiers {
            self.emit(EV_KEY, m, 1);
        }
        if !modifiers.is_empty() {
            self.syn();
        }
        if dy != 0 {
            let step = if dy > 0 { 1 } else { -1 };
            for _ in 0..dy.abs().min(30) {
                self.emit(EV_REL, REL_WHEEL, step);
                self.syn();
                std::thread::sleep(Duration::from_millis(18));
            }
        }
        if dx != 0 {
            let step = if dx > 0 { 1 } else { -1 };
            for _ in 0..dx.abs().min(30) {
                self.emit(EV_REL, REL_HWHEEL, step);
                self.syn();
                std::thread::sleep(Duration::from_millis(18));
            }
        }
        for &m in modifiers.iter().rev() {
            self.emit(EV_KEY, m, 0);
        }
        if !modifiers.is_empty() {
            self.syn();
        }
    }

    fn press_combo(&mut self, keys: &[u16]) {
        if keys.is_empty() {
            return;
        }
        for &k in &keys[..keys.len() - 1] {
            self.emit(EV_KEY, k, 1);
        }
        if keys.len() > 1 {
            self.syn();
            std::thread::sleep(Duration::from_millis(12));
        }
        let main_k = keys[keys.len() - 1];
        self.emit(EV_KEY, main_k, 1);
        self.syn();
        std::thread::sleep(Duration::from_millis(25));
        self.emit(EV_KEY, main_k, 0);
        for &k in keys[..keys.len() - 1].iter().rev() {
            self.emit(EV_KEY, k, 0);
        }
        self.syn();
    }
}

impl Drop for UinputHid {
    fn drop(&mut self) {
        let fd = self.file.as_raw_fd();
        // SAFETY: Valid descriptor owned by `self`.
        unsafe {
            ioctl(fd, UI_DEV_DESTROY);
        }
    }
}

fn map_keycode(token: &str) -> Option<u16> {
    match token.trim().to_ascii_lowercase().as_str() {
        "esc" | "escape" => Some(1),
        "1" => Some(2), "2" => Some(3), "3" => Some(4), "4" => Some(5), "5" => Some(6),
        "6" => Some(7), "7" => Some(8), "8" => Some(9), "9" => Some(10), "0" => Some(11),
        "minus" | "-" => Some(12), "equal" | "=" => Some(13),
        "backspace" | "back" => Some(14),
        "tab" => Some(15),
        "q" => Some(16), "w" => Some(17), "e" => Some(18), "r" => Some(19), "t" => Some(20),
        "y" => Some(21), "u" => Some(22), "i" => Some(23), "o" => Some(24), "p" => Some(25),
        "[" => Some(26), "]" => Some(27),
        "enter" | "return" => Some(28),
        "ctrl" | "control" | "lctrl" => Some(29),
        "a" => Some(30), "s" => Some(31), "d" => Some(32), "f" => Some(33), "g" => Some(34),
        "h" => Some(35), "j" => Some(36), "k" => Some(37), "l" => Some(38),
        ";" | "semicolon" => Some(39), "'" => Some(40), "`" => Some(41),
        "shift" | "lshift" => Some(42), "\\" => Some(43),
        "z" => Some(44), "x" => Some(45), "c" => Some(46), "v" => Some(47),
        "b" => Some(48), "n" => Some(49), "m" => Some(50),
        "," | "comma" => Some(51), "." | "period" => Some(52), "/" | "slash" => Some(53),
        "alt" | "lalt" => Some(56),
        "space" | " " => Some(57),
        "f1" => Some(59), "f2" => Some(60), "f3" => Some(61), "f4" => Some(62),
        "f5" => Some(63), "f6" => Some(64), "f7" => Some(65), "f8" => Some(66),
        "f9" => Some(67), "f10" => Some(68), "f11" => Some(87), "f12" => Some(88),
        "home" => Some(102), "up" => Some(103), "pageup" | "page_up" => Some(104),
        "left" => Some(105), "right" => Some(106), "end" => Some(107),
        "down" => Some(108), "pagedown" | "page_down" => Some(109),
        "insert" => Some(110), "delete" | "del" => Some(111),
        "super" | "meta" | "cmd" | "win" => Some(125),
        _ => None,
    }
}

fn parse_combo_codes(combo: &str) -> Vec<u16> {
    combo
        .split('+')
        .filter_map(|p| map_keycode(p.trim()))
        .collect()
}

fn json_esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn find_json_val_start<'a>(raw: &'a str, key: &str) -> Option<&'a str> {
    let pat = format!("\"{key}\"");
    let mut search = raw;
    while let Some(idx) = search.find(&pat) {
        let after_key = &search[idx + pat.len()..];
        let trimmed = after_key.trim_start();
        if let Some(after_colon) = trimmed.strip_prefix(':') {
            return Some(after_colon.trim_start());
        }
        search = &search[idx + pat.len()..];
    }
    None
}

fn extract_json_str(raw: &str, key: &str) -> Option<String> {
    let rest = find_json_val_start(raw, key)?;
    let mut chars = rest.chars();
    if chars.next()? != '"' {
        return None;
    }
    let mut out = String::new();
    let mut esc = false;
    for ch in chars {
        if esc {
            match ch {
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                '\\' => out.push('\\'),
                '"' => out.push('"'),
                other => out.push(other),
            }
            esc = false;
        } else if ch == '\\' {
            esc = true;
        } else if ch == '"' {
            return Some(out);
        } else {
            out.push(ch);
        }
    }
    None
}

fn extract_json_f64(raw: &str, key: &str) -> Option<f64> {
    let rest = find_json_val_start(raw, key)?;
    let token: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || matches!(c, '-' | '+' | '.' | 'e' | 'E'))
        .collect();
    if token.is_empty() {
        None
    } else {
        token.parse::<f64>().ok()
    }
}

fn extract_json_i64(raw: &str, key: &str) -> Option<i64> {
    extract_json_f64(raw, key).map(|v| v.round() as i64)
}

fn extract_json_bool(raw: &str, key: &str) -> Option<bool> {
    let rest = find_json_val_start(raw, key)?;
    if rest.starts_with("true") {
        Some(true)
    } else if rest.starts_with("false") {
        Some(false)
    } else {
        None
    }
}

fn extract_json_bracketed_slice<'a>(raw: &'a str, key: &str, open: char, close: char) -> Option<&'a str> {
    let rest = find_json_val_start(raw, key)?;
    if !rest.starts_with(open) {
        return None;
    }
    let mut depth = 0usize;
    let mut in_str = false;
    let mut esc = false;
    for (i, ch) in rest.char_indices() {
        if in_str {
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            c if c == open => depth += 1,
            c if c == close => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(&rest[..=i]);
                }
            }
            _ => {}
        }
    }
    None
}

fn split_json_objects(arr_json: &str) -> Vec<&str> {
    let mut objs = Vec::new();
    let mut depth = 0usize;
    let mut obj_start = None;
    let mut in_str = false;
    let mut esc = false;
    for (i, ch) in arr_json.char_indices() {
        if in_str {
            if esc {
                esc = false;
            } else if ch == '\\' {
                esc = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => {
                if depth == 0 {
                    obj_start = Some(i);
                }
                depth += 1;
            }
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0
                    && let Some(start) = obj_start.take()
                {
                    objs.push(&arr_json[start..=i]);
                }
            }
            _ => {}
        }
    }
    objs
}

fn split_json_str_array(arr_json: &str) -> Vec<String> {
    let mut items = Vec::new();
    let mut chars = arr_json.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '"' {
            let mut s = String::new();
            let mut esc = false;
            for c in chars.by_ref() {
                if esc {
                    s.push(c);
                    esc = false;
                } else if c == '\\' {
                    esc = true;
                } else if c == '"' {
                    break;
                } else {
                    s.push(c);
                }
            }
            items.push(s);
        }
    }
    items
}

fn parse_two_i64_array(raw: &str, key: &str) -> Option<(i64, i64)> {
    let slice = extract_json_bracketed_slice(raw, key, '[', ']')?;
    let inner = slice.trim_start_matches('[').trim_end_matches(']');
    let mut nums = inner.split(',').filter_map(|p| p.trim().parse::<i64>().ok());
    Some((nums.next()?, nums.next()?))
}

fn split_shell_words(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_single = false;
    let mut in_double = false;
    let mut esc = false;
    for ch in raw.chars() {
        if esc {
            cur.push(ch);
            esc = false;
            continue;
        }
        match ch {
            '\\' if !in_single => esc = true,
            '\'' if !in_double => in_single = !in_single,
            '"' if !in_single => in_double = !in_double,
            c if c.is_whitespace() && !in_single && !in_double => {
                if !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                }
            }
            c => cur.push(c),
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

#[derive(Clone)]
struct HyprWin {
    address: String,
    class: String,
    initial_class: String,
    title: String,
    pid: i64,
    x: i64,
    y: i64,
    w: i64,
    h: i64,
    workspace_id: i64,
}

fn candidate_hints() -> Vec<String> {
    let mut list = Vec::new();
    for raw in [
        WM_CLASS,
        Path::new(APP_BIN).file_stem().and_then(|s| s.to_str()).unwrap_or(""),
        BRIDGE_SLUG,
        APP_NAME,
    ] {
        let low = raw.trim().to_ascii_lowercase();
        if low.is_empty() || matches!(low.as_str(), "env" | "sh" | "bash" | "flatpak" | "gtk-launch") {
            continue;
        }
        if !list.contains(&low) {
            list.push(low);
        }
    }
    if list.is_empty() {
        list.push(BRIDGE_SLUG.to_ascii_lowercase());
    }
    list
}

fn find_target_window() -> Option<HyprWin> {
    let out = Command::new("hyprctl").args(["clients", "-j"]).output().ok()?;
    let raw = String::from_utf8_lossy(&out.stdout);
    let hints = candidate_hints();
    let mut best: Option<(usize, HyprWin)> = None;

    for obj in split_json_objects(&raw) {
        let class = extract_json_str(obj, "class").unwrap_or_default();
        let initial_class = extract_json_str(obj, "initialClass").unwrap_or_default();
        let title = extract_json_str(obj, "title").unwrap_or_default();
        let address = extract_json_str(obj, "address").unwrap_or_default();
        let pid = extract_json_i64(obj, "pid").unwrap_or(0);
        let (x, y) = parse_two_i64_array(obj, "at").unwrap_or((0, 0));
        let (w, h) = parse_two_i64_array(obj, "size").unwrap_or((0, 0));
        let workspace_id = extract_json_bracketed_slice(obj, "workspace", '{', '}')
            .and_then(|ws| extract_json_i64(ws, "id"))
            .unwrap_or(0);

        let cl = class.to_ascii_lowercase();
        let icl = initial_class.to_ascii_lowercase();
        let tl = title.to_ascii_lowercase();

        for (idx, h_str) in hints.iter().enumerate() {
            if cl.contains(h_str) || icl.contains(h_str) || tl.contains(h_str) {
                let win = HyprWin {
                    address,
                    class,
                    initial_class,
                    title,
                    pid,
                    x,
                    y,
                    w,
                    h,
                    workspace_id,
                };
                if best.as_ref().is_none_or(|(b_idx, _)| idx < *b_idx) {
                    best = Some((idx, win));
                }
                break;
            }
        }
    }
    best.map(|(_, w)| w)
}

fn resolve_atspi_target() -> (Option<String>, String) {
    let hypr = find_target_window();
    if let Ok(out) = Command::new("agent-desktop").arg("list-windows").output() {
        let raw = String::from_utf8_lossy(&out.stdout);
        let hints = candidate_hints();
        for obj in split_json_objects(&raw) {
            let wid = extract_json_str(obj, "id").unwrap_or_default();
            let app_name = extract_json_str(obj, "app_name").unwrap_or_default();
            let title = extract_json_str(obj, "title").unwrap_or_default();
            let pid = extract_json_i64(obj, "pid").unwrap_or(-1);

            if let Some(hw) = hypr.as_ref()
                && hw.pid > 0
                && pid == hw.pid
                && !wid.is_empty()
            {
                return (Some(wid), app_name);
            }
            let al = app_name.to_ascii_lowercase();
            let tl = title.to_ascii_lowercase();
            if hints.iter().any(|h| al.contains(h) || tl.contains(h)) && !wid.is_empty() {
                return (Some(wid), app_name);
            }
        }
    }
    let fallback_hint = hypr
        .map(|w| if w.class.is_empty() { w.title } else { w.class })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| candidate_hints().into_iter().next().unwrap_or_else(|| BRIDGE_SLUG.to_string()));
    (None, fallback_hint)
}

fn append_atspi_scope(cmd: &mut Command, wid: Option<&str>, app_hint: &str) {
    if let Some(id) = wid {
        cmd.args(["--window-id", id]);
    } else if !app_hint.is_empty() {
        cmd.args(["--app", app_hint]);
    }
}

fn focus_target_window() -> Result<(), String> {
    if let Some(win) = find_target_window()
        && !win.address.is_empty()
    {
        let clean_addr: String = win
            .address
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, 'x' | ':' | '-'))
            .collect();
        let target = if clean_addr.starts_with("address:") {
            clean_addr
        } else {
            format!("address:{clean_addr}")
        };
        let lua_out = Command::new("hyprctl")
            .args([
                "eval",
                &format!("hl.dispatch(hl.dsp.focus({{ window = \"{target}\" }}))"),
            ])
            .output();
        if let Ok(out) = lua_out
            && out.status.success()
            && !String::from_utf8_lossy(&out.stdout).contains("error:")
            && !String::from_utf8_lossy(&out.stdout).contains("warning:")
        {
            std::thread::sleep(Duration::from_millis(60));
            return Ok(());
        }
        let out = Command::new("hyprctl")
            .args(["dispatch", "focuswindow", &target])
            .output()
            .map_err(|e| format!("hyprctl focuswindow failed: {e}"))?;
        if out.status.success() {
            std::thread::sleep(Duration::from_millis(60));
            return Ok(());
        }
    }
    let (wid, hint) = resolve_atspi_target();
    let mut cmd = Command::new("agent-desktop");
    cmd.arg("focus-window");
    append_atspi_scope(&mut cmd, wid.as_deref(), &hint);
    let out = cmd
        .output()
        .map_err(|e| format!("focus failed: {e}"))?;
    if out.status.success() {
        std::thread::sleep(Duration::from_millis(60));
        Ok(())
    } else {
        Err(format!("No running window matched for {APP_NAME}"))
    }
}

fn resolve_abs_xy(args: &str, rx_key: &str, ry_key: &str, ax_key: &str, ay_key: &str) -> Result<(i64, i64), String> {
    let rel_flag = extract_json_bool(args, "rel");
    let rx = extract_json_f64(args, rx_key);
    let ry = extract_json_f64(args, ry_key);
    if let (Some(fx), Some(fy)) = (rx, ry) {
        if rel_flag != Some(false) {
            let win = find_target_window()
                .ok_or_else(|| format!("Window not found on Hyprland to resolve {rx_key}/{ry_key}"))?;
            let px = win.x + (fx.clamp(0.0, 1.0) * (win.w.max(1) as f64)).round() as i64;
            let py = win.y + (fy.clamp(0.0, 1.0) * (win.h.max(1) as f64)).round() as i64;
            return Ok((px, py));
        }
        return Ok((fx.round() as i64, fy.round() as i64));
    }
    let ax = extract_json_i64(args, ax_key);
    let ay = extract_json_i64(args, ay_key);
    match (ax, ay) {
        (Some(x), Some(y)) => Ok((x, y)),
        _ => Err(format!("Missing {rx_key}/{ry_key} or {ax_key}/{ay_key}")),
    }
}

fn parse_ppm_p6(bytes: &[u8]) -> Result<(usize, usize, &[u8]), String> {
    let mut i = 0usize;
    let n = bytes.len();
    let mut tokens = Vec::with_capacity(4);
    while tokens.len() < 4 && i < n {
        while i < n && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i < n && bytes[i] == b'#' {
            while i < n && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        let start = i;
        while i < n && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i > start {
            tokens.push(&bytes[start..i]);
        }
    }
    if tokens.len() < 4 || tokens[0] != b"P6" {
        return Err("Invalid PPM P6 stream from grim".to_string());
    }
    if i < n && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    let w: usize = std::str::from_utf8(tokens[1]).ok().and_then(|s| s.parse().ok()).ok_or("Bad PPM width")?;
    let h: usize = std::str::from_utf8(tokens[2]).ok().and_then(|s| s.parse().ok()).ok_or("Bad PPM height")?;
    let expected = w.saturating_mul(h).saturating_mul(3);
    if bytes.len().saturating_sub(i) < expected {
        return Err("Truncated PPM pixel payload".to_string());
    }
    Ok((w, h, &bytes[i..i + expected]))
}

fn capture_ppm_region(geom: Option<&str>) -> Result<Vec<u8>, String> {
    let mut cmd = Command::new("grim");
    cmd.args(["-t", "ppm"]);
    if let Some(g) = geom {
        cmd.args(["-g", g]);
    }
    cmd.arg("-");
    let out = cmd.output().map_err(|e| format!("grim failed: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    Ok(out.stdout)
}

fn fnv1a_64(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in data.iter().step_by(3) {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

fn compare_ppm_buffers(before: &[u8], after: &[u8], threshold_pct: f64) -> Result<(bool, f64, usize, usize, u64, u64), String> {
    let (bw, bh, bp) = parse_ppm_p6(before)?;
    let (aw, ah, ap) = parse_ppm_p6(after)?;
    if bw != aw || bh != ah {
        return Ok((true, 100.0, bw * bh, bw * bh, fnv1a_64(bp), fnv1a_64(ap)));
    }
    let total = bw * bh;
    let mut diff_pixels = 0usize;
    for idx in 0..total {
        let base = idx * 3;
        let dr = bp[base].abs_diff(ap[base]) as u16;
        let dg = bp[base + 1].abs_diff(ap[base + 1]) as u16;
        let db = bp[base + 2].abs_diff(ap[base + 2]) as u16;
        if dr + dg + db > 24 {
            diff_pixels += 1;
        }
    }
    let pct = if total == 0 {
        0.0
    } else {
        (diff_pixels as f64) * 100.0 / (total as f64)
    };
    Ok((pct >= threshold_pct, pct, diff_pixels, total, fnv1a_64(bp), fnv1a_64(ap)))
}

fn resolve_region_geom(args: &str) -> Result<String, String> {
    let win = find_target_window().ok_or_else(|| format!("Window not found on Hyprland for {APP_NAME}"))?;
    let rx = extract_json_f64(args, "rel_x").unwrap_or(0.0).clamp(0.0, 0.99);
    let ry = extract_json_f64(args, "rel_y").unwrap_or(0.0).clamp(0.0, 0.99);
    let rw = extract_json_f64(args, "rel_w").unwrap_or(1.0 - rx).clamp(0.02, 1.0 - rx);
    let rh = extract_json_f64(args, "rel_h").unwrap_or(1.0 - ry).clamp(0.02, 1.0 - ry);
    let gx = win.x + ((rx * win.w.max(1) as f64).round() as i64);
    let gy = win.y + ((ry * win.h.max(1) as f64).round() as i64);
    let gw = ((rw * win.w.max(1) as f64).round() as i64).max(16);
    let gh = ((rh * win.h.max(1) as f64).round() as i64).max(16);
    Ok(format!("{gx},{gy} {gw}x{gh}"))
}

fn print_manifest() {
    let mut actions = vec![
        r#"{"name":"probe","inputs":"{}","expected_output":"Profiles Hyprland, D-Bus, AT-SPI skeleton, and CLI"}"#,
        r#"{"name":"launch","inputs":"{\"args\":\"...\",\"a11y\":true}","expected_output":"Launches full app command"}"#,
        r#"{"name":"status","inputs":"{}","expected_output":"Live Hyprland window bounds & RPC status"}"#,
        r#"{"name":"focus","inputs":"{}","expected_output":"Focuses window on Hyprland"}"#,
        r#"{"name":"screenshot","inputs":"{\"output_path\":\"...\"}","expected_output":"Window PNG surfaced to Work surface"}"#,
        r#"{"name":"cli_run","inputs":"{\"args\":\"...\"}","expected_output":"Executes CLI command"}"#,
        r#"{"name":"dbus_call","inputs":"{\"dest\":\"...\",\"path\":\"...\",\"method\":\"...\"}","expected_output":"Calls session D-Bus method"}"#,
        r#"{"name":"ui_skeleton","inputs":"{}","expected_output":"Shallow AT-SPI skeleton tree"}"#,
        r#"{"name":"ui_tree","inputs":"{\"root\":\"@ref\",\"include_bounds\":true}","expected_output":"AT-SPI interactive elements"}"#,
        r#"{"name":"ui_click","inputs":"{\"name\":\"...\",\"role\":\"button\"}","expected_output":"Semantic AT-SPI click"}"#,
        r#"{"name":"ui_type","inputs":"{\"name\":\"...\",\"text\":\"...\"}","expected_output":"Sets UI input value"}"#,
        r#"{"name":"ui_wait","inputs":"{\"kind\":\"window|element|text|ms\",\"value\":\"...\",\"timeout_ms\":5000}","expected_output":"Waits deterministically"}"#,
        r#"{"name":"press_key","inputs":"{\"combo\":\"ctrl+s\"}","expected_output":"Kernel uinput Wayland hotkey"}"#,
        r#"{"name":"type_text","inputs":"{\"text\":\"...\"}","expected_output":"Wayland clipboard paste"}"#,
        r#"{"name":"pointer_tap","inputs":"{\"rel_x\":0.5,\"rel_y\":0.5,\"button\":\"left\",\"count\":1,\"verify_diff\":true}","expected_output":"Hyprland + kernel tap"}"#,
        r#"{"name":"pointer_drag","inputs":"{\"from_x\":0.5,\"from_y\":0.5,\"to_x\":0.7,\"to_y\":0.4,\"verify_diff\":true}","expected_output":"Kernel uinput interpolated drag"}"#,
        r#"{"name":"pointer_scroll","inputs":"{\"rel_x\":0.5,\"rel_y\":0.5,\"dy\":-3}","expected_output":"Kernel uinput wheel scroll"}"#,
        r#"{"name":"pixel_check","inputs":"{\"rel_x\":0.05,\"rel_y\":0.05,\"rel_w\":0.9,\"rel_h\":0.9,\"wait_ms\":250}","expected_output":"Pure-Rust CPU pixel delta check"}"#,
        r#"{"name":"ui_batch","inputs":"{\"steps\":[{\"action\":\"pointer_tap\",\"args\":{}}]}","expected_output":"Multi-step macro with shared HID"}"#,
    ];
    if USES_BLENDER_RPC {
        actions.extend([
            r#"{"name":"start_rpc","inputs":"{\"blend_file\":\"...\"}","expected_output":"Starts Blender + bpy TCP server"}"#,
            r#"{"name":"scene_info","inputs":"{}","expected_output":"Objects/cameras/render info"}"#,
            r#"{"name":"run_bpy","inputs":"{\"code\":\"...\"}","expected_output":"Runs bpy Python in Blender"}"#,
            r#"{"name":"import_reference","inputs":"{\"path\":\"...\",\"name\":\"Ref\"}","expected_output":"Imports image empty in scene"}"#,
            r#"{"name":"render_preview","inputs":"{\"output_path\":\"...\"}","expected_output":"Renders PNG to output_path"}"#,
        ]);
    }
    println!(
        "{{\"slug\":{},\"name\":{},\"exec\":{},\"desktop_id\":{},\"wm_class\":{},\"is_electron\":{},\"uses_blender_rpc\":{},\"actions\":[{}]}}",
        json_esc(BRIDGE_SLUG),
        json_esc(APP_NAME),
        json_esc(APP_EXEC),
        json_esc(DESKTOP_ID),
        json_esc(WM_CLASS),
        IS_ELECTRON,
        USES_BLENDER_RPC,
        actions.join(",")
    );
}

fn cmd_ok(summary: &str, data_raw_json: Option<&str>, artifact_path: Option<&str>) {
    let data = data_raw_json.unwrap_or("null");
    let art = artifact_path.map(json_esc).unwrap_or_else(|| "null".to_string());
    println!(
        "{{\"ok\":true,\"bridge\":{},\"summary\":{},\"artifact_path\":{art},\"data\":{data}}}",
        json_esc(BRIDGE_SLUG),
        json_esc(summary),
    );
}

fn cmd_err(err: &str) -> i32 {
    println!(
        "{{\"ok\":false,\"bridge\":{},\"error\":{}}}",
        json_esc(BRIDGE_SLUG),
        json_esc(err),
    );
    1
}

fn blender_rpc_call(payload_json: &str) -> Result<String, String> {
    let mut stream = TcpStream::connect(BLENDER_ADDR)
        .map_err(|e| format!("Blender RPC not running on {BLENDER_ADDR} (run start_rpc first): {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    stream
        .write_all(payload_json.as_bytes())
        .and_then(|_| stream.write_all(b"\n"))
        .and_then(|_| stream.flush())
        .map_err(|e| format!("Write to Blender RPC failed: {e}"))?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader
        .read_line(&mut line)
        .map_err(|e| format!("Read from Blender RPC failed: {e}"))?;
    Ok(line.trim().to_string())
}

fn movecursor_hypr(x: i64, y: i64) -> Result<(), String> {
    let lua_out = Command::new("hyprctl")
        .args([
            "eval",
            &format!("hl.dispatch(hl.dsp.cursor.move({{ x = {x}, y = {y} }}))"),
        ])
        .output();
    if let Ok(out) = lua_out
        && out.status.success()
        && !String::from_utf8_lossy(&out.stdout).contains("error:")
    {
        std::thread::sleep(Duration::from_millis(20));
        return Ok(());
    }
    let out = Command::new("hyprctl")
        .args(["dispatch", "movecursor", &x.to_string(), &y.to_string()])
        .output()
        .map_err(|e| format!("hyprctl movecursor failed: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stdout).into_owned());
    }
    std::thread::sleep(Duration::from_millis(20));
    Ok(())
}

fn parse_mods(raw: &str) -> Vec<u16> {
    raw.split(|c: char| c == '+' || c == ',' || c.is_whitespace())
        .filter_map(|t| {
            let low = t.trim().to_ascii_lowercase();
            match low.as_str() {
                "ctrl" | "control" | "shift" | "alt" | "super" | "meta" | "cmd" => map_keycode(&low),
                _ => None,
            }
        })
        .collect()
}

fn run_action(action: &str, args: &str, shared_hid: &mut Option<UinputHid>) -> i32 {
    match action {
        "probe" => {
            let win = find_target_window();
            let hints = candidate_hints();
            let dbus_matches: Vec<String> = Command::new("gdbus")
                .args([
                    "call",
                    "--session",
                    "--dest",
                    "org.freedesktop.DBus",
                    "--object-path",
                    "/org/freedesktop/DBus",
                    "--method",
                    "org.freedesktop.DBus.ListNames",
                ])
                .output()
                .ok()
                .map(|o| {
                    let s = String::from_utf8_lossy(&o.stdout);
                    s.split('\'')
                        .filter(|tok| {
                            let tl = tok.to_ascii_lowercase();
                            !tok.starts_with(':') && hints.iter().any(|h| tl.contains(h))
                        })
                        .take(8)
                        .map(ToString::to_string)
                        .collect()
                })
                .unwrap_or_default();

            let (wid, app_hint) = resolve_atspi_target();
            let mut atspi_cmd = Command::new("agent-desktop");
            atspi_cmd.args(["snapshot", "--skeleton", "-i", "--compact", "--timeout-ms", "1500"]);
            append_atspi_scope(&mut atspi_cmd, wid.as_deref(), &app_hint);
            let atspi_out = atspi_cmd.output().ok();
            let atspi_ok = atspi_out.as_ref().is_some_and(|o| o.status.success());
            let atspi_refs = atspi_out
                .as_ref()
                .and_then(|o| extract_json_i64(&String::from_utf8_lossy(&o.stdout), "ref_count"))
                .unwrap_or(0);

            let uinput_ready = Path::new("/dev/uinput").exists();
            let rpc_alive = if USES_BLENDER_RPC {
                blender_rpc_call(r#"{"op":"ping"}"#).is_ok()
            } else {
                false
            };

            let win_json = match &win {
                Some(w) => format!(
                    "{{\"class\":{},\"title\":{},\"pid\":{},\"x\":{},\"y\":{},\"w\":{},\"h\":{},\"workspace\":{}}}",
                    json_esc(&w.class),
                    json_esc(&w.title),
                    w.pid,
                    w.x,
                    w.y,
                    w.w,
                    w.h,
                    w.workspace_id
                ),
                None => "null".to_string(),
            };
            let dbus_json: Vec<String> = dbus_matches.iter().map(|d| json_esc(d)).collect();
            let body = format!(
                "{{\"running\":{},\"window\":{},\"atspi_ok\":{},\"atspi_skeleton_refs\":{},\"dbus_services\":[{}],\"uinput_hid_ready\":{},\"is_electron\":{},\"blender_rpc_alive\":{}}}",
                win.is_some(),
                win_json,
                atspi_ok,
                atspi_refs,
                dbus_json.join(","),
                uinput_ready,
                IS_ELECTRON,
                rpc_alive
            );
            cmd_ok(
                &format!("Probed {APP_NAME} capabilities (win={}, atspi={atspi_ok}, refs={atspi_refs}, uinput={uinput_ready})", win.is_some()),
                Some(&body),
                None,
            );
            0
        }
        "launch" => {
            let mut toks = split_shell_words(APP_EXEC);
            if toks.is_empty() {
                return cmd_err("Empty APP_EXEC");
            }
            let bin = toks.remove(0);
            let a11y = extract_json_bool(args, "a11y").unwrap_or(IS_ELECTRON);
            let extra = extract_json_str(args, "args").unwrap_or_default();
            let mut cmd = Command::new(&bin);
            cmd.args(&toks);
            if a11y && IS_ELECTRON && !toks.iter().any(|t| t == "--force-renderer-accessibility") {
                cmd.arg("--force-renderer-accessibility");
            }
            if !extra.is_empty() {
                cmd.args(split_shell_words(&extra));
            }
            match cmd
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                Ok(ch) => {
                    cmd_ok(&format!("Launched {APP_NAME} (pid {})", ch.id()), None, None);
                    0
                }
                Err(e) => cmd_err(&format!("Launch failed ({bin}): {e}")),
            }
        }
        "status" => {
            let win = find_target_window();
            let rpc_alive = if USES_BLENDER_RPC {
                blender_rpc_call(r#"{"op":"ping"}"#).is_ok()
            } else {
                false
            };
            let body = match &win {
                Some(w) => format!(
                    "{{\"running\":true,\"class\":{},\"title\":{},\"pid\":{},\"x\":{},\"y\":{},\"w\":{},\"h\":{},\"workspace\":{},\"blender_rpc_alive\":{rpc_alive}}}",
                    json_esc(&w.class),
                    json_esc(&w.title),
                    w.pid,
                    w.x,
                    w.y,
                    w.w,
                    w.h,
                    w.workspace_id
                ),
                None => format!("{{\"running\":false,\"blender_rpc_alive\":{rpc_alive}}}"),
            };
            cmd_ok(
                &format!("{APP_NAME} status (running={}, rpc={rpc_alive})", win.is_some()),
                Some(&body),
                None,
            );
            0
        }
        "focus" => match focus_target_window() {
            Ok(()) => {
                cmd_ok(&format!("Focused {APP_NAME}"), None, None);
                0
            }
            Err(e) => cmd_err(&e),
        },
        "screenshot" => {
            let out_path = extract_json_str(args, "output_path").unwrap_or_else(|| {
                format!("/tmp/pf-bridge-{BRIDGE_SLUG}-{}.png", std::process::id())
            });
            if let Some(w) = find_target_window()
                && w.w > 8
                && w.h > 8
            {
                let geom = format!("{},{} {}x{}", w.x, w.y, w.w, w.h);
                if let Ok(o) = Command::new("grim").args(["-g", &geom, &out_path]).output()
                    && o.status.success()
                    && Path::new(&out_path).exists()
                {
                    cmd_ok(&format!("Captured {APP_NAME} window ({geom})"), None, Some(&out_path));
                    return 0;
                }
            }
            let (wid, hint) = resolve_atspi_target();
            let mut cmd = Command::new("agent-desktop");
            cmd.arg("screenshot");
            append_atspi_scope(&mut cmd, wid.as_deref(), &hint);
            cmd.arg(&out_path);
            match cmd.output() {
                Ok(o) if o.status.success() && Path::new(&out_path).exists() => {
                    cmd_ok(&format!("Captured {APP_NAME} screenshot"), None, Some(&out_path));
                    0
                }
                Ok(o) => cmd_err(&format!(
                    "Screenshot failed: {} {}",
                    String::from_utf8_lossy(&o.stdout),
                    String::from_utf8_lossy(&o.stderr)
                )),
                Err(e) => cmd_err(&format!("Screenshot command failed: {e}")),
            }
        }
        "ui_skeleton" => {
            let (wid, hint) = resolve_atspi_target();
            let mut cmd = Command::new("agent-desktop");
            cmd.args(["snapshot", "--skeleton", "-i", "--compact"]);
            append_atspi_scope(&mut cmd, wid.as_deref(), &hint);
            match cmd.output() {
                Ok(o) if o.status.success() => {
                    let raw = String::from_utf8_lossy(&o.stdout).into_owned();
                    cmd_ok(&format!("Captured {APP_NAME} AT-SPI skeleton"), Some(raw.trim()), None);
                    0
                }
                Ok(o) => cmd_err(&String::from_utf8_lossy(&o.stdout)),
                Err(e) => cmd_err(&format!("ui_skeleton failed: {e}")),
            }
        }
        "ui_tree" => {
            let root_ref = extract_json_str(args, "root").unwrap_or_default();
            let include_bounds = extract_json_bool(args, "include_bounds").unwrap_or(true);
            let interactive = extract_json_bool(args, "interactive").unwrap_or(true);
            let mut cmd = Command::new("agent-desktop");
            cmd.arg("snapshot");
            if interactive {
                cmd.arg("-i");
            }
            cmd.arg("--compact");
            if include_bounds {
                cmd.arg("--include-bounds");
            }
            if !root_ref.is_empty() {
                cmd.args(["--root", &root_ref]);
            } else {
                let (wid, hint) = resolve_atspi_target();
                append_atspi_scope(&mut cmd, wid.as_deref(), &hint);
            }
            match cmd.output() {
                Ok(o) if o.status.success() => {
                    let raw = String::from_utf8_lossy(&o.stdout).into_owned();
                    cmd_ok(&format!("Captured {APP_NAME} AT-SPI UI tree"), Some(raw.trim()), None);
                    0
                }
                Ok(o) => cmd_err(&String::from_utf8_lossy(&o.stdout)),
                Err(e) => cmd_err(&format!("agent-desktop snapshot failed: {e}")),
            }
        }
        "ui_click" => {
            let target_name = extract_json_str(args, "name").unwrap_or_default();
            let role = extract_json_str(args, "role");
            if target_name.is_empty() {
                return cmd_err("Missing 'name' field in args");
            }
            let (wid, hint) = resolve_atspi_target();
            let mut find_cmd = Command::new("agent-desktop");
            find_cmd.arg("find");
            append_atspi_scope(&mut find_cmd, wid.as_deref(), &hint);
            if let Some(r) = role.as_deref().filter(|s| !s.is_empty()) {
                find_cmd.args(["--role", r]);
            }
            find_cmd.args(["--name", &target_name]);
            let Ok(fo) = find_cmd.output() else {
                return cmd_err("agent-desktop find failed");
            };
            let txt = String::from_utf8_lossy(&fo.stdout);
            let Some(ref_id) = extract_json_str(&txt, "ref_id") else {
                return cmd_err(&format!("No UI element matching '{target_name}'"));
            };
            match Command::new("agent-desktop").args(["click", &ref_id]).output() {
                Ok(co) if co.status.success() => {
                    cmd_ok(&format!("Clicked '{target_name}'"), None, None);
                    0
                }
                Ok(co) => cmd_err(&String::from_utf8_lossy(&co.stdout)),
                Err(e) => cmd_err(&format!("Click failed: {e}")),
            }
        }
        "ui_type" => {
            let target_name = extract_json_str(args, "name").unwrap_or_default();
            let text = extract_json_str(args, "text").unwrap_or_default();
            if target_name.is_empty() {
                return cmd_err("Missing 'name'");
            }
            let (wid, hint) = resolve_atspi_target();
            let mut find_cmd = Command::new("agent-desktop");
            find_cmd.args(["find", "--role", "textfield", "--name", &target_name]);
            append_atspi_scope(&mut find_cmd, wid.as_deref(), &hint);
            let Ok(fo) = find_cmd.output() else {
                return cmd_err("agent-desktop find failed");
            };
            let txt = String::from_utf8_lossy(&fo.stdout);
            let Some(ref_id) = extract_json_str(&txt, "ref_id") else {
                return cmd_err(&format!("No textfield matching '{target_name}'"));
            };
            match Command::new("agent-desktop").args(["set-value", &ref_id, &text]).output() {
                Ok(so) if so.status.success() => {
                    cmd_ok(&format!("Typed into '{target_name}'"), None, None);
                    0
                }
                _ => match Command::new("agent-desktop").args(["type", &ref_id, &text]).output() {
                    Ok(to) if to.status.success() => {
                        cmd_ok(&format!("Typed via AT-SPI type into '{target_name}'"), None, None);
                        0
                    }
                    Ok(to) => cmd_err(&String::from_utf8_lossy(&to.stdout)),
                    Err(e) => cmd_err(&format!("ui_type failed: {e}")),
                },
            }
        }
        "ui_wait" => {
            let kind = extract_json_str(args, "kind").unwrap_or_else(|| "window".to_string());
            let val = extract_json_str(args, "value").unwrap_or_default();
            let timeout = extract_json_i64(args, "timeout_ms").unwrap_or(5000).clamp(100, 60000);
            let (wid, hint) = resolve_atspi_target();
            let mut cmd = Command::new("agent-desktop");
            cmd.arg("wait");
            append_atspi_scope(&mut cmd, wid.as_deref(), &hint);
            cmd.args(["--timeout", &timeout.to_string()]);
            match kind.as_str() {
                "ms" => {
                    let ms = val.parse::<u64>().unwrap_or(timeout as u64).min(60000);
                    std::thread::sleep(Duration::from_millis(ms));
                    cmd_ok(&format!("Waited {ms}ms"), None, None);
                    return 0;
                }
                "text" => {
                    cmd.args(["--text", &val]);
                }
                "element" => {
                    cmd.args(["--element", &val]);
                }
                _ => {
                    let wval = if val.is_empty() { hint.as_str() } else { val.as_str() };
                    cmd.args(["--window", wval]);
                }
            }
            match cmd.output() {
                Ok(o) if o.status.success() => {
                    cmd_ok("Wait condition satisfied", Some(String::from_utf8_lossy(&o.stdout).trim()), None);
                    0
                }
                Ok(o) => cmd_err(&String::from_utf8_lossy(&o.stdout)),
                Err(e) => cmd_err(&format!("ui_wait failed: {e}")),
            }
        }
        "press_key" => {
            let combo = extract_json_str(args, "combo").unwrap_or_default();
            if combo.is_empty() {
                return cmd_err("Missing 'combo'");
            }
            if extract_json_bool(args, "focus").unwrap_or(true) {
                let _ = focus_target_window();
            }
            let codes = parse_combo_codes(&combo);
            if !codes.is_empty() {
                if shared_hid.is_none() {
                    if let Ok(h) = UinputHid::open() {
                        *shared_hid = Some(h);
                    }
                }
                if let Some(hid) = shared_hid.as_mut() {
                    hid.press_combo(&codes);
                    cmd_ok(&format!("Pressed {combo} via kernel uinput"), None, None);
                    return 0;
                }
            }
            match Command::new("agent-desktop").args(["press", &combo]).output() {
                Ok(o) if o.status.success() => {
                    cmd_ok(&format!("Pressed {combo}"), None, None);
                    0
                }
                Ok(o) => cmd_err(&String::from_utf8_lossy(&o.stdout)),
                Err(e) => cmd_err(&format!("press failed: {e}")),
            }
        }
        "type_text" => {
            let text = extract_json_str(args, "text").unwrap_or_default();
            if text.is_empty() {
                return cmd_err("Missing 'text'");
            }
            let _ = focus_target_window();
            if Command::new("wl-copy").arg(&text).status().is_ok_and(|s| s.success()) {
                if shared_hid.is_none() {
                    if let Ok(h) = UinputHid::open() {
                        *shared_hid = Some(h);
                    }
                }
                if let Some(hid) = shared_hid.as_mut() {
                    hid.press_combo(&parse_combo_codes("ctrl+v"));
                    cmd_ok(&format!("Pasted {} chars via wl-copy + ctrl+v", text.len()), None, None);
                    return 0;
                }
            }
            cmd_err("Clipboard paste failed (check wl-copy and /dev/uinput)")
        }
        "pointer_tap" => {
            let _ = focus_target_window();
            let (px, py) = match resolve_abs_xy(args, "rel_x", "rel_y", "x", "y") {
                Ok(xy) => xy,
                Err(e) => return cmd_err(&e),
            };
            let button = match extract_json_str(args, "button").unwrap_or_else(|| "left".to_string()).to_ascii_lowercase().as_str() {
                "right" | "r" => BTN_RIGHT,
                "middle" | "m" => BTN_MIDDLE,
                _ => BTN_LEFT,
            };
            let count = extract_json_i64(args, "count").unwrap_or(1).clamp(1, 3) as u32;
            let mods = parse_mods(&extract_json_str(args, "modifiers").unwrap_or_default());
            let verify = extract_json_bool(args, "verify_diff").unwrap_or(false);
            let patch = format!("{} {}x{}", format!("{},{}", (px - 80).max(0), (py - 80).max(0)), 160, 160);
            let before = if verify { capture_ppm_region(Some(&patch)).ok() } else { None };

            if let Err(e) = movecursor_hypr(px, py) {
                return cmd_err(&e);
            }
            if shared_hid.is_none() {
                match UinputHid::open() {
                    Ok(h) => *shared_hid = Some(h),
                    Err(e) => return cmd_err(&e),
                }
            }
            if let Some(hid) = shared_hid.as_mut() {
                hid.click_btn(button, count, &mods);
            }
            if let Some(b_ppm) = before {
                std::thread::sleep(Duration::from_millis(180));
                if let Ok(a_ppm) = capture_ppm_region(Some(&patch))
                    && let Ok((changed, pct, dp, tp, _, _)) = compare_ppm_buffers(&b_ppm, &a_ppm, 0.25)
                {
                    let data = format!(
                        "{{\"x\":{px},\"y\":{py},\"changed\":{changed},\"changed_pct\":{pct:.2},\"diff_pixels\":{dp},\"total_pixels\":{tp}}}"
                    );
                    cmd_ok(&format!("Tapped ({px},{py}) x{count} (delta={pct:.2}%)"), Some(&data), None);
                    return 0;
                }
            }
            let data = format!("{{\"x\":{px},\"y\":{py},\"count\":{count}}}");
            cmd_ok(&format!("Tapped ({px},{py}) x{count}"), Some(&data), None);
            0
        }
        "pointer_drag" => {
            let _ = focus_target_window();
            let (fx, fy) = match resolve_abs_xy(args, "from_x", "from_y", "x1", "y1") {
                Ok(xy) => xy,
                Err(e) => return cmd_err(&e),
            };
            let (tx, ty) = match resolve_abs_xy(args, "to_x", "to_y", "x2", "y2") {
                Ok(xy) => xy,
                Err(e) => return cmd_err(&e),
            };
            let button = match extract_json_str(args, "button").unwrap_or_else(|| "left".to_string()).to_ascii_lowercase().as_str() {
                "right" | "r" => BTN_RIGHT,
                "middle" | "m" => BTN_MIDDLE,
                _ => BTN_LEFT,
            };
            let steps = extract_json_i64(args, "steps").unwrap_or(24) as i32;
            let dur_ms = extract_json_i64(args, "duration_ms").unwrap_or(280).clamp(40, 3000) as u64;
            let mods = parse_mods(&extract_json_str(args, "modifiers").unwrap_or_default());
            let verify = extract_json_bool(args, "verify_diff").unwrap_or(false);
            let geom = if verify { resolve_region_geom(args).ok() } else { None };
            let before = geom.as_deref().and_then(|g| capture_ppm_region(Some(g)).ok());

            if let Err(e) = movecursor_hypr(fx, fy) {
                return cmd_err(&e);
            }
            if shared_hid.is_none() {
                match UinputHid::open() {
                    Ok(h) => *shared_hid = Some(h),
                    Err(e) => return cmd_err(&e),
                }
            }
            if let Some(hid) = shared_hid.as_mut() {
                hid.drag_rel(button, (tx - fx) as i32, (ty - fy) as i32, steps, dur_ms, &mods);
            }
            if let (Some(g), Some(b_ppm)) = (geom, before) {
                std::thread::sleep(Duration::from_millis(160));
                if let Ok(a_ppm) = capture_ppm_region(Some(&g))
                    && let Ok((changed, pct, dp, tp, _, _)) = compare_ppm_buffers(&b_ppm, &a_ppm, 0.25)
                {
                    let data = format!(
                        "{{\"from\":[{fx},{fy}],\"to\":[{tx},{ty}],\"changed\":{changed},\"changed_pct\":{pct:.2},\"diff_pixels\":{dp},\"total_pixels\":{tp}}}"
                    );
                    cmd_ok(&format!("Dragged ({fx},{fy}) -> ({tx},{ty}) (delta={pct:.2}%)"), Some(&data), None);
                    return 0;
                }
            }
            let data = format!("{{\"from\":[{fx},{fy}],\"to\":[{tx},{ty}]}}");
            cmd_ok(&format!("Dragged ({fx},{fy}) -> ({tx},{ty})"), Some(&data), None);
            0
        }
        "pointer_scroll" => {
            let _ = focus_target_window();
            let (px, py) = match resolve_abs_xy(args, "rel_x", "rel_y", "x", "y") {
                Ok(xy) => xy,
                Err(_) => find_target_window().map_or((640, 400), |w| (w.x + w.w / 2, w.y + w.h / 2)),
            };
            let dy = extract_json_i64(args, "dy").unwrap_or(-3) as i32;
            let dx = extract_json_i64(args, "dx").unwrap_or(0) as i32;
            let mods = parse_mods(&extract_json_str(args, "modifiers").unwrap_or_default());
            if let Err(e) = movecursor_hypr(px, py) {
                return cmd_err(&e);
            }
            if shared_hid.is_none() {
                match UinputHid::open() {
                    Ok(h) => *shared_hid = Some(h),
                    Err(e) => return cmd_err(&e),
                }
            }
            if let Some(hid) = shared_hid.as_mut() {
                hid.wheel(dy, dx, &mods);
            }
            let data = format!("{{\"x\":{px},\"y\":{py},\"dy\":{dy},\"dx\":{dx}}}");
            cmd_ok(&format!("Scrolled ({px},{py}) dy={dy} dx={dx}"), Some(&data), None);
            0
        }
        "pixel_check" => {
            let geom = match resolve_region_geom(args) {
                Ok(g) => g,
                Err(e) => return cmd_err(&e),
            };
            let wait_ms = extract_json_i64(args, "wait_ms").unwrap_or(250).clamp(0, 10000) as u64;
            let threshold = extract_json_f64(args, "threshold").unwrap_or(0.25);
            let before = match capture_ppm_region(Some(&geom)) {
                Ok(b) => b,
                Err(e) => return cmd_err(&e),
            };
            if wait_ms > 0 {
                std::thread::sleep(Duration::from_millis(wait_ms));
            }
            let after = match capture_ppm_region(Some(&geom)) {
                Ok(a) => a,
                Err(e) => return cmd_err(&e),
            };
            match compare_ppm_buffers(&before, &after, threshold) {
                Ok((changed, pct, dp, tp, bh, ah)) => {
                    let data = format!(
                        "{{\"region\":{},\"changed\":{changed},\"changed_pct\":{pct:.2},\"diff_pixels\":{dp},\"total_pixels\":{tp},\"before_hash\":\"{bh:016x}\",\"after_hash\":\"{ah:016x}\"}}",
                        json_esc(&geom)
                    );
                    cmd_ok(&format!("Pixel diff {pct:.2}% over {geom}"), Some(&data), None);
                    0
                }
                Err(e) => cmd_err(&e),
            }
        }
        "ui_batch" => {
            let steps_slice = extract_json_bracketed_slice(args, "steps", '[', ']')
                .or_else(|| extract_json_bracketed_slice(args, "commands", '[', ']'));
            let Some(arr) = steps_slice else {
                return cmd_err("Missing 'steps' array in ui_batch args");
            };
            let objs = split_json_objects(arr);
            if objs.is_empty() {
                return cmd_err("Empty 'steps' array");
            }
            if shared_hid.is_none()
                && let Ok(h) = UinputHid::open()
            {
                *shared_hid = Some(h);
            }
            let mut completed = 0usize;
            for step in objs {
                let act = extract_json_str(step, "action").unwrap_or_default();
                let step_args = extract_json_bracketed_slice(step, "args", '{', '}')
                    .unwrap_or(step);
                if act == "sleep_ms" {
                    let ms = extract_json_i64(step_args, "ms").unwrap_or(150).clamp(1, 10000) as u64;
                    std::thread::sleep(Duration::from_millis(ms));
                    completed += 1;
                    continue;
                }
                if run_action(&act, step_args, shared_hid) != 0 {
                    return 1;
                }
                completed += 1;
            }
            let data = format!("{{\"completed_steps\":{completed}}}");
            cmd_ok(&format!("Executed batch of {completed} steps"), Some(&data), None);
            0
        }
        "dbus_call" => {
            let dest = extract_json_str(args, "dest").unwrap_or_default();
            let path = extract_json_str(args, "path").unwrap_or_default();
            let method = extract_json_str(args, "method").unwrap_or_default();
            if dest.is_empty() || path.is_empty() || method.is_empty() {
                return cmd_err("Missing 'dest', 'path', or 'method'");
            }
            let mut cmd = Command::new("gdbus");
            cmd.args(["call", "--session", "--dest", &dest, "--object-path", &path, "--method", &method]);
            if let Some(arr) = extract_json_bracketed_slice(args, "args", '[', ']') {
                cmd.args(split_json_str_array(arr));
            }
            match cmd.output() {
                Ok(o) if o.status.success() => {
                    let stdout = String::from_utf8_lossy(&o.stdout);
                    let data = format!("{{\"stdout\":{}}}", json_esc(stdout.trim()));
                    cmd_ok(&format!("D-Bus {method} succeeded"), Some(&data), None);
                    0
                }
                Ok(o) => cmd_err(&String::from_utf8_lossy(&o.stderr)),
                Err(e) => cmd_err(&format!("gdbus failed: {e}")),
            }
        }
        "cli_run" => {
            let mut toks = split_shell_words(APP_EXEC);
            if toks.is_empty() {
                return cmd_err("Empty APP_EXEC");
            }
            let bin = toks.remove(0);
            let raw_args = extract_json_str(args, "args").unwrap_or_default();
            toks.extend(split_shell_words(&raw_args));
            match Command::new(&bin).args(&toks).output() {
                Ok(o) => {
                    let out = format!(
                        "{{\"status\":{},\"stdout\":{},\"stderr\":{}}}",
                        o.status.code().unwrap_or(-1),
                        json_esc(&String::from_utf8_lossy(&o.stdout)),
                        json_esc(&String::from_utf8_lossy(&o.stderr))
                    );
                    cmd_ok("Executed CLI command", Some(&out), None);
                    0
                }
                Err(e) => cmd_err(&format!("cli_run failed ({bin}): {e}")),
            }
        }
        "start_rpc" if USES_BLENDER_RPC => {
            if blender_rpc_call(r#"{"op":"ping"}"#).is_ok() {
                cmd_ok("Blender RPC server already live", None, None);
                return 0;
            }
            let blend_file = extract_json_str(args, "blend_file");
            let mut toks = split_shell_words(APP_EXEC);
            let bin = toks.remove(0);
            let mut cmd = Command::new(&bin);
            cmd.args(&toks);
            if let Some(bf) = blend_file {
                if !bf.is_empty() {
                    cmd.arg(bf);
                }
            }
            cmd.args(["--python", BLENDER_PY_PATH]);
            if let Err(e) = cmd
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                return cmd_err(&format!("Failed spawning Blender: {e}"));
            }
            let deadline = Instant::now() + Duration::from_secs(15);
            while Instant::now() < deadline {
                if let Ok(resp) = blender_rpc_call(r#"{"op":"ping"}"#) {
                    cmd_ok("Blender RPC live on 127.0.0.1:47291", Some(&resp), None);
                    return 0;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            cmd_err("Blender spawned, timed out waiting for TCP RPC 127.0.0.1:47291")
        }
        "scene_info" if USES_BLENDER_RPC => match blender_rpc_call(r#"{"op":"scene_info"}"#) {
            Ok(resp) => {
                cmd_ok("Fetched Blender scene info", Some(&resp), None);
                0
            }
            Err(e) => cmd_err(&e),
        },
        "run_bpy" if USES_BLENDER_RPC => {
            let code = extract_json_str(args, "code").unwrap_or_default();
            if code.is_empty() {
                return cmd_err("Missing 'code'");
            }
            let req = format!("{{\"op\":\"run_bpy\",\"code\":{}}}", json_esc(&code));
            match blender_rpc_call(&req) {
                Ok(resp) => {
                    cmd_ok("Executed bpy code in Blender", Some(&resp), None);
                    0
                }
                Err(e) => cmd_err(&e),
            }
        }
        "import_reference" if USES_BLENDER_RPC => {
            let path = extract_json_str(args, "path").unwrap_or_default();
            let obj_name = extract_json_str(args, "name").unwrap_or_else(|| "PF_Reference".to_string());
            if path.is_empty() {
                return cmd_err("Missing 'path'");
            }
            let req = format!(
                "{{\"op\":\"import_reference\",\"path\":{},\"name\":{}}}",
                json_esc(&path),
                json_esc(&obj_name)
            );
            match blender_rpc_call(&req) {
                Ok(resp) => {
                    cmd_ok(&format!("Imported reference '{obj_name}' into Blender"), Some(&resp), None);
                    0
                }
                Err(e) => cmd_err(&e),
            }
        }
        "render_preview" if USES_BLENDER_RPC => {
            let out_path = extract_json_str(args, "output_path").unwrap_or_else(|| {
                format!("/tmp/pf-blender-preview-{}.png", std::process::id())
            });
            let req = format!("{{\"op\":\"render_preview\",\"output_path\":{}}}", json_esc(&out_path));
            match blender_rpc_call(&req) {
                Ok(resp) => {
                    cmd_ok(&format!("Rendered Blender frame to {out_path}"), Some(&resp), Some(&out_path));
                    0
                }
                Err(e) => cmd_err(&e),
            }
        }
        other => cmd_err(&format!("Unknown action '{other}' for {BRIDGE_SLUG}")),
    }
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let mut shared_hid = None;
    match args.get(1).map(String::as_str) {
        Some("--manifest") => print_manifest(),
        Some("--health") => {
            let code = run_action("status", "{}", &mut shared_hid);
            std::process::exit(code);
        }
        Some("call") => {
            let action = args.get(2).map(String::as_str).unwrap_or("status");
            let json_args = args.get(3).map(String::as_str).unwrap_or("{}");
            let code = run_action(action, json_args, &mut shared_hid);
            std::process::exit(code);
        }
        _ => {
            eprintln!("Usage: {} <--manifest|--health|call <action> [json_args]>", args[0]);
            std::process::exit(2);
        }
    }
}
"########;

const BLENDER_RPC_PY: &str = r#"import bpy
import contextlib
import io
import json
import socket

HOST = "127.0.0.1"
PORT = 47291

_srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
_srv.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
_srv.bind((HOST, PORT))
_srv.listen(8)
_srv.setblocking(False)

def _handle_req(req):
    op = req.get("op", "")
    if op == "ping":
        return {"ok": True, "version": bpy.app.version_string, "blend_file": bpy.data.filepath}
    if op == "scene_info":
        sc = bpy.context.scene
        return {
            "ok": True,
            "scene": sc.name,
            "engine": sc.render.engine,
            "frame_current": sc.frame_current,
            "objects": [o.name for o in sc.objects],
            "cameras": [o.name for o in sc.objects if o.type == "CAMERA"],
        }
    if op == "import_reference":
        path = req.get("path", "")
        name = req.get("name", "PF_Reference")
        img = bpy.data.images.load(path, check_existing=True)
        empty = bpy.data.objects.new(name, None)
        empty.empty_display_type = "IMAGE"
        empty.data = img
        bpy.context.collection.objects.link(empty)
        return {"ok": True, "object": empty.name, "image": img.name}
    if op == "render_preview":
        out = req.get("output_path", "/tmp/pf-blender-preview.png")
        sc = bpy.context.scene
        sc.render.filepath = out
        sc.render.image_settings.file_format = "PNG"
        bpy.ops.render.render(write_still=True)
        return {"ok": True, "artifact_path": out}
    if op == "run_bpy":
        code = req.get("code", "")
        buf = io.StringIO()
        ns = {"bpy": bpy, "result": None}
        with contextlib.redirect_stdout(buf):
            exec(code, ns, ns)
        return {"ok": True, "stdout": buf.getvalue(), "result": repr(ns.get("result"))}
    return {"ok": False, "error": f"Unknown op: {op}"}

def _poll_rpc():
    while True:
        try:
            conn, _ = _srv.accept()
        except BlockingIOError:
            break
        try:
            conn.settimeout(2.0)
            raw = conn.recv(65536).decode("utf-8", errors="replace").strip()
            resp = _handle_req(json.loads(raw)) if raw else {"ok": False, "error": "empty"}
        except Exception as exc:
            resp = {"ok": False, "error": str(exc)}
        try:
            conn.sendall((json.dumps(resp) + "\n").encode("utf-8"))
        finally:
            conn.close()
    return 0.05

bpy.app.timers.register(_poll_rpc, persistent=True)
print(f"[PF] Blender RPC listening on {HOST}:{PORT}")
"#;

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        std::env::temp_dir().join(format!("pw-bm-{tag}-{}-{nanos}", std::process::id()))
    }

    #[test]
    fn parses_desktop_file_and_compiles_bulletproof_rust_bridge_binary() {
        let dir = temp_dir("compile");
        fs::create_dir_all(&dir).expect("mkdir");

        let desktop = dir.join("blender.desktop");
        fs::write(
            &desktop,
            "[Desktop Entry]\nName=Blender 4.2 LTS\nExec=/home/farhat/.local/bin/blender %f\nStartupWMClass=blender\nType=Application\nCategories=Graphics;\n",
        )
        .expect("write desktop");

        let parsed = parse_desktop_file(&desktop).expect("parsed");
        assert_eq!(parsed.slug, "blender");
        assert_eq!(parsed.wm_class, "blender");
        assert!(!parsed.is_electron);
        assert_eq!(parsed.exec, "/home/farhat/.local/bin/blender");
        assert!(is_blender_app(&parsed.slug, &parsed.exec));

        let obs_desktop = dir.join("com.obsproject.Studio.desktop");
        fs::write(
            &obs_desktop,
            "[Desktop Entry]\nName=OBS Studio\nExec=/usr/bin/flatpak run --branch=stable com.obsproject.Studio %U\nType=Application\n",
        )
        .expect("write obs");
        let obs = parse_desktop_file(&obs_desktop).expect("obs");
        assert_eq!(obs.slug, "studio");
        assert_eq!(obs.wm_class, "com.obsproject.Studio");
        assert_eq!(
            obs.exec,
            "/usr/bin/flatpak run --branch=stable com.obsproject.Studio"
        );

        let scaff = scaffold_rust_bridge(
            &dir,
            &parsed.slug,
            &parsed.name,
            &parsed.exec,
            &parsed.desktop_id,
        )
        .expect("scaffold");
        assert!(scaff.uses_blender_rpc);
        assert!(
            Path::new(&scaff.crate_dir)
                .join("pf_blender_bridge.py")
                .exists()
        );

        let built = build_and_register_bridge(&dir, &parsed.slug).expect("build rust bridge");
        assert_eq!(built.status, BridgeBuildState::Ready);
        let bin = built.binary_path.as_deref().expect("binary path");
        assert!(Path::new(bin).exists());
        for expected in [
            "probe",
            "launch",
            "status",
            "focus",
            "screenshot",
            "dbus_call",
            "ui_skeleton",
            "ui_tree",
            "ui_wait",
            "pointer_tap",
            "pointer_drag",
            "pointer_scroll",
            "pixel_check",
            "ui_batch",
            "run_bpy",
        ] {
            assert!(
                built.actions.iter().any(|a| a.name == expected),
                "missing action {expected}"
            );
        }

        let probe_res = invoke_bridge_action(&dir, &parsed.slug, "probe", &json!({}));
        assert!(probe_res.is_ok(), "probe failed: {probe_res:?}");

        let mut ws = crate::geometry::default_personal_workspace("test");
        sync_built_bridge_into_ws(&mut ws, &built);
        let ready_idx = ws
            .bridges
            .iter()
            .position(|b| b.id == format!("bridge-{}", built.slug))
            .expect("ready bridge present");
        let unconf_idx = ws
            .bridges
            .iter()
            .position(|b| b.status == BridgeStatus::Unconfigured)
            .expect("unconfigured stub present");
        assert!(
            ready_idx < unconf_idx,
            "ready bridges must sort ahead of unconfigured stubs"
        );

        let _ = fs::remove_dir_all(dir);
    }
}
