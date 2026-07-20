/** Pure agent pill status — pip color/animation priority. */

export type PipState = "pending" | "running" | "done" | "idle";

export type SessionLike = {
  status: string;
  updated_at: number;
};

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
