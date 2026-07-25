//! Guided hooks install — write agent configs; hooks binary is Rust `bondsmiths-hooks`.
use serde::Serialize;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize)]
pub struct AgentDetect {
    pub found: bool,
    pub installed: bool,
    pub kind: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DetectResult {
    pub claude: AgentDetect,
    pub codex: AgentDetect,
    pub grok: AgentDetect,
}

#[derive(Debug, Clone, Serialize)]
pub struct PreviewResult {
    pub path: String,
    pub before: String,
    pub after: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ApplyResult {
    pub ok: bool,
    pub path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

use crate::paths::{self, GROK_BIN_NAME, HOOKS_BIN_NAME};

fn home() -> PathBuf {
    paths::home()
}

pub fn bondsmiths_data_dir() -> PathBuf {
    paths::bondsmiths_data_dir()
}

// No backup step: apply_claude/apply_grok/apply_codex run unconditionally on
// every launch (see lib.rs setup()), so a pre-write copy here was never a
// user-triggered safeguard — it was an unbounded file dump on every app start.
// `replace_file` below is already tmp-write + rename, which is what actually
// protects against a corrupt partial write.

fn replace_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| format!("target has no parent directory: {}", path.display()))?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let file_name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("bondsmiths");
    let tmp = parent.join(format!(".{file_name}.tmp-{}", uuid::Uuid::new_v4()));
    fs::write(&tmp, bytes).map_err(|e| format!("failed to write {}: {e}", tmp.display()))?;
    if path.exists() {
        fs::remove_file(path).map_err(|e| {
            let _ = fs::remove_file(&tmp);
            format!("failed to replace {}: {e}", path.display())
        })?;
    }
    fs::rename(&tmp, path).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("failed to commit {}: {e}", path.display())
    })
}

fn copy_replace(source: &Path, dest: &Path) -> Result<(), String> {
    let bytes =
        fs::read(source).map_err(|e| format!("failed to read {}: {e}", source.display()))?;
    replace_file(dest, &bytes)?;
    let dest_bytes =
        fs::read(dest).map_err(|e| format!("failed to read {}: {e}", dest.display()))?;
    if bytes != dest_bytes {
        return Err(format!(
            "byte mismatch after replacing {}: source={} bytes dest={} bytes",
            dest.display(),
            bytes.len(),
            dest_bytes.len()
        ));
    }
    Ok(())
}

fn hooks_runtime_path() -> PathBuf {
    bondsmiths_data_dir().join("bin").join(HOOKS_BIN_NAME)
}

fn hooks_source_candidates(current_exe: &Path, dest: &Path) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(parent) = current_exe.parent() {
        // For an installed app this same-directory sidecar is canonical. Inside a
        // macOS `.app` that directory is `Contents/MacOS`, where Tauri also places
        // the sidecar, so the same rule holds.
        candidates.push(parent.join(HOOKS_BIN_NAME));

        // Development fallback: locate a workspace build artifact.
        for anc in parent.ancestors().take(8) {
            candidates.push(anc.join("target").join("release").join(HOOKS_BIN_NAME));
            candidates.push(anc.join("target").join("debug").join(HOOKS_BIN_NAME));
        }
    }
    candidates.push(dest.to_path_buf());
    candidates
}

/// Copy the executable bit across, so a staged hooks binary stays runnable on Unix.
#[cfg(unix)]
fn make_executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = fs::metadata(path)
        .map_err(|e| format!("failed to stat {}: {e}", path.display()))?
        .permissions();
    // rwxr-xr-x — the agent CLIs run this as the current user via their own shell.
    perms.set_mode(perms.mode() | 0o755);
    fs::set_permissions(path, perms)
        .map_err(|e| format!("failed to mark {} executable: {e}", path.display()))
}

#[cfg(not(unix))]
fn make_executable(_path: &Path) -> Result<(), String> {
    Ok(())
}

