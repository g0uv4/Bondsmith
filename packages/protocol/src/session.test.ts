import { describe, it } from "node:test";
import assert from "node:assert/strict";
import { applySession, clearPending, type Envelope } from "./index.js";

function env(partial: Partial<Envelope> & Pick<Envelope, "event">): Envelope {
  return {
    v: 1,
    id: partial.id ?? "id-1",
    ts: partial.ts ?? 10,
    source: partial.source ?? "claude",
    session_id: partial.session_id ?? "s1",
    cwd: partial.cwd ?? "C:\\proj",
    event: partial.event,
    summary: partial.summary ?? "fix auth",
    permission: partial.permission,
    needs_decision: partial.needs_decision ?? false,
  };
}

describe("applySession", () => {
  it("sets waiting on permission", () => {
    const s = applySession(
      undefined,
      env({
        event: "permission",
        needs_decision: true,
        permission: { tool: "Edit", detail: "a.ts" },
      }),
    );
    assert.equal(s.status, "waiting");
    assert.equal(s.pending_permission?.tool, "Edit");
    assert.equal(s.pending_decision_id, "id-1");
  });

  it("stop clears permission", () => {
    const waiting = applySession(
      undefined,
      env({
        event: "permission",
        needs_decision: true,
        permission: { tool: "Edit", detail: "a.ts" },
      }),
    );
    const done = applySession(waiting, env({ event: "stop", id: "id-2" }));
    assert.equal(done.status, "done");
    assert.equal(done.pending_permission, null);
  });

  it("clearPending only matches id", () => {
    const waiting = applySession(
      undefined,
      env({
        event: "permission",
        needs_decision: true,
        permission: { tool: "Bash", detail: "rm -rf" },
      }),
    );
    const cleared = clearPending(waiting, "id-1");
    assert.equal(cleared.status, "running");
    assert.equal(cleared.pending_decision_id, null);
  });
});
