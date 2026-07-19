use bondsmiths_protocol::{
    apply_session, AppSnapshot, Decision, DecisionKind, Envelope, EventKind, PendingDecisionView,
    Session, SessionStatus, Source,
};
use parking_lot::Mutex;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{self, Sender};
use uuid::Uuid;

pub struct AppState {
    inner: Mutex<Inner>,
}

struct Inner {
    sessions: HashMap<String, Session>,
    pending: VecDeque<PendingEntry>,
}

struct PendingEntry {
    view: PendingDecisionView,
    sender: Option<Sender<Decision>>,
}

impl AppState {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                sessions: HashMap::new(),
                pending: VecDeque::new(),
            }),
        }
    }

    fn key(source: &Source, session_id: &str) -> String {
        let s = match source {
            Source::Claude => "claude",
            Source::Codex => "codex",
            Source::Grok => "grok",
        };
        format!("{s}:{session_id}")
    }

    pub fn apply(&self, env: Envelope) -> AppSnapshot {
        self.apply_with_sender(env, None, None)
    }

    pub fn apply_with_sender(
        &self,
        env: Envelope,
        sender: Option<Sender<Decision>>,
        raw_session_id: Option<String>,
    ) -> AppSnapshot {
        let mut g = self.inner.lock();
        let k = Self::key(&env.source, &env.session_id);
        let prev = g.sessions.get(&k).cloned();
        let next = apply_session(prev, &env);
        g.sessions.insert(k, next);
        if env.event == EventKind::Permission && env.needs_decision {
            let raw_session_id = raw_session_id.unwrap_or_else(|| env.session_id.clone());
            let routed_parent_session_id =
                (raw_session_id != env.session_id).then(|| env.session_id.clone());
            Self::insert_pending_locked(
                &mut g,
                Self::pending_view(&env, raw_session_id, routed_parent_session_id),
                sender,
            );
        }
        Self::refresh_status_locked(&mut g, &env.source, &env.session_id);
        Self::snapshot_locked(&g)
    }

    pub fn queue_pending(
        &self,
        env: Envelope,
        sender: Option<Sender<Decision>>,
        raw_session_id: String,
    ) -> AppSnapshot {
        let mut g = self.inner.lock();
        let view = Self::pending_view(&env, raw_session_id, None);
        Self::insert_pending_locked(&mut g, view, sender);
        Self::snapshot_locked(&g)
    }

    pub fn reconcile_source(&self, source: Source, visible_session_ids: &HashSet<String>) {
        let mut g = self.inner.lock();
        let pending_session_ids: HashSet<String> = g
            .pending
            .iter()
            .filter(|entry| entry.view.source == source)
            .map(|entry| {
                entry
                    .view
                    .routed_parent_session_id
                    .as_deref()
                    .unwrap_or(&entry.view.raw_session_id)
                    .to_string()
            })
            .collect();
        g.sessions.retain(|_, session| {
            session.source != source
                || visible_session_ids.contains(&session.session_id)
                || pending_session_ids.contains(&session.session_id)
        });
    }

    fn pending_view(
        env: &Envelope,
        raw_session_id: String,
        routed_parent_session_id: Option<String>,
    ) -> PendingDecisionView {
        let permission =
            env.permission
                .clone()
                .unwrap_or_else(|| bondsmiths_protocol::PermissionInfo {
                    tool: "unknown".into(),
                    detail: String::new(),
                    raw: serde_json::Value::Null,
                });
        PendingDecisionView {
            id: env.id.to_string(),
            source: env.source.clone(),
            raw_session_id,
            routed_parent_session_id,
            tool: permission.tool,
            detail: permission.detail,
            created_at: env.ts,
        }
    }

    fn insert_pending_locked(
        g: &mut Inner,
        view: PendingDecisionView,
        sender: Option<Sender<Decision>>,
    ) {
        if let Some(existing) = g.pending.iter_mut().find(|entry| entry.view.id == view.id) {
            if sender.is_some() {
                existing.sender = sender;
            }
            existing.view = view;
        } else {
            g.pending.push_back(PendingEntry { view, sender });
        }
    }

    pub fn snapshot(&self) -> AppSnapshot {
        let g = self.inner.lock();
        Self::snapshot_locked(&g)
    }

    fn snapshot_locked(g: &Inner) -> AppSnapshot {
        let mut v: Vec<_> = g.sessions.values().cloned().collect();
        v.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        AppSnapshot {
            sessions: v,
            pending: g.pending.iter().map(|entry| entry.view.clone()).collect(),
        }
    }

    fn refresh_status_locked(g: &mut Inner, source: &Source, session_id: &str) {
        let has_pending = g.pending.iter().any(|entry| {
            entry.view.source == *source
                && entry
                    .view
                    .routed_parent_session_id
                    .as_deref()
                    .unwrap_or(&entry.view.raw_session_id)
                    == session_id
        });
        if let Some(session) = g.sessions.get_mut(&Self::key(source, session_id)) {
            if has_pending {
                session.status = SessionStatus::Waiting;
            } else if session.status == SessionStatus::Waiting {
                session.status = SessionStatus::Running;
            }
        }
    }

    pub fn submit_decision(&self, id: &str, decision: DecisionKind) -> bool {
        let mut g = self.inner.lock();
        let payload = Decision {
            id: Uuid::parse_str(id).unwrap_or_else(|_| Uuid::nil()),
            decision,
            reason: None,
        };
        let Some(index) = g.pending.iter().position(|entry| entry.view.id == id) else {
            return false;
        };
        let entry = g.pending.remove(index).expect("pending index exists");
        if let Some(tx) = entry.sender {
            let _ = tx.send(payload);
        }
        let session_id = entry
            .view
            .routed_parent_session_id
            .as_deref()
            .unwrap_or(&entry.view.raw_session_id)
            .to_string();
        Self::refresh_status_locked(&mut g, &entry.view.source, &session_id);
        true
    }

    pub fn inject_debug_permission(&self, source: Source) -> AppSnapshot {
        let env = Envelope {
            v: 1,
            id: Uuid::new_v4(),
            ts: chrono::Utc::now().timestamp(),
            source: source.clone(),
            session_id: format!(
                "debug-{}",
                match source {
                    Source::Claude => "claude",
                    Source::Codex => "codex",
                    Source::Grok => "grok",
                }
            ),
            cwd: String::new(),
            event: bondsmiths_protocol::EventKind::Permission,
            summary: "debug · permission".into(),
            permission: Some(bondsmiths_protocol::PermissionInfo {
                tool: "Edit".into(),
                detail: "src/demo.ts".into(),
                raw: serde_json::json!({"debug": true}),
            }),
            needs_decision: true,
            stable_title: false,
        };
        self.apply(env)
    }
}