/// Stage the canonical hooks sidecar under the platform data directory's `bin/`.
pub fn ensure_hooks_exe() -> Result<PathBuf, String> {
    let dir = bondsmiths_data_dir().join("bin");
    fs::create_dir_all(&dir).map_err(|e| {
        format!(
            "failed to create hooks runtime directory {}: {e}",
            dir.display()
        )
    })?;
    let dest = dir.join(HOOKS_BIN_NAME);

    let current_exe = std::env::current_exe()
        .map_err(|e| format!("failed to resolve the Bondsmiths executable path: {e}"))?;

    for source in hooks_source_candidates(&current_exe, &dest) {
        if source.exists() {
            if source == dest {
                make_executable(&dest)?;
                return Ok(dest);
            }
            copy_replace(&source, &dest).map_err(|e| {
                format!(
                    "failed to install hooks binary from {} to {}: {e}",
                    source.display(),
                    dest.display()
                )
            })?;
            make_executable(&dest)?;
            return Ok(dest);
        }
    }
    Err(format!(
        "{HOOKS_BIN_NAME} was not found beside {} or in a workspace target directory",
        current_exe.display()
    ))
}

pub fn hooks_shell_command(source: &str) -> String {
    let exe = hooks_runtime_path();
    format!("\"{}\" --source {source}", exe.display())
}

fn managed_hook(source: &str) -> Value {
    json!({
        "type": "command",
        "command": hooks_shell_command(source),
        "timeout": 130,
        "bondsmiths-managed": true,
    })
}

/// Markers we own: the current one plus the legacy Electron name so re-applying
/// purges stale `cli.cjs` entries instead of leaving them to double-fire.
const MANAGED_MARKERS: &[&str] = &["bondsmiths-managed", "win-island-managed"];

fn has_managed_marker(v: &Value) -> bool {
    MANAGED_MARKERS
        .iter()
        .any(|m| v.get(*m).and_then(|x| x.as_bool()) == Some(true))
}

fn is_managed_hook(item: &Value) -> bool {
    if has_managed_marker(item) {
        return true;
    }
    if let Some(arr) = item.get("hooks").and_then(|h| h.as_array()) {
        return arr.iter().any(has_managed_marker);
    }
    false
}

// ── Claude ──────────────────────────────────────────────────────────────────

fn claude_settings_path() -> PathBuf {
    home().join(".claude").join("settings.json")
}

// PermissionRequest carries the approval decision; PreToolUse is status only.
// The two are not redundant — dropping PermissionRequest disables approvals
// entirely. See the normalize() comment in crates/bondsmiths-hooks.
const CLAUDE_EVENTS: &[&str] = &[
    "PreToolUse",
    "PermissionRequest",
    "Stop",
    "SessionStart",
    "UserPromptSubmit",
    "Notification",
    "PostToolUse",
];

pub fn detect_claude() -> AgentDetect {
    let p = claude_settings_path();
    let has = p.exists();
    let mut installed = false;
    if has {
        if let Ok(txt) = fs::read_to_string(&p) {
            if let Ok(obj) = serde_json::from_str::<Value>(&txt) {
                if let Some(pre) = obj
                    .get("hooks")
                    .and_then(|h| h.get("PreToolUse"))
                    .and_then(|a| a.as_array())
                {
                    installed = pre.iter().any(is_managed_hook);
                }
            }
        }
    }
    let desktop = paths::desktop_app_installed(&["AnthropicClaude"], "Claude");
    AgentDetect {
        found: p.parent().map(|d| d.exists()).unwrap_or(false) || has,
        installed,
        kind: if desktop {
            "Desktop app".into()
        } else {
            "CLI / settings".into()
        },
        path: p.display().to_string(),
    }
}

fn read_json_obj(path: &Path) -> Value {
    if !path.exists() {
        return json!({});
    }
    fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_else(|| json!({}))
}

