/** Pure agent pill status — pip color/animation priority. */

export type PipState = "pending" | "running" | "done" | "idle";

export type SessionLike = {
  status: string;
  updated_at: number;
};

export type SessionPipLike = SessionLike & {
  session_id: string;
};

export type SessionPip = {
  sessionId: string;
  state: Exclude<PipState, "idle">;
  updatedAt: number;
};

/**
 * One status pip per active or unacknowledged session.
 *
 * Order by session_id (not updated_at) so a status change does not shuffle
 * visual slots — e.g. running/done/running stays blue-green-blue.
 */
export function buildSessionPips(
  sessions: SessionPipLike[],
  ackedAt: number,
): SessionPip[] {
  const pips: SessionPip[] = [];

  for (const session of sessions) {
    let state: SessionPip["state"] | null = null;

    if (session.status === "waiting") {
      state = "pending";
    } else if (session.status === "running") {
      state = "running";
    } else if (
      session.status === "done" &&
      Number.isFinite(session.updated_at) &&
      session.updated_at > ackedAt
    ) {
      state = "done";
    }

    if (!state) continue;

    pips.push({
      sessionId: session.session_id,
      state,
      updatedAt: session.updated_at,
    });
  }

  return pips.sort((a, b) => {
    if (a.sessionId < b.sessionId) return -1;
    if (a.sessionId > b.sessionId) return 1;
    return 0;
  });
}

/** Accessible/title summary for a group of per-session pips. */
export function sessionPipSummary(pips: SessionPip[]): string {
  if (pips.length === 0) return "Idle";

  const states: SessionPip["state"][] = ["pending", "running", "done"];
  const parts = states.flatMap((state) => {
    const count = pips.filter((pip) => pip.state === state).length;
    return count > 0 ? [`${count} ${pipStateLabel(state)}`] : [];
  });
  const noun = pips.length === 1 ? "session" : "sessions";
  return `${pips.length} ${noun}: ${parts.join(", ")}`;
}

/** Latest done session timestamp (unix seconds), or 0 if none. */
export function maxDoneUpdatedAt(sessions: SessionLike[]): number {
  let max = 0;
  for (const s of sessions) {
    if (s.status === "done" && Number.isFinite(s.updated_at) && s.updated_at > max) {
      max = s.updated_at;
    }
  }
  return max;
}

/**
 * Priority: pending (yellow) > running (blue breath) > unseen done (green breath) > idle.
 * `ackedAt` is last time the user opened this agent (unix seconds); 0 = never.
 */
export function resolveAgentPipState(opts: {
  waitN: number;
  runN: number;
  maxDoneAt: number;
  ackedAt: number;
}): PipState {
  if (opts.waitN > 0) return "pending";
  if (opts.runN > 0) return "running";
  if (opts.maxDoneAt > 0 && opts.maxDoneAt > opts.ackedAt) return "done";
  return "idle";
}

/**
 * Ack only completions already visible (maxDoneAt), not wall-clock now.
 * Using Date.now() would suppress a later "done" whose updated_at is older
 * than open-time (scan keeps last file mtime; idle→done can share that stamp).
 */
export function ackDoneAt(maxDoneAt: number, _nowSec?: number): number {
  return Number.isFinite(maxDoneAt) && maxDoneAt > 0 ? maxDoneAt : 0;
}

export function pipStateLabel(st: PipState): string {
  if (st === "pending") return "Pending";
  if (st === "running") return "Running";
  if (st === "done") return "Done";
  return "Idle";
}
