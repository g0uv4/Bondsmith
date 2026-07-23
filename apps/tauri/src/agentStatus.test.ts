import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  ackDoneAt,
  buildSessionPips,
  maxDoneUpdatedAt,
  pipStateLabel,
  resolveAgentPipState,
  sessionPipSummary,
} from "./agentStatus.ts";

describe("maxDoneUpdatedAt", () => {
  it("returns 0 when no done sessions", () => {
    assert.equal(maxDoneUpdatedAt([{ status: "running", updated_at: 10 }]), 0);
    assert.equal(maxDoneUpdatedAt([]), 0);
  });

  it("returns max updated_at among done", () => {
    assert.equal(
      maxDoneUpdatedAt([
        { status: "done", updated_at: 100 },
        { status: "running", updated_at: 999 },
        { status: "done", updated_at: 250 },
      ]),
      250,
    );
  });
});

describe("resolveAgentPipState", () => {
  it("pending wins over running and done", () => {
    assert.equal(
      resolveAgentPipState({ waitN: 1, runN: 2, maxDoneAt: 99, ackedAt: 0 }),
      "pending",
    );
  });

  it("running wins over unseen done", () => {
    assert.equal(
      resolveAgentPipState({ waitN: 0, runN: 1, maxDoneAt: 99, ackedAt: 0 }),
      "running",
    );
  });

  it("done when maxDoneAt newer than ack", () => {
    assert.equal(
      resolveAgentPipState({ waitN: 0, runN: 0, maxDoneAt: 100, ackedAt: 50 }),
      "done",
    );
  });

  it("idle when done already acked", () => {
    assert.equal(
      resolveAgentPipState({ waitN: 0, runN: 0, maxDoneAt: 100, ackedAt: 100 }),
      "idle",
    );
    assert.equal(
      resolveAgentPipState({ waitN: 0, runN: 0, maxDoneAt: 100, ackedAt: 200 }),
      "idle",
    );
  });

  it("idle when no activity", () => {
    assert.equal(
      resolveAgentPipState({ waitN: 0, runN: 0, maxDoneAt: 0, ackedAt: 0 }),
      "idle",
    );
  });
});

describe("ackDoneAt", () => {
  it("acks only current maxDoneAt, not wall clock", () => {
    assert.equal(ackDoneAt(100, 999), 100);
    assert.equal(ackDoneAt(0, 999), 0);
    assert.equal(ackDoneAt(50), 50);
  });
});

describe("pipStateLabel", () => {
  it("maps labels", () => {
    assert.equal(pipStateLabel("pending"), "Pending");
    assert.equal(pipStateLabel("running"), "Running");
    assert.equal(pipStateLabel("done"), "Done");
    assert.equal(pipStateLabel("idle"), "Idle");
  });
});

describe("buildSessionPips", () => {
  it("keeps stable slots for running, done, running (blue-green-blue)", () => {
    const pips = buildSessionPips(
      [
        { session_id: "session-c", status: "running", updated_at: 300 },
        { session_id: "session-a", status: "running", updated_at: 100 },
        { session_id: "session-b", status: "done", updated_at: 200 },
      ],
      0,
    );

    assert.deepEqual(
      pips.map((pip) => [pip.sessionId, pip.state]),
      [
        ["session-a", "running"],
        ["session-b", "done"],
        ["session-c", "running"],
      ],
    );
  });

  it("maps waiting and hides acknowledged or inactive sessions", () => {
    const pips = buildSessionPips(
      [
        { session_id: "wait", status: "waiting", updated_at: 500 },
        { session_id: "old-done", status: "done", updated_at: 100 },
        { session_id: "stale", status: "stale", updated_at: 900 },
        { session_id: "error", status: "error", updated_at: 950 },
      ],
      100,
    );

    assert.deepEqual(
      pips.map((pip) => [pip.sessionId, pip.state]),
      [["wait", "pending"]],
    );
  });

  it("shows four tasks with one done as green among blues when ids sort that way", () => {
    const pips = buildSessionPips(
      [
        { session_id: "t1", status: "done", updated_at: 50 },
        { session_id: "t2", status: "running", updated_at: 40 },
        { session_id: "t3", status: "running", updated_at: 60 },
        { session_id: "t4", status: "running", updated_at: 70 },
      ],
      0,
    );
    assert.deepEqual(
      pips.map((p) => p.state),
      ["done", "running", "running", "running"],
    );
  });

  it("summarizes the visible session states", () => {
    const pips = buildSessionPips(
      [
        { session_id: "a", status: "running", updated_at: 1 },
        { session_id: "b", status: "done", updated_at: 2 },
        { session_id: "c", status: "running", updated_at: 3 },
      ],
      0,
    );

    assert.equal(sessionPipSummary(pips), "3 sessions: 2 Running, 1 Done");
  });
});
