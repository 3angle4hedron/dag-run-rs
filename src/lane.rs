//! Best-effort lane resolution for a node: shells to the sibling `lane-router`
//! binary when it is installed. No binary is a normal state, not an error:
//! the node is dispatched on the host's default model with `resolved: false`.

use std::process::Command;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct LaneView {
    pub resolved: bool,
    pub category: Option<String>,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub effort: Option<String>,
    pub chain: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

fn lane_bin() -> Option<String> {
    if let Ok(explicit) = std::env::var("LANE_ROUTER_BIN") {
        if !explicit.trim().is_empty() {
            return Some(explicit);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
    let local = format!("{home}/.local/bin/lane-router");
    if std::path::Path::new(&local).is_file() {
        return Some(local);
    }
    which("lane-router")
}

fn which(bin: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        if dir.as_os_str().is_empty() {
            continue;
        }
        let candidate = dir.join(bin);
        if candidate.is_file() {
            return Some(candidate.to_string_lossy().to_string());
        }
        #[cfg(windows)]
        {
            // Native PATH lookup probes PATHEXT for bare names (claude -> claude.cmd).
            let wanted = bin.to_ascii_lowercase();
            if !wanted.ends_with(".exe")
                && !wanted.ends_with(".cmd")
                && !wanted.ends_with(".bat")
                && !wanted.ends_with(".com")
            {
                for ext in ["exe", "cmd", "bat", "com"] {
                    let c = dir.join(format!("{bin}.{ext}"));
                    if c.is_file() {
                        return Some(c.to_string_lossy().to_string());
                    }
                }
            }
        }
    }
    None
}

#[derive(Deserialize)]
struct RawEntry {
    model: String,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default)]
    provider: Option<String>,
}

#[derive(Deserialize)]
struct RawResolution {
    #[serde(default)]
    category: String,
    #[serde(default)]
    selected: Option<RawEntry>,
    #[serde(default)]
    chain: Vec<RawEntry>,
    #[serde(default)]
    notes: Vec<String>,
}

/// Resolve (`category` wins over `role`) through the lane-router binary.
pub fn resolve_lane(category: Option<&str>, role: Option<&str>) -> LaneView {
    let Some(bin) = lane_bin() else {
        return LaneView {
            error: Some("lane-router binary not found".into()),
            ..Default::default()
        };
    };
    let mut cmd = Command::new(bin);
    cmd.arg("resolve").arg("--json");
    if let Some(c) = category.filter(|c| !c.trim().is_empty()) {
        cmd.arg("--category").arg(c);
    } else if let Some(r) = role.filter(|r| !r.trim().is_empty()) {
        cmd.arg("--role").arg(r);
    }
    let out = match cmd.output() {
        Ok(o) => o,
        Err(e) => {
            return LaneView {
                error: Some(format!("spawn lane-router: {e}")),
                ..Default::default()
            }
        }
    };
    let stdout = String::from_utf8_lossy(&out.stdout);
    match serde_json::from_str::<RawResolution>(&stdout) {
        Ok(raw) => {
            let selected = raw.selected;
            LaneView {
                resolved: selected.is_some(),
                category: if raw.category.is_empty() {
                    category.map(str::to_string)
                } else {
                    Some(raw.category)
                },
                model: selected.as_ref().map(|s| s.model.clone()),
                provider: selected.as_ref().and_then(|s| s.provider.clone()),
                effort: selected.as_ref().and_then(|s| s.effort.clone()),
                chain: raw
                    .chain
                    .iter()
                    .map(|e| {
                        format!(
                            "{}@{}",
                            e.model,
                            e.effort.clone().unwrap_or_else(|| "default".into())
                        )
                    })
                    .collect(),
                error: if selected.is_some() {
                    None
                } else {
                    raw.notes.first().cloned()
                },
            }
        }
        Err(e) => LaneView {
            category: category.map(str::to_string),
            error: Some(format!("lane-router output: {e}")),
            ..Default::default()
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn which_finds_a_binary_on_path() {
        // "sh" on unix, "cmd" on Windows (cmd.exe): a binary every host has.
        let known = if cfg!(windows) { "cmd" } else { "sh" };
        assert!(which(known).is_some(), "which({known}) should find a binary on PATH");
        assert!(which("definitely-not-a-real-binary-xyz").is_none());
    }
}
