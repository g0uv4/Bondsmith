//! Lightweight hooks binary — agent stdin → TCP bridge → decision stdout.
//! Fail-open: if Bondsmiths is not running, exit 0 and never block the agent.
use bondsmiths_protocol::{
    decode_line, encode_line, Decision, DecisionKind, Envelope, EventKind, PermissionInfo, Source,
    DEFAULT_BRIDGE_PORT,
};
use clap::Parser;
use serde_json::{json, Value};
use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use uuid::Uuid;

#[derive(Parser, Debug)]
#[command(name = "bondsmiths-hooks")]
struct Args {
    #[arg(long, default_value = "claude")]
    source: String,
    #[arg(long, default_value_t = 120_000)]
    timeout_ms: u64,
    #[arg(long, default_value_t = DEFAULT_BRIDGE_PORT)]
    port: u16,
}

fn parse_source(s: &str) -> Source {
    match s.to_ascii_lowercase().as_str() {
        "codex" => Source::Codex,
        "grok" => Source::Grok,
        _ => Source::Claude,
    }
}

fn str_field(v: &Value, keys: &[&str]) -> String {
    for k in keys {
        if let Some(s) = v.get(*k).and_then(|x| x.as_str()) {
            if !s.is_empty() {
                return s.to_string();
            }
        }
    }
    String::new()
}

fn now_ts() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Tools that ride the permission channel without gating access to anything.
/// They must never become a blocking approval card.
const NON_GATING_TOOLS: &[&str] = &["askuserquestion"];

fn is_non_gating_tool(tool: &str) -> bool {
    let tool = tool.to_ascii_lowercase();
    NON_GATING_TOOLS.contains(&tool.as_str())
}

fn normalize(source: Source, raw: &Value) -> Envelope {
    let session_id = {
        let s = str_field(raw, &["session_id", "sessionId", "thread_id", "id"]);
        if s.is_empty() {
            // Stable fallback so events without a session_id fold into one entry
            // instead of spawning a new phantom session each time.
            "unknown".to_string()
        } else {
            s
        }
    };
    let cwd = str_field(
        raw,
        &["cwd", "working_directory", "workDir", "workspaceRoot"],
    );
    let tool = str_field(raw, &["tool_name", "toolName", "tool"]);
    // `agent_id` is present only when the hook fires inside a sub-agent; `agent_type`
    // is that sub-agent's name. Sub-agent calls carry the parent `session_id`, so they
    // already fold into one session — we only use this to label who is asking.
    let agent_id = str_field(raw, &["agent_id", "agentId"]);
    let agent_type = str_field(raw, &["agent_type", "agentType"]);
    let sub_label = if agent_id.is_empty() {
        String::new()
    } else if agent_type.is_empty() {
        "subagent".to_string()
    } else {
        agent_type
    };
    let hook_event =
        str_field(raw, &["hook_event_name", "hookEventName", "event", "type"]).to_ascii_lowercase();

    // Only a real permission dialog needs the user to decide. `PreToolUse` fires
    // before EVERY tool call (including each sub-agent tool), so treating it as an
    // approval made the island ask to approve everything — status only instead.
    let is_permission_event = hook_event.contains("permissionrequest")
        || (hook_event.contains("permission")
            && !hook_event.contains("denied")
            && !hook_event.contains("mode"));
    // Some tools arrive on the permission channel without gating anything —
    // `AskUserQuestion` is the agent asking the user a question, not requesting
    // access. Blocking on those is actively harmful: the bridge's decision
    // timeout is fail-closed, so an unattended question is denied and lost.
    let is_permission = is_permission_event && !is_non_gating_tool(&tool);
    let is_pre_tool = hook_event.contains("pretool") || hook_event == "pre_tool_use";
    let is_stop = hook_event == "stop" || hook_event.contains("sessionend");

    let (event, needs_decision, permission, summary) = if is_permission {
        let input = raw
            .get("tool_input")
            .or_else(|| raw.get("toolInput"))
            .cloned()
            .unwrap_or(Value::Object(Default::default()));
        let detail = str_field(
            &input,
            &["file_path", "filePath", "path", "command", "target_file"],
        );
        let prefix = if sub_label.is_empty() {
            String::new()
        } else {
            format!("{sub_label} · ")
        };
        let summary = format!(
            "{prefix}{} · {}",
            if tool.is_empty() { "tool" } else { &tool },
            if detail.is_empty() {
                "permission"
            } else {
                &detail
            }
        );
        (
            EventKind::Permission,
            true,
            Some(PermissionInfo {
                tool: if tool.is_empty() {
                    "unknown".into()
                } else {
                    tool
                },
                detail,
                raw: raw.clone(),
            }),
            summary,
        )
    } else if is_pre_tool {
        // Tool activity (main agent or sub-agent) — status only, never blocks.
        let label = if tool.is_empty() {
            "tool".to_string()
        } else {
            tool
        };
        let summary = if sub_label.is_empty() {
            label
        } else {
            format!("{sub_label}: {label}")
        };
        (EventKind::ToolStart, false, None, summary)
    } else if is_stop {
        (EventKind::Stop, false, None, "stop".into())
    } else if hook_event.contains("session") && hook_event.contains("start") {
        (EventKind::SessionStart, false, None, "session_start".into())
    } else if hook_event.contains("prompt") {
        (
            EventKind::Prompt,
            false,
            None,
            str_field(raw, &["prompt", "message"]),
        )
    } else {
        // PostToolUse / SubagentStop / Notification, etc. — status or notify only.
        (
            EventKind::Notification,
            false,
            None,
            if tool.is_empty() {
                hook_event
            } else {
                format!("tool:{tool}")
            },
        )
    };

    Envelope {
        v: 1,
        id: Uuid::new_v4(),
        ts: now_ts(),
        source,
        session_id,
        cwd,
        event,
        summary,
        permission,
        needs_decision,
        stable_title: false,
    }
}

