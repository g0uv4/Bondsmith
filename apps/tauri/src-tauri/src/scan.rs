//! Session discovery in Rust -- Grok / Codex / Claude disk titles.
use bondsmiths_protocol::{Envelope, EventKind, SessionStatus, Source};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

const RUNNING_MS: u128 = 90_000;
const DONE_KEEP_MS: u128 = 6 * 60 * 60 * 1000;

#[derive(Clone)]
pub struct Discovered {
    pub source: Source,
    pub session_id: String,
    pub cwd: String,
    pub title: String,
    pub updated_at: i64,
    pub status: SessionStatus,
}

fn home() -> PathBuf {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
}

fn mtime_ms(p: &Path) -> u128 {
    fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

fn clean_title(raw: &str, fallback: &str) -> String {
    let mut t = raw
        .replace(|c: char| c == '\n' || c == '\r', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if t.chars().count() > 56 {
        t = t.chars().take(53).collect::<String>() + "...";
    }
    if t.len() < 3 {
        fallback.to_string()
    } else {
        t
    }
}

pub fn discover_all() -> Vec<Discovered> {
    let mut out = Vec::new();
    out.extend(scan_grok());
    out.extend(scan_codex());
    out.extend(scan_claude());
    out
}

pub fn to_envelopes(list: &[Discovered]) -> Vec<Envelope> {
    list.iter()
        .map(|d| Envelope {
            v: 1,
            id: Uuid::new_v4(),
            ts: d.updated_at,
            source: d.source.clone(),
            session_id: d.session_id.clone(),
            cwd: d.cwd.clone(),
            event: if d.status == SessionStatus::Running {
                EventKind::ToolStart
            } else {
                EventKind::Stop
            },
            summary: d.title.clone(),
            permission: None,
            needs_decision: false,
            stable_title: true,
        })
        .collect()
}

fn scan_grok() -> Vec<Discovered> {
    let root = home().join(".grok").join("sessions");
    scan_grok_root(&root, now_ms())
}

#[derive(Default)]
struct GrokSubagentIndex {
    child_ids: HashSet<String>,
    parent_by_child: HashMap<String, String>,
}

fn collect_grok_subagent_index(root: &Path) -> GrokSubagentIndex {
    let mut index = GrokSubagentIndex::default();
    let Ok(cwd_ents) = fs::read_dir(root) else {
        return index;
    };
    for cwd_ent in cwd_ents.flatten().filter(|ent| ent.path().is_dir()) {
        let Ok(sess_ents) = fs::read_dir(cwd_ent.path()) else {
            continue;
        };
        for sess_ent in sess_ents.flatten().filter(|ent| ent.path().is_dir()) {
            let subagents = sess_ent.path().join("subagents");
            let Ok(child_ents) = fs::read_dir(subagents) else {
                continue;
            };
            for child_ent in child_ents.flatten().filter(|ent| ent.path().is_dir()) {
                let directory_id = child_ent.file_name().to_string_lossy().to_string();
                // The directory itself is authoritative enough to classify a live
                // child before its meta.json has finished being written.
                index.child_ids.insert(directory_id.clone());
                let meta_path = child_ent.path().join("meta.json");
                let Some(meta) = fs::read_to_string(meta_path)
                    .ok()
                    .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
                else {
                    continue;
                };
                let Some(parent_id) = json_str(&meta, "parent_session_id") else {
                    continue;
                };
                for child_id in [
                    Some(directory_id.as_str()),
                    json_str(&meta, "child_session_id"),
                    json_str(&meta, "subagent_id"),
                ]
                .into_iter()
                .flatten()
                {
                    index.child_ids.insert(child_id.to_string());
                    index
                        .parent_by_child
                        .insert(child_id.to_string(), parent_id.to_string());
                }
            }
        }
    }
    index
}

pub(crate) fn resolve_grok_live_parent(session_id: &str) -> Option<String> {
    let root = home().join(".grok").join("sessions");
    let index = collect_grok_subagent_index(&root);
    if !index.child_ids.contains(session_id) {
        return Some(session_id.to_string());
    }
    let mut current = session_id.to_string();
    let mut seen = HashSet::new();
    while let Some(parent_id) = index.parent_by_child.get(&current) {
        if !seen.insert(current.clone()) {
            return None;
        }
        current = parent_id.clone();
    }
    if current == session_id {
        None
    } else {
        Some(current)
    }
}

#[cfg(test)]
fn resolve_grok_top_level_session_id_at(root: &Path, session_id: &str) -> String {
    let index = collect_grok_subagent_index(root);
    let mut current = session_id.to_string();
    let mut seen = HashSet::new();
    while let Some(parent_id) = index.parent_by_child.get(&current) {
        if !seen.insert(current.clone()) {
            break;
        }
        current = parent_id.clone();
    }
    current
}

fn grok_summary_is_subagent(summary: Option<&serde_json::Value>) -> bool {
    summary
        .and_then(|v| v.get("session_kind"))
        .and_then(|v| v.as_str())
        .is_some_and(|kind| kind.to_ascii_lowercase().starts_with("subagent"))
}

fn scan_grok_root(root: &Path, now: u128) -> Vec<Discovered> {
    if !root.is_dir() {
        return vec![];
    }
    let subagent_index = collect_grok_subagent_index(root);
    let mut out = Vec::new();
    let Ok(cwd_ents) = fs::read_dir(&root) else {
        return vec![];
    };
    for cwd_ent in cwd_ents.flatten() {
        if !cwd_ent.path().is_dir() {
            continue;
        }
        let cwd_name = cwd_ent.file_name().to_string_lossy().to_string();
        if cwd_name == "session_search.sqlite" {
            continue;
        }
        let cwd = urlencoding_approx_decode(&cwd_name);
        let Ok(sess_ents) = fs::read_dir(cwd_ent.path()) else {
            continue;
        };
        for sid_ent in sess_ents.flatten() {
            if !sid_ent.path().is_dir() {
                continue;
            }
            let sid = sid_ent.file_name().to_string_lossy().to_string();
            if subagent_index.child_ids.contains(&sid) {
                continue;
            }
            let dir = sid_ent.path();
            let summary = dir.join("summary.json");
            let updates = dir.join("updates.jsonl");
            let probe = if updates.exists() {
                updates
            } else if summary.exists() {
                summary.clone()
            } else {
                continue;
            };
            let mt = mtime_ms(&probe);
            if now.saturating_sub(mt) > DONE_KEEP_MS {
                continue;
            }
            let running = now.saturating_sub(mt) < RUNNING_MS;
            let summary_json = fs::read_to_string(&summary)
                .ok()
                .and_then(|txt| serde_json::from_str::<serde_json::Value>(&txt).ok());
            if grok_summary_is_subagent(summary_json.as_ref()) {
                continue;
            }
            let fallback = if running {
                "Grok - Running".to_string()
            } else {
                "Grok - Done".to_string()
            };
            let title = if summary.exists() {
                summary_json
                    .and_then(|v| {
                        v.get("generated_title")
                            .or_else(|| v.get("session_summary"))
                            .and_then(|x| x.as_str())
                            .map(|s| clean_title(s, "Grok"))
                    })
                    .unwrap_or(fallback)
            } else {
                fallback
            };
            out.push(Discovered {
                source: Source::Grok,
                session_id: sid,
                cwd: cwd.clone(),
                title,
                updated_at: (mt / 1000) as i64,
                status: if running {
                    SessionStatus::Running
                } else {
                    SessionStatus::Done
                },
            });
        }
    }
    out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    let running: Vec<_> = out
        .iter()
        .filter(|x| x.status == SessionStatus::Running)
        .cloned()
        .collect();
    let done: Vec<_> = out
        .iter()
        .filter(|x| x.status == SessionStatus::Done)
        .take(4)
        .cloned()
        .collect();
    let mut r = running;
    r.extend(done);
    r
}

fn scan_codex() -> Vec<Discovered> {
    let index_path = home().join(".codex").join("session_index.jsonl");
    let sessions_root = home().join(".codex").join("sessions");
    scan_codex_paths(&index_path, &sessions_root, now_ms())
}

fn scan_codex_paths(index_path: &Path, sessions_root: &Path, now: u128) -> Vec<Discovered> {
    if !index_path.exists() {
        return vec![];
    }
    let Ok(text) = fs::read_to_string(&index_path) else {
        return vec![];
    };
    let mut map: HashMap<String, (String, u128)> = HashMap::new();
    for line in text.lines() {
        if line.trim().is_empty() {
            continue;
        }
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(line) {
            let id = v.get("id").and_then(|x| x.as_str()).unwrap_or("");
            let title = v.get("thread_name").and_then(|x| x.as_str()).unwrap_or("");
            let updated = v
                .get("updated_at")
                .and_then(|x| x.as_str())
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .map(|d| d.timestamp_millis() as u128)
                .unwrap_or(0);
            if id.is_empty() || title.is_empty() {
                continue;
            }
            map.insert(id.to_string(), (title.to_string(), updated));
        }
    }

    // Read every recent rollout plus any recently indexed session whose rollout
    // is older. The latter keeps child classification authoritative even if an
    // indexed child happens to have a stale transcript mtime.
    let indexed_candidates: HashSet<String> = map
        .iter()
        .filter(|(_, (_, updated))| now.saturating_sub(*updated) <= DONE_KEEP_MS)
        .map(|(id, _)| id.clone())
        .collect();
    let mut rollout_state = CodexRolloutState::default();
    walk_rollouts(
        sessions_root,
        0,
        now,
        &indexed_candidates,
        &mut rollout_state,
    );
    let activity = codex_visible_activity(&rollout_state);

    let mut global_hot = 0u128;
    for &ms in activity.values() {
        if ms > global_hot {
            global_hot = ms;
        }
    }

    let mut out = Vec::new();
    for (id, (title, updated)) in map {
        if rollout_state.child_ids.contains(&id) {
            continue;
        }
        let act = *activity.get(&id).unwrap_or(&0);
        let latest = act.max(updated);
        if now.saturating_sub(latest) > DONE_KEEP_MS {
            continue;
        }
        let is_hot = act > 0
            && now.saturating_sub(act) < RUNNING_MS
            && global_hot > 0
            && act + 15_000 >= global_hot;
        if !is_hot && act == 0 && now.saturating_sub(updated) > 2 * 60 * 60 * 1000 {
            continue;
        }
        out.push(Discovered {
            source: Source::Codex,
            session_id: id,
            cwd: sessions_root.display().to_string(),
            title: clean_title(&title, "Codex"),
            updated_at: (latest / 1000) as i64,
            status: if is_hot {
                SessionStatus::Running
            } else {
                SessionStatus::Done
            },
        });
    }
    out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    let running: Vec<_> = out
        .iter()
        .filter(|x| x.status == SessionStatus::Running)
        .cloned()
        .collect();
    let done: Vec<_> = out
        .iter()
        .filter(|x| x.status == SessionStatus::Done)
        .take(5)
        .cloned()
        .collect();
    let mut r = running;
    r.extend(done);
    r
}

#[derive(Default)]
struct CodexRolloutState {
    activity: HashMap<String, u128>,
    child_ids: HashSet<String>,
    parent_by_child: HashMap<String, String>,
}

struct CodexRolloutMeta {
    id: Option<String>,
    parent_id: Option<String>,
    is_child: bool,
}

fn codex_rollout_meta(v: &serde_json::Value) -> Option<CodexRolloutMeta> {
    if v.get("type").and_then(|t| t.as_str()) != Some("session_meta") {
        return None;
    }
    let payload = v.get("payload")?;
    let source_subagent = payload
        .get("source")
        .and_then(|source| source.as_object())
        .is_some_and(|source| source.contains_key("subagent"));
    let parent_id = json_str(payload, "parent_thread_id")
        .map(str::to_string)
        .or_else(|| {
            payload
                .get("source")
                .and_then(|source| source.get("subagent"))
                .and_then(|subagent| {
                    json_str(subagent, "parent_thread_id").or_else(|| {
                        subagent
                            .get("thread_spawn")
                            .and_then(|spawn| json_str(spawn, "parent_thread_id"))
                    })
                })
                .map(str::to_string)
        });
    Some(CodexRolloutMeta {
        id: json_str(payload, "id")
            .or_else(|| json_str(payload, "session_id"))
            .map(str::to_string),
        is_child: parent_id.is_some() || source_subagent,
        parent_id,
    })
}

fn read_codex_rollout_meta(path: &Path) -> Option<CodexRolloutMeta> {
    use std::io::{BufRead, BufReader};

    let file = fs::File::open(path).ok()?;
    let mut reader = BufReader::new(file);
    for _ in 0..8 {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            break;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&line) else {
            continue;
        };
        if let Some(meta) = codex_rollout_meta(&value) {
            return Some(meta);
        }
    }
    None
}

fn record_codex_rollout(path: &Path, mt: u128, state: &mut CodexRolloutState) {
    let filename_id = path
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(extract_uuid);
    let meta = read_codex_rollout_meta(path);
    let id = meta
        .as_ref()
        .and_then(|meta| meta.id.clone())
        .or(filename_id);
    let Some(id) = id else {
        return;
    };

    let entry = state.activity.entry(id.clone()).or_insert(0);
    if mt > *entry {
        *entry = mt;
    }
    if let Some(meta) = meta {
        if meta.is_child {
            state.child_ids.insert(id.clone());
            if let Some(parent_id) = meta.parent_id {
                state.parent_by_child.insert(id, parent_id);
            }
        }
    }
}

fn visible_codex_parent(id: &str, state: &CodexRolloutState) -> Option<String> {
    let mut current = id.to_string();
    let mut seen = HashSet::new();
    while state.child_ids.contains(&current) {
        if !seen.insert(current.clone()) {
            return None;
        }
        current = state.parent_by_child.get(&current)?.clone();
    }
    Some(current)
}

fn codex_visible_activity(state: &CodexRolloutState) -> HashMap<String, u128> {
    let mut visible = HashMap::new();
    for (id, &mt) in &state.activity {
        let Some(visible_id) = visible_codex_parent(id, state) else {
            continue;
        };
        let entry = visible.entry(visible_id).or_insert(0);
        if mt > *entry {
            *entry = mt;
        }
    }
    visible
}

fn walk_rollouts(
    dir: &Path,
    depth: u32,
    now: u128,
    indexed_candidates: &HashSet<String>,
    state: &mut CodexRolloutState,
) {
    if depth > 6 || !dir.is_dir() {
        return;
    }
    let Ok(ents) = fs::read_dir(dir) else {
        return;
    };
    for ent in ents.flatten() {
        let p = ent.path();
        if p.is_dir() {
            walk_rollouts(&p, depth + 1, now, indexed_candidates, state);
            continue;
        }
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !name.starts_with("rollout-") || !name.ends_with(".jsonl") {
            continue;
        }
        let mt = mtime_ms(&p);
        let indexed = extract_uuid(name)
            .as_ref()
            .is_some_and(|id| indexed_candidates.contains(id));
        if now.saturating_sub(mt) > 48 * 60 * 60 * 1000 && !indexed {
            continue;
        }
        record_codex_rollout(&p, mt, state);
    }
}

fn extract_uuid(s: &str) -> Option<String> {
    // crude: find 8-4-4-4-12 pattern
    let re = regex_lite_uuid(s)?;
    Some(re)
}

fn regex_lite_uuid(s: &str) -> Option<String> {
    // find first uuid-like substring
    let bytes = s.as_bytes();
    // scan for pattern xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx
    for i in 0..s.len().saturating_sub(36) {
        let slice = &s[i..i + 36];
        if slice.chars().enumerate().all(|(j, c)| match j {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        }) {
            return Some(slice.to_string());
        }
        let _ = bytes;
    }
    None
}

fn scan_claude() -> Vec<Discovered> {
    let root = home().join(".claude").join("projects");
    scan_claude_root(&root, now_ms())
}

fn scan_claude_root(root: &Path, now: u128) -> Vec<Discovered> {
    if !root.is_dir() {
        return vec![];
    }
    let mut out = Vec::new();
    let Ok(project_ents) = fs::read_dir(root) else {
        return vec![];
    };
    for project_ent in project_ents.flatten() {
        if project_ent.path().is_dir() {
            scan_claude_project(&project_ent.path(), now, &mut out);
        }
    }
    out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    let running: Vec<_> = out
        .iter()
        .filter(|x| x.status == SessionStatus::Running)
        .cloned()
        .collect();
    let done: Vec<_> = out
        .iter()
        .filter(|x| x.status == SessionStatus::Done)
        .take(4)
        .cloned()
        .collect();
    let mut r = running;
    r.extend(done);
    r
}

struct ClaudeMeta {
    title: Option<String>,
    cwd: Option<String>,
    /// True only for a real top-level session (has session metadata or an external
    /// user turn). Sub-agent / sidechain-only transcripts are false and get skipped.
    is_session: bool,
}

/// Read a file fully when small; for huge transcripts read head + tail only so the
/// early title lines and the latest prompt are both captured without loading GBs.
fn read_capped(p: &Path, max: usize) -> String {
    let Ok(meta) = fs::metadata(p) else {
        return String::new();
    };
    if (meta.len() as usize) <= max {
        return fs::read_to_string(p).unwrap_or_default();
    }
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut f) = fs::File::open(p) else {
        return String::new();
    };
    let head_n = max * 3 / 4;
    let tail_n = max - head_n;
    let mut head = vec![0u8; head_n];
    let got = f.read(&mut head).unwrap_or(0);
    head.truncate(got);
    let mut tail = vec![0u8; tail_n];
    let got_t = if f.seek(SeekFrom::End(-(tail_n as i64))).is_ok() {
        f.read(&mut tail).unwrap_or(0)
    } else {
        0
    };
    tail.truncate(got_t);
    let mut s = String::from_utf8_lossy(&head).into_owned();
    s.push('\n');
    s.push_str(&String::from_utf8_lossy(&tail));
    s
}

