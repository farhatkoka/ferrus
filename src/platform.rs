//! Trait-separated OS seam boundaries keeping the 10 pure-Rust core modules portable.
//!
//! Linux (`#[cfg(unix)]`) delegates straight to the existing native backends (`pty_term`,
//! `pf_ipc`, `app_stage`, `bridge_maker`, XDG paths). Future Windows (`#[cfg(windows)]`)
//! plugs in ConPTY, Named Pipes, WebView2 (CDP), Win32 `SetParent`/Job Objects, and `%APPDATA%`
//! without touching `model`, `geometry`, `routing`, `persistence`, `failover`, `example`,
//! `cdp`, `assets`, `harness_layer`, or `connectors`.

use std::path::PathBuf;

/// Seam 1 — Interactive terminal/PTY lifecycle (Unix PTY now, Windows ConPTY later).
pub trait PtyBackend {
    fn backend_name(&self) -> &'static str;
    fn default_shell(&self) -> String;
}

/// Seam 2 — Local control-plane IPC (Unix domain socket now, Named Pipes later).
pub trait IpcBackend {
    fn backend_name(&self) -> &'static str;
    fn default_endpoint(&self, state_root: &std::path::Path) -> String;
}

/// Seam 3 — Embedded GUI & Web AI browser runtime (nested Wayland + Chromium now, WebView2 later).
pub trait EmbedBackend {
    fn backend_name(&self) -> &'static str;
    fn detect_browser_binary(&self) -> Option<String>;
}

/// Seam 4 — Installed application discovery (`.desktop` now, Start Menu `.lnk`/Registry later).
pub trait DiscoveryBackend {
    fn backend_name(&self) -> &'static str;
    fn app_entry_extension(&self) -> &'static str;
}

/// Seam 5 — User data/config/runtime directory resolution (XDG now, `%APPDATA%` / `%LOCALAPPDATA%` later).
pub trait PathsBackend {
    fn backend_name(&self) -> &'static str;
    fn state_root(&self) -> PathBuf;
    fn runtime_dir(&self) -> PathBuf;
}

/// Unified platform contract bundling all 5 OS seams.
pub trait PlatformSeams:
    PtyBackend + IpcBackend + EmbedBackend + DiscoveryBackend + PathsBackend
{
    fn os_id(&self) -> &'static str;
}

#[cfg(unix)]
#[derive(Debug, Default, Clone, Copy)]
pub struct LinuxPlatform;

#[cfg(unix)]
impl PtyBackend for LinuxPlatform {
    fn backend_name(&self) -> &'static str {
        "unix-pty"
    }

    fn default_shell(&self) -> String {
        std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string())
    }
}

#[cfg(unix)]
impl IpcBackend for LinuxPlatform {
    fn backend_name(&self) -> &'static str {
        "unix-domain-socket"
    }

    fn default_endpoint(&self, state_root: &std::path::Path) -> String {
        state_root.join("ipc.sock").display().to_string()
    }
}

#[cfg(unix)]
impl EmbedBackend for LinuxPlatform {
    fn backend_name(&self) -> &'static str {
        "nested-wayland-chromium"
    }

    fn detect_browser_binary(&self) -> Option<String> {
        crate::app_stage::detect_chromium_binary()
    }
}

#[cfg(unix)]
impl DiscoveryBackend for LinuxPlatform {
    fn backend_name(&self) -> &'static str {
        "xdg-desktop-entries"
    }

    fn app_entry_extension(&self) -> &'static str {
        ".desktop"
    }
}

#[cfg(unix)]
impl PathsBackend for LinuxPlatform {
    fn backend_name(&self) -> &'static str {
        "xdg-base-dirs"
    }

    fn state_root(&self) -> PathBuf {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME") {
            return PathBuf::from(xdg).join("productivity-workspace");
        }
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join(".local/share/productivity-workspace")
    }

    fn runtime_dir(&self) -> PathBuf {
        std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
    }
}

#[cfg(unix)]
impl PlatformSeams for LinuxPlatform {
    fn os_id(&self) -> &'static str {
        "linux"
    }
}

#[cfg(windows)]
#[derive(Debug, Default, Clone, Copy)]
pub struct WindowsPlatform;

#[cfg(windows)]
impl PtyBackend for WindowsPlatform {
    fn backend_name(&self) -> &'static str {
        "windows-conpty"
    }

    fn default_shell(&self) -> String {
        std::env::var("COMSPEC").unwrap_or_else(|_| "powershell.exe".to_string())
    }
}

#[cfg(windows)]
impl IpcBackend for WindowsPlatform {
    fn backend_name(&self) -> &'static str {
        "windows-named-pipe"
    }

    fn default_endpoint(&self, _state_root: &std::path::Path) -> String {
        r"\\.\pipe\productivity-workspace".to_string()
    }
}

#[cfg(windows)]
impl EmbedBackend for WindowsPlatform {
    fn backend_name(&self) -> &'static str {
        "windows-webview2-cdp"
    }

    fn detect_browser_binary(&self) -> Option<String> {
        None
    }
}

#[cfg(windows)]
impl DiscoveryBackend for WindowsPlatform {
    fn backend_name(&self) -> &'static str {
        "windows-start-menu-lnk"
    }

    fn app_entry_extension(&self) -> &'static str {
        ".lnk"
    }
}

#[cfg(windows)]
impl PathsBackend for WindowsPlatform {
    fn backend_name(&self) -> &'static str {
        "windows-appdata"
    }

    fn state_root(&self) -> PathBuf {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("ProductivityWorkspace")
    }

    fn runtime_dir(&self) -> PathBuf {
        std::env::temp_dir()
    }
}

#[cfg(windows)]
impl PlatformSeams for WindowsPlatform {
    fn os_id(&self) -> &'static str {
        "windows"
    }
}

#[must_use]
pub fn active_platform() -> impl PlatformSeams {
    #[cfg(unix)]
    {
        LinuxPlatform
    }
    #[cfg(windows)]
    {
        WindowsPlatform
    }
}

#[must_use]
pub fn platform_seams_summary() -> serde_json::Value {
    let p = active_platform();
    serde_json::json!({
        "os": p.os_id(),
        "pty": PtyBackend::backend_name(&p),
        "ipc": IpcBackend::backend_name(&p),
        "embed": EmbedBackend::backend_name(&p),
        "discovery": DiscoveryBackend::backend_name(&p),
        "paths": PathsBackend::backend_name(&p),
        "browser_bin": p.detect_browser_binary(),
        "state_root": p.state_root().display().to_string(),
        "windows_plan": {
            "pty": "ConPTY",
            "ipc": "Named Pipes",
            "embed": "WebView2 (CDP)",
            "discovery": "Start Menu .lnk / Registry",
            "paths": "%LOCALAPPDATA%/ProductivityWorkspace"
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_all_five_os_seams_cleanly() {
        let info = platform_seams_summary();
        assert!(info.get("pty").and_then(|v| v.as_str()).is_some());
        assert!(info.get("ipc").and_then(|v| v.as_str()).is_some());
        assert!(info.get("embed").and_then(|v| v.as_str()).is_some());
        assert!(info.get("discovery").and_then(|v| v.as_str()).is_some());
        assert!(info.get("paths").and_then(|v| v.as_str()).is_some());
    }
}
