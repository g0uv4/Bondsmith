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

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn appdata() -> PathBuf {
    std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join("AppData").join("Roaming"))
}

fn localappdata() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join("AppData").join("Local"))
}

pub fn bondsmiths_data_dir() -> PathBuf {
    appdata().join("Bondsmiths")
}

pub fn backup_dir() -> PathBuf {
    bondsmiths_data_dir().join("backups")
}

fn backup_existing(path: &Path, label: &str) -> Result<(), String> {
    if !path.exists() {
        return Ok(());
    }
    fs::create_dir_all(backup_dir()).map_err(|e| e.to_string())?;
    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S-%f");
    let backup = backup_dir().join(format!("{label}-{stamp}.bak"));
    fs::copy(path, &backup).map_err(|e| {
        format!(
            "failed to back up {} to {}: {e}",
            path.display(),
            backup.display()
        )
    })?;
    Ok(())
}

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
    bondsmiths_data_dir()
        .join("bin")
        .join("bondsmiths-hooks.exe")
}

fn hooks_source_candidates(current_exe: &Path, dest: &Path) -> Vec<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(parent) = current_exe.parent() {
        // For an installed app this same-directory sidecar is canonical.
        candidates.push(parent.join("bondsmiths-hooks.exe"));

        // Development fallback: locate a workspace build artifact.
        for anc in parent.ancestors().take(8) {
            candidates.push(
                anc.join("target")
                    .join("release")
                    .join("bondsmiths-hooks.exe"),
            );
            candidates.push(
                anc.join("target")
                    .join("debug")
                    .join("bondsmiths-hooks.exe"),
            );
        }
    }
    candidates.push(dest.to_path_buf());
    candidates
}

/// Stage the canonical hooks sidecar under %APPDATA%\Bondsmiths\bin.
pub fn ensure_hooks_exe() -> Result<PathBuf, String> {
    let dir = bondsmiths_data_dir().join("bin");
    fs::create_dir_all(&dir).map_err(|e| {
        format!(
            "failed to create hooks runtime directory {}: {e}",
            dir.display()
        )
    })?;
    let dest = dir.join("bondsmiths-hooks.exe");

    let current_exe = std::env::current_exe()
        .map_err(|e| format!("failed to resolve the Bondsmiths executable path: {e}"))?;

    for source in hooks_source_candidates(&current_exe, &dest) {
        if source.exists() {
            if source == dest {
                return Ok(dest);
            }
            copy_replace(&source, &dest).map_err(|e| {
                format!(
                    "failed to install hooks binary from {} to {}: {e}",
                    source.display(),
                    dest.display()
                )
            })?;
            return Ok(dest);
        }
    }
    Err(format!(
        "bondsmiths-hooks.exe was not found beside {} or in a workspace target directory",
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
    let desktop = localappdata().join("AnthropicClaude").exists();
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
        fs::create_dir_all(backup_dir()).map_err(|e| e.to_string())?;
        backup_existing(&path, "claude-settings")?;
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
    let bin = home().join(".grok").join("bin").join("grok.exe");
    AgentDetect {
        found: grok_dir.exists() || bin.exists(),
        installed: file.exists(),
        kind: if bin.exists() {
            "CLI (grok.exe)".into()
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
        fs::create_dir_all(backup_dir()).map_err(|e| e.to_string())?;
        backup_existing(&path, "grok-hooks")?;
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
    let desktop = localappdata().join("OpenAI").join("Codex").exists();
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
        fs::create_dir_all(backup_dir()).map_err(|e| e.to_string())?;
        backup_existing(&path, "codex-marker")?;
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

/// Match Electron: %APPDATA%\Bondsmiths\onboarded.json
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
        let current_exe = root.join("installed").join("bondsmiths-tauri.exe");
        let dest = root.join("roaming").join("bondsmiths-hooks.exe");

        let candidates = hooks_source_candidates(&current_exe, &dest);

        assert_eq!(
            candidates.first(),
            Some(&root.join("installed").join("bondsmiths-hooks.exe"))
        );
        assert_eq!(candidates.last(), Some(&dest));
    }

    #[test]
    fn hook_source_candidates_retain_workspace_release_and_debug_fallbacks() {
        let root = std::env::temp_dir().join("bondsmiths-install-dev-fallback");
        let current_exe = root
            .join("target")
            .join("debug")
            .join("bondsmiths-tauri.exe");
        let dest = root.join("roaming").join("bondsmiths-hooks.exe");

        let candidates = hooks_source_candidates(&current_exe, &dest);

        assert!(candidates.contains(
            &root
                .join("target")
                .join("release")
                .join("bondsmiths-hooks.exe")
        ));
        assert!(candidates.contains(
            &root
                .join("target")
                .join("debug")
                .join("bondsmiths-hooks.exe")
        ));
    }
}
