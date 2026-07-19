use bondsmiths_protocol::{decode_line, encode_line, Decision, DecisionKind, Envelope, EventKind};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::process::{Command, Output, Stdio};
use std::thread;

fn run_hook(raw: Value, reply: Option<DecisionKind>) -> (Output, Envelope) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind test bridge");
    let port = listener.local_addr().expect("bridge address").port();
    let bridge = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept hook connection");
        let mut line = String::new();
        BufReader::new(stream.try_clone().expect("clone stream"))
            .read_line(&mut line)
            .expect("read envelope");
        let env: Envelope = decode_line(&line).expect("decode envelope");
        if let Some(decision) = reply {
            let response = Decision {
                id: env.id,
                decision,
                reason: None,
            };
            stream
                .write_all(encode_line(&response).expect("encode decision").as_bytes())
                .expect("write decision");
            stream.flush().expect("flush decision");
        }
        env
    });

    let mut child = Command::new(env!("CARGO_BIN_EXE_bondsmiths-hooks"))
        .args([
            "--source",
            "claude",
            "--timeout-ms",
            "2000",
            "--port",
            &port.to_string(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn hooks binary");
    child
        .stdin
        .take()
        .expect("hook stdin")
        .write_all(format!("{raw}\n").as_bytes())
        .expect("write hook event");

    let output = child.wait_with_output().expect("wait for hook");
    let env = bridge.join().expect("join bridge");
    (output, env)
}

fn run_hook_without_bridge(raw: Value) -> Output {
    let listener = TcpListener::bind("127.0.0.1:0").expect("reserve test port");
    let port = listener.local_addr().expect("test port address").port();
    drop(listener);
    let mut child = Command::new(env!("CARGO_BIN_EXE_bondsmiths-hooks"))
        .args([
            "--source",
            "claude",
            "--timeout-ms",
            "2000",
            "--port",
            &port.to_string(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn hooks binary");
    child
        .stdin
        .take()
        .expect("hook stdin")
        .write_all(format!("{raw}\n").as_bytes())
        .expect("write hook event");
    child.wait_with_output().expect("wait for hook")
}

#[test]
fn pre_tool_use_is_non_blocking_and_emits_no_decision() {
    let (output, env) = run_hook(
        json!({
            "hook_event_name": "PreToolUse",
            "session_id": "top-level",
            "tool_name": "Read",
            "tool_input": {"file_path": "src/main.rs"},
        }),
        None,
    );

    assert!(output.status.success());
    assert!(output.stdout.is_empty());
    assert!(output.stderr.is_empty());
    assert_eq!(env.event, EventKind::ToolStart);
    assert!(!env.needs_decision);
}

#[test]
fn permission_allow_and_deny_are_structured_exit_zero_decisions() {
    for (decision, expected) in [(DecisionKind::Allow, "allow"), (DecisionKind::Deny, "deny")] {
        let (output, env) = run_hook(
            json!({
                "hook_event_name": "PermissionRequest",
                "session_id": "top-level",
                "tool_name": "Bash",
                "tool_input": {"command": "npm test"},
            }),
            Some(decision),
        );

        assert!(output.status.success());
        assert!(output.stderr.is_empty());
        assert_eq!(env.event, EventKind::Permission);
        assert!(env.needs_decision);

        let payload: Value = serde_json::from_slice(&output.stdout).expect("decision JSON");
        assert_eq!(
            payload
                .pointer("/hookSpecificOutput/hookEventName")
                .and_then(Value::as_str),
            Some("PermissionRequest")
        );
        assert_eq!(
            payload
                .pointer("/hookSpecificOutput/decision/behavior")
                .and_then(Value::as_str),
            Some(expected)
        );
    }
}

#[test]
fn permission_without_bridge_is_denied_without_synthetic_allow() {
    let output = run_hook_without_bridge(json!({
        "hook_event_name": "PermissionRequest",
        "session_id": "top-level",
        "tool_name": "Bash",
        "tool_input": {"command": "touch should-not-run"},
    }));

    assert!(output.status.success());
    let payload: Value = serde_json::from_slice(&output.stdout).expect("decision JSON");
    assert_eq!(
        payload
            .pointer("/hookSpecificOutput/decision/behavior")
            .and_then(Value::as_str),
        Some("deny")
    );
}