fn build_claude_hooks(existing: &Value) -> Value {
    let mut hooks = existing.get("hooks").cloned().unwrap_or_else(|| json!({}));
    let entry = json!({
        "matcher": "*",
        "hooks": [managed_hook("claude")],
    });
    let map = hooks.as_object_mut().unwrap();
    for event in CLAUDE_EVENTS {
        let mut arr: Vec<Value> = map
            .get(*event)
            .and_then(|a| a.as_array())
            .cloned()
            .unwrap_or_default();
        arr.retain(|item| !is_managed_hook(item));
        arr.push(entry.clone());
        map.insert((*event).to_string(), Value::Array(arr));
    }

    // Strip our hooks off events we no longer register. The loop above only
    // visits CLAUDE_EVENTS, so an entry written by an older build (notably
    // PermissionRequest) would otherwise linger and keep firing.
    let stale: Vec<String> = map
        .iter()
        .filter(|(event, value)| {
            !CLAUDE_EVENTS.contains(&event.as_str())
                && value
                    .as_array()
                    .is_some_and(|a| a.iter().any(is_managed_hook))
        })
        .map(|(event, _)| event.clone())
        .collect();
    for event in stale {
        let kept: Vec<Value> = map
            .get(&event)
            .and_then(|a| a.as_array())
            .map(|a| a.iter().filter(|i| !is_managed_hook(i)).cloned().collect())
            .unwrap_or_default();
        // Drop the key entirely when we were the only hook on it, rather than
        // leaving an empty array behind.
        if kept.is_empty() {
            map.remove(&event);
        } else {
            map.insert(event, Value::Array(kept));
        }
    }

    hooks
}

pub fn preview_claude() -> PreviewResult {
    let path = claude_settings_path();
    let before_obj = read_json_obj(&path);
    let mut after_obj = before_obj.clone();
    if let Some(m) = after_obj.as_object_mut() {
        m.insert("hooks".into(), build_claude_hooks(&before_obj));
    }
    PreviewResult {
        path: path.display().to_string(),
        before: serde_json::to_string_pretty(&before_obj).unwrap_or_default(),
        after: serde_json::to_string_pretty(&after_obj).unwrap_or_default(),
    }
}

pub fn apply_claude() -> ApplyResult {
    let path = claude_settings_path();
    match (|| -> Result<(), String> {
        ensure_hooks_exe()?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let preview = preview_claude();
        replace_file(&path, format!("{}\n", preview.after).as_bytes())?;
        Ok(())
    })() {
        Ok(()) => ApplyResult {
            ok: true,
            path: path.display().to_string(),
            error: None,
        },
        Err(e) => ApplyResult {
            ok: false,
            path: path.display().to_string(),
            error: Some(e),
        },
    }
}

// ── Grok ────────────────────────────────────────────────────────────────────

fn grok_hooks_path() -> PathBuf {
    home().join(".grok").join("hooks").join("bondsmiths.json")
}

pub fn detect_grok() -> AgentDetect {
    let grok_dir = home().join(".grok");
    let file = grok_hooks_path();
    let bin = home().join(".grok").join("bin").join(GROK_BIN_NAME);
    AgentDetect {
        found: grok_dir.exists() || bin.exists(),
        installed: file.exists(),
        kind: if bin.exists() {
            format!("CLI ({GROK_BIN_NAME})")
        } else {
            "config present".into()
        },
        path: file.display().to_string(),
    }
}

fn build_grok_file() -> Value {
    let hook = managed_hook("grok");
    let group = json!([{ "hooks": [hook] }]);
    json!({
        "description": "Bondsmiths managed hooks — Rust bondsmiths-hooks",
        "bondsmiths-managed": true,
        "hooks": {
            "PreToolUse": [{ "matcher": ".*", "hooks": [hook] }],
            "PostToolUse": group,
            "SessionStart": group,
            "UserPromptSubmit": group,
            "Stop": group,
            "Notification": group,
        }
    })
}