fn decision_response(source: &Source, d: &Decision) -> (Value, i32) {
    let allow = d.decision == DecisionKind::Allow;
    match source {
        Source::Grok => {
            if allow {
                (json!({"decision": "allow"}), 0)
            } else {
                (
                    json!({
                        "decision": "deny",
                        "reason": d.reason.as_deref().unwrap_or("denied"),
                    }),
                    2,
                )
            }
        }
        _ => {
            // PermissionRequest decision schema: hookSpecificOutput.decision.behavior
            let behavior = if allow { "allow" } else { "deny" };
            (
                json!({
                    "hookSpecificOutput": {
                        "hookEventName": "PermissionRequest",
                        "decision": {"behavior": behavior},
                    }
                }),
                // Claude only parses structured JSON on exit 0. Deny is carried by
                // decision.behavior rather than mixing JSON with blocking exit 2.
                0,
            )
        }
    }
}

fn emit_decision(source: &Source, d: &Decision) -> i32 {
    let (payload, exit_code) = decision_response(source, d);
    let _ = writeln!(io::stdout(), "{payload}");
    exit_code
}

fn fallback_decision(env: &Envelope, reason: &str) -> Option<Decision> {
    if env.needs_decision {
        Some(Decision {
            id: env.id,
            decision: DecisionKind::Deny,
            reason: Some(reason.into()),
        })
    } else {
        None
    }
}

