import { randomUUID } from "node:crypto";
import type { Envelope, EventKind, Source } from "@bondsmiths/protocol";

function str(obj: Record<string, unknown>, keys: string[]): string {
  for (const k of keys) {
    const v = obj[k];
    if (typeof v === "string" && v) return v;
  }
  return "";
}

function asRecord(v: unknown): Record<string, unknown> {
  return v && typeof v === "object" ? (v as Record<string, unknown>) : {};
}

/** Tools that ride the permission channel without gating access to anything.
 * They must never become a blocking approval card: the bridge's decision
 * timeout is fail-closed, so an unattended prompt would be denied and lost.
 * Kept in sync with NON_GATING_TOOLS in crates/bondsmiths-hooks. */
const NON_GATING_TOOLS = new Set(["askuserquestion"]);

function isNonGatingTool(tool: string): boolean {
  return NON_GATING_TOOLS.has(tool.toLowerCase());
}

export function normalize(source: Source, raw: Record<string, unknown>): Envelope {
  const session_id =
    str(raw, ["session_id", "sessionId", "thread_id", "id", "conversation_id"]) ||
    randomUUID();
  const cwd = str(raw, ["cwd", "working_directory", "workDir", "workspaceRoot"]);
  const tool = str(raw, ["tool_name", "toolName", "tool"]);
  const hookEvent = str(raw, [
    "hook_event_name",
    "hookEventName",
    "event",
    "type",
  ]).toLowerCase();

  let event: EventKind = "notification";
  let needs_decision = false;
  let permission: Envelope["permission"] = null;
  let summary =
    str(raw, ["summary", "message", "prompt", "last_assistant_message"]) ||
    (tool ? `tool:${tool}` : hookEvent || "event");

  // Mirrors normalize() in crates/bondsmiths-hooks — that Rust binary is what
  // actually ships, so any divergence here is a bug waiting to be inherited.
  // Only a real permission dialog blocks. PreToolUse fires before EVERY tool
  // call, so gating on it would ask the user to approve everything.
  const isPermissionEvent =
    hookEvent.includes("permissionrequest") ||
    (hookEvent.includes("permission") &&
      !hookEvent.includes("denied") &&
      !hookEvent.includes("mode"));
  const isPermission = isPermissionEvent && !isNonGatingTool(tool);

  const isPreTool =
    hookEvent.includes("pretool") || hookEvent === "pre_tool_use";

  const isStop =
    hookEvent === "stop" ||
    hookEvent.includes("sessionend") ||
    hookEvent.includes("session_end") ||
    hookEvent.includes("turn-ended") ||
    hookEvent.includes("turn_ended");

  if (isPermission) {
    event = "permission";
    needs_decision = true;
    const input = asRecord(raw.tool_input ?? raw.toolInput ?? raw.input);
    const detail =
      str(input, ["file_path", "filePath", "path", "command", "target_file"]) ||
      (Object.keys(input).length ? JSON.stringify(input).slice(0, 220) : "");
    permission = {
      tool: tool || "unknown",
      detail,
      raw,
    };
    summary = `${tool || "tool"} · ${detail || "permission"}`;
  } else if (isPreTool) {
    // Tool activity — status only, never blocks.
    event = "tool_start";
    summary = tool || "tool";
  } else if (isStop) {
    event = "stop";
    summary = summary || "stop";
  } else if (hookEvent.includes("session") && hookEvent.includes("start")) {
    event = "session_start";
  } else if (hookEvent.includes("prompt")) {
    event = "prompt";
  } else if (hookEvent.includes("posttool") || hookEvent === "post_tool_use") {
    event = "tool_end";
  } else if (source === "codex" && (raw["type"] || raw["method"])) {
    const t = str(raw, ["type", "method"]).toLowerCase();
    event = t.includes("end") || t.includes("complete") ? "stop" : "notification";
    summary = t || summary;
  }

  return {
    v: 1,
    id: randomUUID(),
    ts: Math.floor(Date.now() / 1000),
    source,
    session_id,
    cwd,
    event,
    summary: String(summary).slice(0, 200),
    permission,
    needs_decision,
  };
}