pub fn channel() -> (Sender<Decision>, mpsc::Receiver<Decision>) {
    mpsc::channel()
}

#[cfg(test)]
mod tests {
    use super::*;
    use bondsmiths_protocol::{PermissionInfo, Source};

    fn permission(id: u128, session_id: &str, ts: i64) -> Envelope {
        Envelope {
            v: 1,
            id: Uuid::from_u128(id),
            ts,
            source: Source::Claude,
            session_id: session_id.into(),
            cwd: String::new(),
            event: EventKind::Permission,
            summary: format!("permission-{id}"),
            permission: Some(PermissionInfo {
                tool: "Bash".into(),
                detail: format!("command-{id}"),
                raw: serde_json::json!({}),
            }),
            needs_decision: true,
            stable_title: false,
        }
    }

    #[test]
    fn same_session_keeps_multiple_pending_decisions_and_waiting_status() {
        let state = AppState::new();
        let (tx1, rx1) = channel();
        let (tx2, _rx2) = channel();
        state.apply_with_sender(permission(1, "session", 1), Some(tx1), None);
        let snapshot = state.apply_with_sender(permission(2, "session", 2), Some(tx2), None);

        assert_eq!(snapshot.pending.len(), 2);
        assert_eq!(snapshot.sessions[0].status, SessionStatus::Waiting);

        assert!(state.submit_decision(&Uuid::from_u128(1).to_string(), DecisionKind::Allow));
        let snapshot = state.snapshot();
        assert_eq!(snapshot.pending.len(), 1);
        assert_eq!(snapshot.sessions[0].status, SessionStatus::Waiting);
        assert_eq!(rx1.recv().unwrap().decision, DecisionKind::Allow);
    }

