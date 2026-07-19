//! Shared Envelope / Decision / Session — single source of truth for hooks + app.
use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub const DEFAULT_BRIDGE_PORT: u16 = 19523;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Claude,
    Codex,
    Grok,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum EventKind {
    SessionStart,
    Prompt,
    ToolStart,
    ToolEnd,
    Permission,
    Stop,
    Notification,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum SessionStatus {
    Running,
    Waiting,
    Done,
    Error,
    Stale,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DecisionKind {
    Allow,
    Deny,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PermissionInfo {
    pub tool: String,
    pub detail: String,
    #[serde(default)]
    pub raw: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Envelope {
    pub v: u32,
    pub id: Uuid,
    pub ts: i64,
    pub source: Source,
    pub session_id: String,
    #[serde(default)]
    pub cwd: String,
    pub event: EventKind,
    #[serde(default)]
    pub summary: String,
    #[serde(default)]
    pub permission: Option<PermissionInfo>,
    #[serde(default)]
    pub needs_decision: bool,
    #[serde(default)]
    pub stable_title: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Decision {
    pub id: Uuid,
    pub decision: DecisionKind,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Session {
    pub session_id: String,
    pub source: Source,
    pub title: String,
    pub cwd: String,
    pub status: SessionStatus,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PendingDecisionView {
    pub id: String,
    pub source: Source,
    pub raw_session_id: String,
    #[serde(default)]
    pub routed_parent_session_id: Option<String>,
    pub tool: String,
    pub detail: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AppSnapshot {
    pub sessions: Vec<Session>,
    pub pending: Vec<PendingDecisionView>,
}

pub fn encode_line<T: Serialize>(value: &T) -> Result<String, serde_json::Error> {
    let mut s = serde_json::to_string(value)?;
    s.push('\n');
    Ok(s)
}

pub fn decode_line<T: for<'de> Deserialize<'de>>(line: &str) -> Result<T, serde_json::Error> {
    serde_json::from_str(line.trim())
}

pub fn apply_session(existing: Option<Session>, env: &Envelope) -> Session {
    let mut s = existing.unwrap_or(Session {
        session_id: env.session_id.clone(),
        source: env.source.clone(),
        title: if !env.stable_title || env.summary.is_empty() {
            env.session_id.clone()
        } else {
            env.summary.clone()
        },
        cwd: env.cwd.clone(),
        status: SessionStatus::Running,
        updated_at: env.ts,
    });
    s.updated_at = env.ts;
    s.source = env.source.clone();
    if !env.session_id.is_empty() {
        s.session_id = env.session_id.clone();
    }
    if !env.cwd.is_empty() {
        s.cwd = env.cwd.clone();
    }
    if env.stable_title && !env.summary.is_empty() {
        s.title = env.summary.clone();
    }
    match env.event {
        EventKind::Permission => {
            s.status = SessionStatus::Waiting;
        }
        EventKind::Stop => {
            s.status = SessionStatus::Done;
        }
        EventKind::Error => {
            s.status = SessionStatus::Error;
        }
        _ => {
            if s.status != SessionStatus::Waiting {
                s.status = SessionStatus::Running;
            }
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permission_sets_waiting() {
        let env = Envelope {
            v: 1,
            id: Uuid::nil(),
            ts: 1,
            source: Source::Grok,
            session_id: "s1".into(),
            cwd: r"C:\x".into(),
            event: EventKind::Permission,
            summary: "Edit a.ts".into(),
            permission: Some(PermissionInfo {
                tool: "Edit".into(),
                detail: "a.ts".into(),
                raw: serde_json::json!({}),
            }),
            needs_decision: true,
            stable_title: false,
        };
        let s = apply_session(None, &env);
        assert_eq!(s.status, SessionStatus::Waiting);
    }
}