pub fn preview_grok() -> PreviewResult {
    let path = grok_hooks_path();
    let before = if path.exists() {
        fs::read_to_string(&path).unwrap_or_default()
    } else {
        String::new()
    };
    let after = format!(
        "{}\n",
        serde_json::to_string_pretty(&build_grok_file()).unwrap_or_default()
    );
    PreviewResult {
        path: path.display().to_string(),
        before,
        after,
    }
}

pub fn apply_grok() -> ApplyResult {
    let path = grok_hooks_path();
    match (|| -> Result<(), String> {
        ensure_hooks_exe()?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let preview = preview_grok();
        replace_file(&path, preview.after.as_bytes())?;
        Ok(())
    })() {
        Ok(()) => ApplyResult {
            ok: true,
            path: path.display().to_string(),
            error: None,
        },
        Err(e) => ApplyResult {
            ok: false,
            path: path.display().to_string(),
            error: Some(e),
        },
    }
}

// ── Codex ───────────────────────────────────────────────────────────────────

fn codex_marker_path() -> PathBuf {
    home().join(".codex").join("bondsmiths-notify.json")
}

pub fn detect_codex() -> AgentDetect {
    let cfg = home().join(".codex").join("config.toml");
    let sessions = home().join(".codex").join("sessions");
    let marker = codex_marker_path();
    let desktop = paths::desktop_app_installed(&["OpenAI", "Codex"], "Codex");
    AgentDetect {
        found: cfg.exists() || sessions.exists(),
        installed: marker.exists(),
        kind: if desktop {
            "Desktop app".into()
        } else {
            "CLI / config".into()
        },
        path: marker.display().to_string(),
    }
}

pub fn preview_codex() -> PreviewResult {
    let path = codex_marker_path();
    let before = if path.exists() {
        fs::read_to_string(&path).unwrap_or_default()
    } else {
        String::new()
    };
    let body = json!({
        "bondsmiths-managed": true,
        "source": "codex",
        "mode": "session-scan",
        "command": hooks_shell_command("codex"),
        "sessions_dir": home().join(".codex").join("sessions").display().to_string(),
        "note": "Bondsmiths lists Codex Desktop sessions from session_index thread_name.",
    });
    let after = format!(
        "{}\n",
        serde_json::to_string_pretty(&body).unwrap_or_default()
    );
    PreviewResult {
        path: path.display().to_string(),
        before,
        after,
    }
}

pub fn apply_codex() -> ApplyResult {
    let path = codex_marker_path();
    match (|| -> Result<(), String> {
        ensure_hooks_exe()?;
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let preview = preview_codex();
        replace_file(&path, preview.after.as_bytes())?;
        Ok(())
    })() {
        Ok(()) => ApplyResult {
            ok: true,
            path: path.display().to_string(),
            error: None,
        },
        Err(e) => ApplyResult {
            ok: false,
            path: path.display().to_string(),
            error: Some(e),
        },
    }
}

// ── Facade ──────────────────────────────────────────────────────────────────

pub fn detect_all() -> DetectResult {
    DetectResult {
        claude: detect_claude(),
        codex: detect_codex(),
        grok: detect_grok(),
    }
}

pub fn preview(agent: &str) -> PreviewResult {
    match agent {
        "codex" => preview_codex(),
        "grok" => preview_grok(),
        _ => preview_claude(),
    }
}

pub fn apply(agent: &str) -> ApplyResult {
    match agent {
        "codex" => apply_codex(),
        "grok" => apply_grok(),
        _ => apply_claude(),
    }
}

/// Match Electron: `<data dir>/onboarded.json` (`%APPDATA%\Bondsmiths` on Windows,
/// `~/Library/Application Support/Bondsmiths` on macOS).
pub fn needs_onboarding_flag() -> bool {
    let dir = bondsmiths_data_dir();
    !dir.join("onboarded.json").exists() && !dir.join("onboarded").exists()
}

