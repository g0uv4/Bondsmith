/** Mirrors bondsmiths-protocol JSON (snake_case). */

export type Source = "claude" | "codex" | "grok";
export type SessionStatus = "running" | "waiting" | "done" | "error" | "stale";

export interface PermissionInfo {
  tool: string;
  detail: string;
  raw?: unknown;
}

export interface Session {
    session_id: string;
    source: Source;
    title: string;
    cwd: string;
    status: SessionStatus;
    updated_at: number;
}

export interface PendingDecisionView {
  id: string;
  source: Source;
  raw_session_id: string;
  routed_parent_session_id?: string | null;
  tool: string;
  detail: string;
  created_at: number;
}

export interface AppSnapshot {
  sessions: Session[];
  pending: PendingDecisionView[];
}

export interface AgentDetect {
  found: boolean;
  installed: boolean;
  kind: string;
  path: string;
}

export interface DetectResult {
  claude: AgentDetect;
  codex: AgentDetect;
  grok: AgentDetect;
}

export interface PreviewResult {
  path: string;
  before: string;
  after: string;
}

export interface ApplyResult {
  ok: boolean;
  path: string;
  error?: string;
}

export type UsageStatus = "ok" | "stale" | "unknown" | "error" | "unsupported";

export interface UsageWindow {
  label: string;
  remaining_pct: number;
  resets_at?: string | null;
}

export interface AgentUsage {
  source: Source;
  status: UsageStatus;
  primary_pct?: number | null;
  windows: UsageWindow[];
  detail?: string | null;
  fetched_at: number;
}

export interface UsageSnapshot {
  agents: AgentUsage[];
}

/** Where the MacBook camera housing falls within the island window, in CSS
 * pixels. All zero on screens without one, which means "lay out as one bar". */
export interface NotchLayout {
  width: number;
  height: number;
  offset: number;
  /** "left" — lights in one row left of the housing; "none" — no housing. */
  mode: "left" | "none";
}
