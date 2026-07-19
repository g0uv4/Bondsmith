export type Source = "claude" | "codex" | "grok";

export type EventKind =
  | "session_start"
  | "prompt"
  | "tool_start"
  | "tool_end"
  | "permission"
  | "stop"
  | "notification"
  | "error";

export type SessionStatus = "running" | "waiting" | "done" | "error" | "stale";

export type DecisionKind = "allow" | "deny";

export interface PermissionInfo {
  tool: string;
  detail: string;
  raw?: unknown;
}

export interface Envelope {
  v: 1;
  id: string;
  ts: number;
  source: Source;
  session_id: string;
  cwd: string;
  event: EventKind;
  summary: string;
  permission?: PermissionInfo | null;
  needs_decision: boolean;
}

export interface Decision {
  id: string;
  decision: DecisionKind;
  reason?: string | null;
}

export interface Session {
  session_id: string;
  source: Source;
  title: string;
  cwd: string;
  status: SessionStatus;
  pending_permission?: PermissionInfo | null;
  /** Envelope id waiting for user decision */
  pending_decision_id?: string | null;
  updated_at: number;
}

/** Default bridge port (Phase 1 TCP). */
export const DEFAULT_BRIDGE_PORT = 19523;

export function encodeLine(value: unknown): string {
  return `${JSON.stringify(value)}\n`;
}

export function decodeLine<T>(line: string): T {
  return JSON.parse(line.trim()) as T;
}

export function applySession(existing: Session | undefined, env: Envelope): Session {
  const base: Session = existing ?? {
    session_id: env.session_id,
    source: env.source,
    title: env.summary || env.session_id,
    cwd: env.cwd || "",
    status: "running",
    pending_permission: null,
    pending_decision_id: null,
    updated_at: env.ts,
  };

  const next: Session = {
    ...base,
    updated_at: env.ts,
    source: env.source,
    session_id: env.session_id || base.session_id,
  };

  if (env.cwd) next.cwd = env.cwd;
  if (env.summary) next.title = env.summary;

  switch (env.event) {
    case "permission":
      next.status = "waiting";
      next.pending_permission = env.permission ?? null;
      next.pending_decision_id = env.needs_decision ? env.id : null;
      break;
    case "stop":
      next.status = "done";
      next.pending_permission = null;
      next.pending_decision_id = null;
      break;
    case "error":
      next.status = "error";
      break;
    default:
      if (next.status !== "waiting") {
        next.status = "running";
      }
      break;
  }

  return next;
}

export function clearPending(session: Session, decisionId: string): Session {
  if (session.pending_decision_id !== decisionId) return session;
  return {
    ...session,
    status: "running",
    pending_permission: null,
    pending_decision_id: null,
    updated_at: Math.floor(Date.now() / 1000),
  };
}