pub fn mark_onboarded() {
    let dir = bondsmiths_data_dir();
    let _ = fs::create_dir_all(&dir);
    let body = serde_json::json!({
        "at": chrono::Utc::now().to_rfc3339(),
        "version": 1,
    });
    if let Ok(s) = serde_json::to_string_pretty(&body) {
        let _ = fs::write(dir.join("onboarded.json"), format!("{s}\n"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_source_candidates_prefer_same_directory_sidecar() {
        let root = std::env::temp_dir().join("bondsmiths-install-source-order");
        let current_exe = root.join("installed").join("bondsmiths-tauri");
        let dest = root.join("roaming").join(HOOKS_BIN_NAME);

        let candidates = hooks_source_candidates(&current_exe, &dest);

        assert_eq!(
            candidates.first(),
            Some(&root.join("installed").join(HOOKS_BIN_NAME))
        );
        assert_eq!(candidates.last(), Some(&dest));
    }

    #[test]
    fn hook_source_candidates_retain_workspace_release_and_debug_fallbacks() {
        let root = std::env::temp_dir().join("bondsmiths-install-dev-fallback");
        let current_exe = root.join("target").join("debug").join("bondsmiths-tauri");
        let dest = root.join("roaming").join(HOOKS_BIN_NAME);

        let candidates = hooks_source_candidates(&current_exe, &dest);

        assert!(candidates.contains(&root.join("target").join("release").join(HOOKS_BIN_NAME)));
        assert!(candidates.contains(&root.join("target").join("debug").join(HOOKS_BIN_NAME)));
    }

    /// The hook command is written verbatim into each agent's settings and run by
    /// its shell. On macOS the staged path contains a space ("Application Support"),
    /// so the quoting has to survive it.
    #[test]
    fn hooks_shell_command_quotes_the_binary_path() {
        let command = hooks_shell_command("claude");
        assert!(command.starts_with('"'));
        assert!(command.contains(&format!("{HOOKS_BIN_NAME}\" --source claude")));
    }

    /// PermissionRequest is the only event that carries an approval decision;
    /// unregistering it silently turns the app into a notifier.
    #[test]
    fn claude_events_keep_the_approval_event() {
        assert!(CLAUDE_EVENTS.contains(&"PermissionRequest"));
        assert!(CLAUDE_EVENTS.contains(&"PreToolUse"));
    }

    /// Reinstalling has to retire our hooks from events we no longer register,
    /// otherwise an entry written by an older build lingers and keeps firing.
    #[test]
    fn rebuilding_hooks_retires_managed_entries_on_dropped_events() {
        let retired = "SubagentStop";
        assert!(!CLAUDE_EVENTS.contains(&retired));
        let existing = json!({
            "hooks": {
                retired: [{
                    "matcher": "*",
                    "hooks": [managed_hook("claude")],
                }],
            }
        });

        let hooks = build_claude_hooks(&existing);

        assert!(hooks.get(retired).is_none());
        assert!(hooks
            .get("PermissionRequest")
            .and_then(|a| a.as_array())
            .is_some_and(|a| a.iter().any(is_managed_hook)));
    }

    /// Retiring an event must not evict hooks the user added themselves.
    #[test]
    fn retiring_an_event_preserves_foreign_hooks_on_it() {
        let foreign =
            json!({ "matcher": "*", "hooks": [{ "type": "command", "command": "mine" }] });
        let existing = json!({
            "hooks": {
                "SubagentStop": [foreign.clone(), {
                    "matcher": "*",
                    "hooks": [managed_hook("claude")],
                }],
            }
        });

        let hooks = build_claude_hooks(&existing);

        assert_eq!(
            hooks.get("SubagentStop").and_then(|a| a.as_array()),
            Some(&vec![foreign])
        );
    }
}
