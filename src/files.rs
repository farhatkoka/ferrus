use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use crate::model::{Artifact, PreviewType, WorkspaceData};

pub const MAX_TEXT_PREVIEW_BYTES: usize = 12 * 1024;
pub const MAX_IMAGE_BYTES: u64 = 32 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadedArtifactContent {
    ImageBytes {
        path: String,
        bytes: Vec<u8>,
    },
    TextExcerpt {
        path: String,
        excerpt: String,
        truncated: bool,
    },
    OtherFile {
        path: String,
        size_bytes: u64,
    },
    Missing {
        path: String,
    },
    Unreadable {
        path: String,
        reason: String,
    },
}

#[must_use]
pub fn classify_preview_type(path: &Path) -> PreviewType {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "bmp" | "svg" => PreviewType::Image,
        "txt" | "md" | "markdown" | "rs" | "py" | "ts" | "tsx" | "js" | "jsx" | "json" | "toml"
        | "yaml" | "yml" | "sh" | "bash" | "css" | "html" | "log" | "csv" | "lua" | "conf" => {
            PreviewType::Text
        }
        _ => PreviewType::Other,
    }
}

#[must_use]
pub fn load_artifact_bounded(artifact: &Artifact) -> LoadedArtifactContent {
    let path = Path::new(&artifact.path);
    if !path.exists() {
        return LoadedArtifactContent::Missing {
            path: artifact.path.clone(),
        };
    }
    let meta = match fs::metadata(path) {
        Ok(m) => m,
        Err(err) => {
            return LoadedArtifactContent::Unreadable {
                path: artifact.path.clone(),
                reason: err.to_string(),
            };
        }
    };

    if meta.is_dir() {
        return LoadedArtifactContent::Unreadable {
            path: artifact.path.clone(),
            reason: "Selected path is a directory, expected a file".to_string(),
        };
    }

    match artifact.preview_type {
        PreviewType::Image => {
            if meta.len() > MAX_IMAGE_BYTES {
                return LoadedArtifactContent::Unreadable {
                    path: artifact.path.clone(),
                    reason: format!(
                        "Image exceeds {} MB preview cap",
                        MAX_IMAGE_BYTES / (1024 * 1024)
                    ),
                };
            }
            match fs::read(path) {
                Ok(bytes) => LoadedArtifactContent::ImageBytes {
                    path: artifact.path.clone(),
                    bytes,
                },
                Err(err) => LoadedArtifactContent::Unreadable {
                    path: artifact.path.clone(),
                    reason: err.to_string(),
                },
            }
        }
        PreviewType::Text => {
            let mut file = match File::open(path) {
                Ok(f) => f,
                Err(err) => {
                    return LoadedArtifactContent::Unreadable {
                        path: artifact.path.clone(),
                        reason: err.to_string(),
                    };
                }
            };
            let mut buf = vec![0u8; MAX_TEXT_PREVIEW_BYTES + 1];
            match file.read(&mut buf) {
                Ok(n) => {
                    let truncated =
                        n > MAX_TEXT_PREVIEW_BYTES || meta.len() > MAX_TEXT_PREVIEW_BYTES as u64;
                    let slice = &buf[..n.min(MAX_TEXT_PREVIEW_BYTES)];
                    let excerpt = String::from_utf8_lossy(slice).into_owned();
                    LoadedArtifactContent::TextExcerpt {
                        path: artifact.path.clone(),
                        excerpt,
                        truncated,
                    }
                }
                Err(err) => LoadedArtifactContent::Unreadable {
                    path: artifact.path.clone(),
                    reason: err.to_string(),
                },
            }
        }
        PreviewType::Other => {
            // Confirm readability before showing "Open in app"
            if let Err(err) = File::open(path) {
                return LoadedArtifactContent::Unreadable {
                    path: artifact.path.clone(),
                    reason: err.to_string(),
                };
            }
            LoadedArtifactContent::OtherFile {
                path: artifact.path.clone(),
                size_bytes: meta.len(),
            }
        }
    }
}

/// Registers a new local file as an artifact and returns its ID.
pub fn add_local_artifact(ws: &mut WorkspaceData, file_path: &Path) -> String {
    let path_str = file_path.to_string_lossy().into_owned();
    if let Some(existing) = ws.artifacts.iter().find(|a| a.path == path_str) {
        return existing.id.clone();
    }
    let display_name = file_path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file")
        .to_string();
    let preview_type = classify_preview_type(file_path);
    let id = format!(
        "art-{}-{}",
        ws.artifacts.len() + 1,
        sanitize_id(&display_name)
    );
    ws.artifacts.push(Artifact {
        id: id.clone(),
        display_name,
        path: path_str,
        source_url: None,
        preview_type,
        note_excerpt: None,
    });
    id
}

