import assert from "node:assert/strict";
import { describe, it } from "node:test";
import {
  ackDoneAt,
  maxDoneUpdatedAt,
  pipStateLabel,
  resolveAgentPipState,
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
