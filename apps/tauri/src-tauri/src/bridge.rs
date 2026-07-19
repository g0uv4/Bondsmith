//! TCP bridge on 127.0.0.1:19523 — same Envelope/Decision protocol as Electron Phase 1.
use bondsmiths_protocol::{
    decode_line, encode_line, Decision, DecisionKind, Envelope, EventKind, Source,
    DEFAULT_BRIDGE_PORT,
};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::thread;
use std::time::Duration;
use tauri::{AppHandle, Emitter};

use crate::scan::resolve_grok_live_parent;
use crate::state::{channel, AppState};

const BRIDGE_READ_TIMEOUT: Duration = Duration::from_secs(130);
const BRIDGE_DECISION_TIMEOUT: Duration = Duration::from_secs(110);

fn needs_live_decision(env: &Envelope) -> bool {
    env.needs_decision && matches!(env.event, EventKind::Permission)
}

fn should_apply_live(env: &Envelope) -> bool {
    // Grok's current hook registration emits lifecycle/tool status only. Disk
    // discovery is authoritative for its session rows and filters child IDs;
    // applying live status here would leave a permanent grok:<child> row.
    !matches!(env.source, Source::Grok) || needs_live_decision(env)
}

#[cfg(test)]
fn route_live_session_with(
    mut env: Envelope,
    resolve_grok_parent: impl FnOnce(&str) -> String,
) -> Envelope {
    if matches!(env.source, Source::Grok) && needs_live_decision(&env) {
        let session_id = env.session_id.clone();
        env.session_id = resolve_grok_parent(&session_id);
    }
    env
}

pub fn start_bridge(app: AppHandle, state: Arc<AppState>) {
    thread::spawn(move || {
        let addr = format!("127.0.0.1:{DEFAULT_BRIDGE_PORT}");
        let listener = match TcpListener::bind(&addr) {
            Ok(l) => {
                // No console println — GUI subsystem app; emit event for UI/debug only.
                let _ = app.emit("bridge://ready", &addr);
                l
            }
            Err(_e) => {
                return;
            }
        };
        for stream in listener.incoming() {
            match stream {
                Ok(s) => {
                    let app2 = app.clone();
                    let st = Arc::clone(&state);
                    thread::spawn(move || handle_client(s, app2, st));
                }
                Err(_e) => {
                    // transient accept errors — ignore quietly
                }
            }
        }
    });
}

fn handle_client(stream: TcpStream, app: AppHandle, state: Arc<AppState>) {
    let _ = stream.set_read_timeout(Some(BRIDGE_READ_TIMEOUT));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let mut reader = match stream.try_clone() {
        Ok(s) => BufReader::new(s),
        Err(_) => return,
    };
    let mut writer = stream;

    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    let env: Envelope = match decode_line(&line) {
        Ok(e) => e,
        Err(_) => return,
    };

    let needs = needs_live_decision(&env);
    if !should_apply_live(&env) {
        return;
    }
    let raw_session_id = env.session_id.clone();
    let grok_parent = if matches!(env.source, Source::Grok) && needs {
        resolve_grok_live_parent(&raw_session_id)
    } else {
        None
    };
    let unresolved_grok_parent =
        matches!(env.source, Source::Grok) && needs && grok_parent.is_none();
    let mut env = env;
    if let Some(parent) = grok_parent {
        env.session_id = parent;
    }
    let id = env.id;

    let rx = if needs {
        let (tx, rx) = channel();
        let snapshot = if unresolved_grok_parent {
            // A child directory can exist before meta.json identifies its
            // parent. Keep the decision visible without creating a child row.
            state.queue_pending(env, Some(tx), raw_session_id)
        } else {
            state.apply_with_sender(env, Some(tx), Some(raw_session_id))
        };
        let _ = app.emit("sessions://update", &snapshot);
        Some(rx)
    } else {
        let snapshot = state.apply_with_sender(env, None, Some(raw_session_id));
        let _ = app.emit("sessions://update", &snapshot);
        None
    };

    let Some(rx) = rx else {
        return;
    };

    // Block until UI decides or timeout (hooks CLI also times out). A missed
    // decision is denied; it must never silently become an Allow.
    let decision = match rx.recv_timeout(BRIDGE_DECISION_TIMEOUT) {
        Ok(d) => d,
        Err(_) => Decision {
            id,
            decision: DecisionKind::Deny,
            reason: Some("timeout".into()),
        },
    };

    // Clear pending if still registered
    let _ = state.submit_decision(&id.to_string(), decision.decision.clone());
    let snapshot = state.snapshot();
    let _ = app.emit("sessions://update", &snapshot);

    if let Ok(out) = encode_line(&decision) {
        let _ = writer.write_all(out.as_bytes());
        let _ = writer.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::AppState;
    use uuid::Uuid;

    fn envelope(source: Source, event: EventKind, needs_decision: bool) -> Envelope {
        Envelope {
            v: 1,
            id: Uuid::nil(),
            ts: 1,
            source,
            session_id: "session".into(),
            cwd: String::new(),
            event,
            summary: String::new(),
            permission: None,
            needs_decision,
            stable_title: false,
        }
    }

    #[test]
    fn grok_live_status_is_left_to_disk_discovery() {
        assert!(!should_apply_live(&envelope(
            Source::Grok,
            EventKind::ToolStart,
            false
        )));
        assert!(!should_apply_live(&envelope(
            Source::Grok,
            EventKind::Notification,
            false
        )));
    }

    #[test]
    fn live_permissions_and_claude_status_are_preserved() {
        assert!(should_apply_live(&envelope(
            Source::Grok,
            EventKind::Permission,
            true
        )));
        assert!(should_apply_live(&envelope(
            Source::Claude,
            EventKind::ToolStart,
            false
        )));
    }

    #[test]
    fn grok_child_permission_is_applied_only_to_parent_row() {
        let child = "child-session";
        let parent = "parent-session";
        let mut permission = envelope(Source::Grok, EventKind::Permission, true);
        permission.session_id = child.into();

        let routed = route_live_session_with(permission, |_| parent.into());
        let snapshot = AppState::new().apply(routed);

        assert_eq!(snapshot.sessions.len(), 1);
        assert_eq!(snapshot.sessions[0].session_id, parent);
        assert!(snapshot
            .sessions
            .iter()
            .all(|session| session.session_id != child));
    }

    #[test]
    fn grok_top_level_permission_keeps_its_session_id() {
        let top_level = "top-level-session";
        let mut permission = envelope(Source::Grok, EventKind::Permission, true);
        permission.session_id = top_level.into();

        let routed = route_live_session_with(permission, str::to_string);

        assert_eq!(routed.session_id, top_level);
    }
}