    #[test]
    fn duplicate_pending_uuid_is_not_inserted_twice() {
        let state = AppState::new();
        let env = permission(3, "session", 1);
        state.apply(env.clone());
        let snapshot = state.apply(env);

        assert_eq!(snapshot.pending.len(), 1);
    }

    #[test]
    fn different_sessions_have_independent_pending_entries() {
        let state = AppState::new();
        for (id, session) in [(4, "one"), (5, "two"), (6, "three")] {
            state.apply(permission(id, session, id as i64));
        }

        assert_eq!(state.snapshot().pending.len(), 3);
        assert!(state.submit_decision(&Uuid::from_u128(5).to_string(), DecisionKind::Deny));
        assert_eq!(state.snapshot().pending.len(), 2);
    }

    #[test]
    fn scan_update_does_not_clear_live_pending() {
        let state = AppState::new();
        state.apply(permission(7, "session", 1));
        state.apply(Envelope {
            v: 1,
            id: Uuid::from_u128(8),
            ts: 2,
            source: Source::Claude,
            session_id: "session".into(),
            cwd: String::new(),
            event: EventKind::ToolStart,
            summary: "Read".into(),
            permission: None,
            needs_decision: false,
            stable_title: false,
        });

        let snapshot = state.snapshot();
        assert_eq!(snapshot.pending.len(), 1);
        assert_eq!(snapshot.sessions[0].status, SessionStatus::Waiting);
    }

    #[test]
    fn stable_title_is_not_overwritten_by_live_activity_summary() {
        let state = AppState::new();
        let mut discovered = permission(9, "session", 1);
        discovered.event = EventKind::ToolStart;
        discovered.summary = "Stable conversation title".into();
        discovered.permission = None;
        discovered.needs_decision = false;
        discovered.stable_title = true;
        state.apply(discovered);

        let mut activity = permission(10, "session", 2);
        activity.event = EventKind::SessionStart;
        activity.summary = "session_start".into();
        activity.permission = None;
        activity.needs_decision = false;
        activity.stable_title = false;
        let snapshot = state.apply(activity);

        assert_eq!(snapshot.sessions[0].title, "Stable conversation title");
    }

    #[test]
    fn provider_reconciliation_prunes_stale_rows_but_keeps_pending_parent() {
        let state = AppState::new();
        let mut stale = permission(11, "stale", 1);
        stale.event = EventKind::ToolStart;
        stale.summary = "Stale".into();
        stale.permission = None;
        stale.needs_decision = false;
        stale.stable_title = true;
        state.apply(stale);
        state.apply(permission(12, "waiting", 2));

        state.reconcile_source(Source::Claude, &HashSet::new());
        let snapshot = state.snapshot();
        assert_eq!(snapshot.sessions.len(), 1);
        assert_eq!(snapshot.sessions[0].session_id, "waiting");
        assert_eq!(snapshot.pending.len(), 1);
    }

    #[test]
    fn unresolved_pending_can_be_queued_without_creating_a_child_row() {
        let state = AppState::new();
        let mut env = permission(13, "child", 1);
        env.source = Source::Grok;
        let snapshot = state.queue_pending(env, None, "child".into());

        assert!(snapshot.sessions.is_empty());
        assert_eq!(snapshot.pending.len(), 1);
        assert_eq!(snapshot.pending[0].raw_session_id, "child");
        assert!(snapshot.pending[0].routed_parent_session_id.is_none());
    }
}
