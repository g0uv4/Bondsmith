import { describe, it } from "node:test";
import assert from "node:assert/strict";
import { normalize } from "./normalize.js";

describe("normalize", () => {
  // PreToolUse fires before every tool call, so gating on it would ask the user
  // to approve everything. Status only — matching crates/bondsmiths-hooks.
  it("claude PreToolUse is status only", () => {
    const env = normalize("claude", {
      hook_event_name: "PreToolUse",
      session_id: "s1",
      cwd: "C:\\proj",
      tool_name: "Edit",
      tool_input: { file_path: "a.ts" },
    });
    assert.equal(env.event, "tool_start");
    assert.equal(env.needs_decision, false);
    assert.equal(env.permission, null);
    assert.equal(env.source, "claude");
  });

  it("grok camelCase pre_tool_use is status only", () => {
    const env = normalize("grok", {
      hookEventName: "pre_tool_use",
      sessionId: "g1",
      cwd: "/tmp",
      toolName: "run_terminal_command",
      toolInput: { command: "npm test" },
    });
    assert.equal(env.event, "tool_start");
    assert.equal(env.needs_decision, false);
    assert.equal(env.session_id, "g1");
  });

  it("PermissionRequest is the decision point", () => {
    const env = normalize("claude", {
      hook_event_name: "PermissionRequest",
      session_id: "s4",
      tool_name: "Bash",
      tool_input: { command: "npm test" },
    });
    assert.equal(env.event, "permission");
    assert.equal(env.needs_decision, true);
    assert.equal(env.permission?.tool, "Bash");
    assert.equal(env.permission?.detail, "npm test");
  });

  it("AskUserQuestion never blocks", () => {
    const env = normalize("claude", {
      hook_event_name: "PermissionRequest",
      session_id: "s3",
      tool_name: "AskUserQuestion",
      tool_input: {},
    });
    assert.equal(env.needs_decision, false);
    assert.notEqual(env.event, "permission");
  });

  it("stop is non-blocking", () => {
    const env = normalize("claude", {
      hook_event_name: "Stop",
      session_id: "s2",
    });
    assert.equal(env.event, "stop");
    assert.equal(env.needs_decision, false);
  });
});