fn json_str<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    v.get(key)
        .and_then(|x| x.as_str())
        .filter(|s| !s.is_empty())
}

fn user_message_text(v: &serde_json::Value) -> Option<String> {
    let content = v.get("message").and_then(|m| m.get("content"))?;
    let raw = if let Some(s) = content.as_str() {
        s.to_string()
    } else if let Some(arr) = content.as_array() {
        arr.iter()
            .filter_map(|x| {
                x.as_str().map(|s| s.to_string()).or_else(|| {
                    x.get("text")
                        .and_then(|t| t.as_str())
                        .map(|s| s.to_string())
                })
            })
            .collect::<Vec<_>>()
            .join(" ")
    } else {
        String::new()
    };
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("<command-")
        || trimmed.starts_with("<local-command")
        || trimmed.contains("system-reminder")
    {
        return None;
    }
    Some(trimmed.to_string())
}

/// Pull the human thread title out of a Claude transcript. Claude Code writes its
/// own session metadata lines; newest/most-intentional wins:
/// custom-title (user set) > ai-title (generated) > last-prompt > first user text.
fn claude_meta_from_text(text: &str) -> ClaudeMeta {
    let mut custom: Option<String> = None;
    let mut ai: Option<String> = None;
    let mut last_prompt: Option<String> = None;
    let mut first_user: Option<String> = None;
    let mut cwd: Option<String> = None;
    let mut is_session = false;

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if cwd.is_none() {
            if let Some(c) = json_str(&v, "cwd") {
                cwd = Some(c.to_string());
            }
        }
        let is_sidechain = v
            .get("isSidechain")
            .and_then(|b| b.as_bool())
            .unwrap_or(false);
        match v.get("type").and_then(|t| t.as_str()).unwrap_or("") {
            "custom-title" => {
                if !is_sidechain {
                    if let Some(t) = json_str(&v, "customTitle") {
                        custom = Some(t.to_string());
                        is_session = true;
                    }
                }
            }
            "ai-title" => {
                if !is_sidechain {
                    if let Some(t) = json_str(&v, "aiTitle") {
                        ai = Some(t.to_string());
                        is_session = true;
                    }
                }
            }
            "last-prompt" => {
                if !is_sidechain {
                    if let Some(t) = json_str(&v, "lastPrompt") {
                        last_prompt = Some(t.to_string());
                        is_session = true;
                    }
                }
            }
            "user" => {
                let is_external = json_str(&v, "userType")
                    .map(|u| u == "external")
                    .unwrap_or(false);
                if is_external && !is_sidechain {
                    is_session = true;
                    if first_user.is_none() {
                        first_user = user_message_text(&v);
                    }
                }
            }
            _ => {}
        }
    }

    ClaudeMeta {
        title: custom.or(ai).or(last_prompt).or(first_user),
        cwd,
        is_session,
    }
}