/// Repairs a missing or moved artifact in-place so every panel/pin/handoff reference heals together.
pub fn repair_artifact_location(
    ws: &mut WorkspaceData,
    artifact_id: &str,
    new_path: &Path,
) -> bool {
    let Some(artifact) = ws.artifact_mut(artifact_id) else {
        return false;
    };
    artifact.path = new_path.to_string_lossy().into_owned();
    if let Some(name) = new_path.file_name().and_then(|s| s.to_str()) {
        artifact.display_name = name.to_string();
    }
    artifact.preview_type = classify_preview_type(new_path);
    true
}

/// Detects if a missing `/run/media/<user>/<LABEL>/...` path lives on a block device
/// present under `/dev/disk/by-label/<LABEL>` that is currently unmounted.
#[must_use]
pub fn detect_unmounted_disk_label(path: &Path) -> Option<String> {
    let parts: Vec<&str> = path
        .components()
        .filter_map(|c| c.as_os_str().to_str())
        .collect();
    if parts.len() >= 5 && parts[0] == "/" && parts[1] == "run" && parts[2] == "media" {
        let label = parts[4];
        if !label.is_empty() && Path::new("/dev/disk/by-label").join(label).exists() {
            return Some(label.to_string());
        }
    }
    None
}

/// Scans `/dev/disk/by-label` and returns labels matching `/run/media/.../<LABEL>` referenced
/// by workspace artifacts that are currently missing from disk.
#[must_use]
pub fn unmounted_artifact_disk_labels(ws: &WorkspaceData) -> Vec<String> {
    let mut found = Vec::new();
    for art in &ws.artifacts {
        let p = Path::new(&art.path);
        if !p.exists()
            && let Some(label) = detect_unmounted_disk_label(p)
            && !found.contains(&label)
        {
            found.push(label);
        }
    }
    found
}

/// Mounts `/dev/disk/by-label/<LABEL>` through udisks2 (non-root desktop session helper).
pub fn mount_disk_label(label: &str) -> Result<String, String> {
    let device = format!("/dev/disk/by-label/{label}");
    if !Path::new(&device).exists() {
        return Err(format!("Device {device} not found"));
    }
    let out = std::process::Command::new("udisksctl")
        .args(["mount", "-b", &device])
        .output()
        .map_err(|e| format!("udisksctl failed to start: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        Err(if stderr.is_empty() { stdout } else { stderr })
    }
}

/// Current local wall-clock time formatted as `HH:MM` (no extra dependencies, reuses `libc`).
#[must_use]
pub fn local_hhmm_now() -> String {
    let mut now: libc::time_t = 0;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    unsafe {
        libc::time(&mut now);
        if libc::localtime_r(&now, &mut tm).is_null() {
            return "now".to_string();
        }
    }
    format!("{:02}:{:02}", tm.tm_hour, tm.tm_min)
}

fn sanitize_id(input: &str) -> String {
    input
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(24)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::default_personal_workspace;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn missing_and_recovered_file_updates_references() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("pw-file-test-{}-{nanos}", std::process::id()));
        fs::create_dir_all(&dir).expect("mkdir");
        let missing_path = dir.join("missing.txt");
        let real_path = dir.join("recovered.md");
        fs::write(&real_path, "# Sill joint\nKeep 38 mm depth.").expect("write");

        let mut ws = default_personal_workspace("personal");
        let aid = add_local_artifact(&mut ws, &missing_path);
        ws.active_work_artifact_id = Some(aid.clone());

        let status = load_artifact_bounded(ws.artifact(&aid).expect("artifact exists"));
        assert!(matches!(status, LoadedArtifactContent::Missing { .. }));

        assert!(repair_artifact_location(&mut ws, &aid, &real_path));
        let repaired = load_artifact_bounded(ws.artifact(&aid).expect("artifact exists"));
        match repaired {
            LoadedArtifactContent::TextExcerpt { excerpt, .. } => {
                assert!(excerpt.contains("Keep 38 mm depth."));
            }
            other => panic!("expected TextExcerpt, got {other:?}"),
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