fn send_bridge(env: &Envelope, port: u16, timeout_ms: u64) -> Option<Decision> {
    let addr = format!("127.0.0.1:{port}");
    let mut stream =
        match TcpStream::connect_timeout(&addr.parse().ok()?, Duration::from_millis(300)) {
            Ok(s) => s,
            Err(_) => return fallback_decision(env, "bridge_unavailable"),
        };
    let _ = stream.set_read_timeout(Some(Duration::from_millis(timeout_ms.max(500))));
    let _ = stream.set_write_timeout(Some(Duration::from_millis(2000)));

    let line = encode_line(env).ok()?;
    if stream.write_all(line.as_bytes()).is_err() {
        return fallback_decision(env, "bridge_write_error");
    }
    let _ = stream.flush();

    if !env.needs_decision {
        return Some(Decision {
            id: env.id,
            decision: DecisionKind::Allow,
            reason: Some("no_decision_needed".into()),
        });
    }

    let start = Instant::now();
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    while start.elapsed().as_millis() < timeout_ms as u128 {
        match stream.read(&mut byte) {
            Ok(0) => break,
            Ok(_) => {
                if byte[0] == b'\n' {
                    break;
                }
                buf.push(byte[0]);
            }
            Err(_) => {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
    if buf.is_empty() {
        return fallback_decision(env, "timeout");
    }
    let text = String::from_utf8_lossy(&buf);
    match decode_line::<Decision>(&text) {
        Ok(d) => Some(d),
        Err(_) => fallback_decision(env, "bad_json"),
    }
}

fn main() {
    let args = Args::parse();
    let source = parse_source(&args.source);

    let mut stdin_buf = String::new();
    let _ = io::stdin().read_to_string(&mut stdin_buf);
    let raw: Value =
        serde_json::from_str(stdin_buf.trim()).unwrap_or(Value::Object(Default::default()));

    let env = normalize(source.clone(), &raw);
    match send_bridge(&env, args.port, args.timeout_ms) {
        None => std::process::exit(0), // non-decision events continue without a bridge
        Some(_d) if !env.needs_decision => std::process::exit(0),
        Some(d) => std::process::exit(emit_decision(&source, &d)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pre_tool_use_is_status_only() {
        let raw = json!({
            "hook_event_name": "PreToolUse",
            "session_id": "parent-session",
            "tool_name": "Read",
            "tool_input": {"file_path": "src/main.rs"},
        });

        let env = normalize(Source::Claude, &raw);

        assert_eq!(env.event, EventKind::ToolStart);
        assert!(!env.needs_decision);
        assert!(env.permission.is_none());
        assert_eq!(env.session_id, "parent-session");
    }

    #[test]
    fn permission_request_needs_a_decision() {
        let raw = json!({
            "hook_event_name": "PermissionRequest",
            "session_id": "parent-session",
            "tool_name": "Bash",
            "tool_input": {"command": "npm test"},
        });

        let env = normalize(Source::Claude, &raw);

        assert_eq!(env.event, EventKind::Permission);
        assert!(env.needs_decision);
        assert_eq!(
            env.permission.as_ref().map(|p| p.tool.as_str()),
            Some("Bash")
        );
    }

    /// AskUserQuestion arrives as a PermissionRequest but gates nothing. It must
    /// not block: the bridge denies on timeout, which would silently swallow the
    /// question whenever nobody is at the keyboard.
    #[test]
    fn ask_user_question_never_blocks() {
        let raw = json!({
            "hook_event_name": "PermissionRequest",
            "session_id": "parent-session",
            "tool_name": "AskUserQuestion",
            "tool_input": {},
        });

        let env = normalize(Source::Claude, &raw);

        assert!(!env.needs_decision);
        assert_ne!(env.event, EventKind::Permission);
        assert!(env.permission.is_none());
    }

    #[test]
    fn subagent_activity_stays_on_the_parent_session() {
        let raw = json!({
            "hook_event_name": "PreToolUse",
            "session_id": "parent-session",
            "agent_id": "child-agent",
            "agent_type": "explorer",
            "tool_name": "Read",
        });

        let env = normalize(Source::Claude, &raw);

        assert_eq!(env.session_id, "parent-session");
        assert_eq!(env.summary, "explorer: Read");
    }

    #[test]
    fn claude_allow_and_deny_use_structured_exit_zero_responses() {
        for (kind, expected) in [(DecisionKind::Allow, "allow"), (DecisionKind::Deny, "deny")] {
            let decision = Decision {
                id: Uuid::nil(),
                decision: kind,
                reason: None,
            };
            let (payload, exit_code) = decision_response(&Source::Claude, &decision);

            assert_eq!(exit_code, 0);
            assert_eq!(
                payload
                    .pointer("/hookSpecificOutput/decision/behavior")
                    .and_then(Value::as_str),
                Some(expected)
            );
        }
    }
}