fn scan_claude_project(project_dir: &Path, now: u128, out: &mut Vec<Discovered>) {
    let Ok(ents) = fs::read_dir(project_dir) else {
        return;
    };
    for ent in ents.flatten() {
        let p = ent.path();
        // Claude's canonical user transcript is directly below its encoded
        // project directory. Never recurse into <session>/subagents/... (or any
        // other nested workflow directory), even if a child transcript carries
        // title-like records.
        if p.is_dir() {
            continue;
        }
        let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !name.ends_with(".jsonl") {
            continue;
        }
        let mt = mtime_ms(&p);
        if now.saturating_sub(mt) > DONE_KEEP_MS {
            continue;
        }
        let running = now.saturating_sub(mt) < RUNNING_MS;
        let sid = name.trim_end_matches(".jsonl").to_string();

        let meta = claude_meta_from_text(&read_capped(&p, 4 * 1024 * 1024));
        // Skip sub-agent / non-session transcripts so they never show as extra sessions.
        if !meta.is_session {
            continue;
        }

        let fallback = if running {
            "Claude - Running"
        } else {
            "Claude - Done"
        };
        let title = meta
            .title
            .as_deref()
            .map(|t| clean_title(t, fallback))
            .unwrap_or_else(|| fallback.to_string());
        let cwd = meta
            .cwd
            .unwrap_or_else(|| project_dir.display().to_string());

        out.push(Discovered {
            source: Source::Claude,
            session_id: sid,
            cwd,
            title,
            updated_at: (mt / 1000) as i64,
            status: if running {
                SessionStatus::Running
            } else {
                SessionStatus::Done
            },
        });
    }
}

