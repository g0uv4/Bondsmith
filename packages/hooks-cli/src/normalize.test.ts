import { describe, it } from "node:test";
import assert from "node:assert/strict";
import { normalize } from "./normalize.js";

describe("normalize", () => {
  it("claude PreToolUse needs decision", () => {
    const env = normalize("claude", {
      hook_event_name: "PreToolUse",
      session_id: "s1",
      cwd: "C:\\proj",
      tool_name: "Edit",
      tool_input: { file_path: "a.ts" },
    });
    assert.equal(env.event, "permission");
    assert.equal(env.needs_decision, true);
    assert.equal(env.permission?.detail, "a.ts");
    assert.equal(env.source, "claude");
  });

  it("grok camelCase PreToolUse", () => {
    const env = normalize("grok", {
      hookEventName: "pre_tool_use",
      sessionId: "g1",
      cwd: "/tmp",
      toolName: "run_terminal_command",
      toolInput: { command: "npm test" },
    });
    assert.equal(env.event, "permission");
    assert.equal(env.needs_decision, true);
    assert.equal(env.session_id, "g1");
    assert.equal(env.permission?.tool, "run_terminal_command");
    assert.equal(env.permission?.detail, "npm test");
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