fn urlencoding_approx_decode(s: &str) -> String {
    // C%3A... -> C:\Users\...
    let mut out = String::new();
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = &s[i + 1..i + 3];
            if let Ok(v) = u8::from_str_radix(hex, 16) {
                out.push(v as char);
                i += 3;
                continue;
            }
        }
        out.push(b[i] as char);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TestDir {
        path: PathBuf,
    }

    impl TestDir {
        fn new(label: &str) -> Self {
            let path =
                std::env::temp_dir().join(format!("bondsmiths-scan-{label}-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).expect("create fixture root");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }

        fn write(&self, relative: &str, contents: &str) {
            let path = self.path.join(relative);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).expect("create fixture directory");
            }
            fs::write(path, contents).expect("write fixture");
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    #[test]
    fn grok_scan_excludes_all_subagent_forms_but_keeps_fork() {
        let fixture = TestDir::new("grok");
        let cwd = "C%3A%5Cwork";

        fixture.write(
            &format!("{cwd}/parent/summary.json"),
            r#"{"generated_title":"Parent task"}"#,
        );
        fixture.write(&format!("{cwd}/parent/updates.jsonl"), "{}\n");
        fixture.write(
            &format!("{cwd}/parent/subagents/path-child/meta.json"),
            "{}",
        );

        fixture.write(
            &format!("{cwd}/path-child/summary.json"),
            r#"{"generated_title":"Path child"}"#,
        );
        fixture.write(&format!("{cwd}/path-child/updates.jsonl"), "{}\n");

        fixture.write(
            &format!("{cwd}/kind-child/summary.json"),
            r#"{"session_kind":"SubAgent_Fork","generated_title":"Kind child"}"#,
        );
        fixture.write(&format!("{cwd}/kind-child/updates.jsonl"), "{}\n");

        fixture.write(
            &format!("{cwd}/ordinary-fork/summary.json"),
            r#"{"session_kind":"fork","generated_title":"Ordinary fork"}"#,
        );
        fixture.write(&format!("{cwd}/ordinary-fork/updates.jsonl"), "{}\n");

        let found = scan_grok_root(fixture.path(), now_ms());
        let ids: HashSet<_> = found
            .iter()
            .map(|session| session.session_id.as_str())
            .collect();
        assert_eq!(ids, HashSet::from(["parent", "ordinary-fork"]));
    }

    #[test]
    fn grok_parent_resolver_follows_child_chain_and_keeps_top_level() {
        let fixture = TestDir::new("grok-parent");
        let cwd = "C%3A%5Cwork";
        fixture.write(
            &format!("{cwd}/top/subagents/middle/meta.json"),
            r#"{"parent_session_id":"top","child_session_id":"middle"}"#,
        );
        fixture.write(
            &format!("{cwd}/middle/subagents/leaf/meta.json"),
            r#"{"parent_session_id":"middle","child_session_id":"leaf","subagent_id":"leaf-alias"}"#,
        );

        assert_eq!(
            resolve_grok_top_level_session_id_at(fixture.path(), "leaf"),
            "top"
        );
        assert_eq!(
            resolve_grok_top_level_session_id_at(fixture.path(), "middle"),
            "top"
        );
        assert_eq!(
            resolve_grok_top_level_session_id_at(fixture.path(), "leaf-alias"),
            "top"
        );
        assert_eq!(
            resolve_grok_top_level_session_id_at(fixture.path(), "top"),
            "top"
        );
        assert_eq!(
            resolve_grok_top_level_session_id_at(fixture.path(), "ordinary-fork"),
            "ordinary-fork"
        );
    }

    #[test]
    fn grok_child_directory_without_meta_is_reserved_as_child() {
        let fixture = TestDir::new("grok-meta-race");
        let child_dir = fixture.path().join("C%3A%5Cwork/top/subagents/child");
        fs::create_dir_all(&child_dir).expect("create child directory");

        let index = collect_grok_subagent_index(fixture.path());
        assert!(index.child_ids.contains("child"));
        assert_eq!(
            resolve_grok_top_level_session_id_at(fixture.path(), "child"),
            "child"
        );
    }

    #[test]
    fn codex_scan_excludes_children_folds_activity_and_keeps_user_fork() {
        let fixture = TestDir::new("codex");
        let parent = "11111111-1111-4111-8111-111111111111";
        let child = "22222222-2222-4222-8222-222222222222";
        let fork = "33333333-3333-4333-8333-333333333333";
        let source_child = "44444444-4444-4444-8444-444444444444";
        let stamp = chrono::Utc::now().to_rfc3339();
        let index = [
            (parent, "Parent task"),
            (child, "Indexed child"),
            (fork, "User fork"),
            (source_child, "Guardian child"),
        ]
        .into_iter()
        .map(|(id, title)| {
            serde_json::json!({
                "id": id,
                "thread_name": title,
                "updated_at": stamp,
            })
            .to_string()
        })
        .collect::<Vec<_>>()
        .join("\n");
        fixture.write("session_index.jsonl", &index);

        let rollout_dir = "sessions/2026/07/19";
        fixture.write(
            &format!("{rollout_dir}/rollout-{child}.jsonl"),
            &serde_json::json!({
                "type": "session_meta",
                "payload": {
                    "id": child,
                    "parent_thread_id": parent,
                    "source": "vscode",
                }
            })
            .to_string(),
        );
        fixture.write(
            &format!("{rollout_dir}/rollout-{fork}.jsonl"),
            &serde_json::json!({
                "type": "session_meta",
                "payload": {
                    "id": fork,
                    "forked_from_id": parent,
                    "source": "vscode",
                }
            })
            .to_string(),
        );
        fixture.write(
            &format!("{rollout_dir}/rollout-{source_child}.jsonl"),
            &serde_json::json!({
                "type": "session_meta",
                "payload": {
                    "id": source_child,
                    "parent_thread_id": "",
                    "source": {"subagent": {"other": "guardian"}},
                }
            })
            .to_string(),
        );

        let found = scan_codex_paths(
            &fixture.path().join("session_index.jsonl"),
            &fixture.path().join("sessions"),
            now_ms(),
        );
        let by_id: HashMap<_, _> = found
            .iter()
            .map(|session| (session.session_id.as_str(), session.status.clone()))
            .collect();

        assert_eq!(by_id.len(), 2);
        assert_eq!(by_id.get(parent), Some(&SessionStatus::Running));
        assert_eq!(by_id.get(fork), Some(&SessionStatus::Running));
        assert!(!by_id.contains_key(child), "indexed child must be excluded");
        assert!(
            !by_id.contains_key(source_child),
            "source.subagent child must be excluded"
        );
    }

    #[test]
    fn claude_scan_only_accepts_top_level_non_sidechain_transcripts() {
        let fixture = TestDir::new("claude");
        let project = "C--work";
        fixture.write(
            &format!("{project}/top-level.jsonl"),
            r#"{"type":"user","userType":"external","cwd":"C:\\work","message":{"role":"user","content":"Top-level task"}}"#,
        );
        fixture.write(
            &format!("{project}/top-level/subagents/agent-child.jsonl"),
            r#"{"type":"custom-title","customTitle":"Nested child"}"#,
        );
        fixture.write(
            &format!("{project}/archive/nested.jsonl"),
            r#"{"type":"user","userType":"external","message":{"role":"user","content":"Nested task"}}"#,
        );
        fixture.write(
            &format!("{project}/sidechain.jsonl"),
            concat!(
                r#"{"type":"custom-title","customTitle":"Side title","isSidechain":true}"#,
                "\n",
                r#"{"type":"user","userType":"external","isSidechain":true,"message":{"role":"user","content":"Side task"}}"#,
            ),
        );

        let found = scan_claude_root(fixture.path(), now_ms());
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].session_id, "top-level");
        assert_eq!(found[0].title, "Top-level task");
    }

    #[test]
    fn title_prefers_custom_over_ai() {
        let text = concat!(
            r#"{"type":"ai-title","aiTitle":"Generated name","sessionId":"s"}"#,
            "\n",
            r#"{"type":"custom-title","customTitle":"My title","sessionId":"s"}"#,
            "\n",
            r#"{"type":"user","userType":"external","message":{"role":"user","content":"hello"}}"#,
        );
        let m = claude_meta_from_text(text);
        assert_eq!(m.title.as_deref(), Some("My title"));
        assert!(m.is_session);
    }

    #[test]
    fn title_falls_back_ai_then_prompt_then_user() {
        let ai = claude_meta_from_text(concat!(
            r#"{"type":"ai-title","aiTitle":"Gen"}"#,
            "\n",
            r#"{"type":"last-prompt","lastPrompt":"do it"}"#,
        ));
        assert_eq!(ai.title.as_deref(), Some("Gen"));

        let prompt =
            claude_meta_from_text(r#"{"type":"last-prompt","lastPrompt":"just the prompt"}"#);
        assert_eq!(prompt.title.as_deref(), Some("just the prompt"));
        assert!(prompt.is_session);
    }

    #[test]
    fn subagent_only_transcript_is_not_a_session() {
        let text = concat!(
            r#"{"type":"user","isSidechain":true,"message":{"role":"user","content":"internal task"}}"#,
            "\n",
            r#"{"type":"assistant","isSidechain":true,"message":{"role":"assistant","content":"ok"}}"#,
        );
        let m = claude_meta_from_text(text);
        assert!(
            !m.is_session,
            "sidechain-only transcript must not count as a session"
        );
        assert!(m.title.is_none());
    }

    #[test]
    fn external_user_turn_marks_session_and_captures_cwd() {
        let text = r#"{"type":"user","userType":"external","cwd":"C:\\proj","message":{"role":"user","content":"hi there"}}"#;
        let m = claude_meta_from_text(text);
        assert!(m.is_session);
        assert_eq!(m.cwd.as_deref(), Some(r"C:\proj"));
    }

    #[test]
    fn command_wrapper_user_text_is_skipped_as_title() {
        // A command-wrapper user line still marks a session but isn't used as a title.
        let text = r#"{"type":"user","userType":"external","message":{"role":"user","content":"<command-name>/goal</command-name>"}}"#;
        let m = claude_meta_from_text(text);
        assert!(m.is_session);
        assert!(m.title.is_none());
    }
}
