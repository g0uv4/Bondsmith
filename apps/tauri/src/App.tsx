import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { AgentIcon } from "./AgentIcons";
import {
  ackDoneAt,
  buildSessionPips,
  maxDoneUpdatedAt,
  pipStateLabel,
  resolveAgentPipState,
  sessionPipSummary,
  type PipState,
} from "./agentStatus";
import {
  normalizeThemePreference,
  readSystemDark,
  resolveTheme,
  type ThemePreference,
} from "./theme";
import type {
  AgentUsage,
  AppSnapshot,
  ApplyResult,
  DetectResult,
  NotchLayout,
  PendingDecisionView,
  PreviewResult,
  Session,
  UsageSnapshot,
} from "./types";
import "./styles/fluent.css";

type WizardStep = "hidden" | "welcome" | "agents" | "preview" | "done";
type AgentId = "claude" | "codex" | "grok";

const AGENTS: AgentId[] = ["claude", "codex", "grok"];
/** Max pips drawn on the island; overflow shows +N. */
const MAX_VISIBLE_SESSION_PIPS = 8;
const MAX_SESSION_PIP_COLUMNS = 4;
const THEME_OPTIONS: { id: ThemePreference; label: string; title: string }[] = [
  { id: "system", label: "System", title: "Follow the system light/dark setting" },
  { id: "dark", label: "Dark", title: "Midnight Fluent" },
  { id: "light", label: "Light", title: "Nord Mist" },
];

function agentLabel(a: string) {
  if (a === "claude") return "Claude";
  if (a === "codex") return "Codex";
  return "Grok Build";
}

/** Session window labels (Claude 5h / Codex ~5h). */
const SESSION_USAGE_LABELS = new Set(["5h"]);
/** Weekly-only pool labels. Deliberately excludes monthly labels — see issue #7. */
const WEEK_USAGE_LABELS = new Set(["7d", "weekly"]);
/** Monthly-only pool labels (legacy Grok fallback, Claude 30d, etc.). */
const MONTH_USAGE_LABELS = new Set(["30d", "mo", "month", "monthly"]);
/** Backend reported a pool but couldn't identify its period (never guessed as weekly). */
const GENERIC_USAGE_LABELS = new Set(["usage", "period"]);

function usageWindowPct(
  usage: AgentUsage | undefined,
  labels: Set<string>,
): number | null {
  const w = usage?.windows?.find((x) => labels.has(x.label));
  if (w != null && Number.isFinite(w.remaining_pct)) {
    return Math.round(w.remaining_pct);
  }
  return null;
}

/**
 * The long-pool (non-session) percentage plus the label it should be displayed with,
 * derived from the actual window the backend returned — never guessed from provider
 * identity. Selection order: weekly > monthly > generic > none.
 */
function usagePoolPct(usage: AgentUsage | undefined): {
  pct: number | null;
  label: string;
} {
  const weekly = usageWindowPct(usage, WEEK_USAGE_LABELS);
  if (weekly != null) return { pct: weekly, label: "Weekly" };
  const monthly = usageWindowPct(usage, MONTH_USAGE_LABELS);
  if (monthly != null) return { pct: monthly, label: "Monthly" };
  const generic = usageWindowPct(usage, GENERIC_USAGE_LABELS);
  if (generic != null) return { pct: generic, label: "Usage" };
  return { pct: null, label: "" };
}

/** `fetched_at` (unix seconds) → a human-readable local timestamp for tooltips. */
function formatUsageTime(unixSec: number | undefined): string {
  if (unixSec == null || !Number.isFinite(unixSec) || unixSec <= 0) {
    return "unknown time";
  }
  try {
    return new Date(unixSec * 1000).toLocaleString();
  } catch {
    return "unknown time";
  }
}

function usageTitleFor(usage: AgentUsage | undefined, id: AgentId): string {
  if (!usage || usage.status === "unknown") {
    return `${agentLabel(id)}: usage unknown`;
  }
  if (usage.status === "unsupported") {
    return `${agentLabel(id)}: usage unavailable`;
  }
  if (usage.status === "error") {
    const detail = usage.detail ? ` (${usage.detail})` : "";
    return `${agentLabel(id)}: usage error${detail}`;
  }
  // "ok" or "stale": render the windows (for stale these are the last-good values).
  const parts = (usage.windows ?? []).map((w) => {
    const pct = Math.round(w.remaining_pct);
    if (WEEK_USAGE_LABELS.has(w.label)) return `Weekly ${pct}%`;
    if (w.label === "5h") return `5h ${pct}%`;
    if (MONTH_USAGE_LABELS.has(w.label)) return `Monthly ${pct}%`;
    // Unrecognized period (backend already refused to guess weekly/monthly).
    return `Usage ${pct}%`;
  });
  let base: string;
  if (parts.length === 0) {
    const pct =
      usage.primary_pct != null && Number.isFinite(usage.primary_pct)
        ? Math.round(usage.primary_pct)
        : null;
    base = pct != null ? `${agentLabel(id)}: ${pct}%` : `${agentLabel(id)}: usage unknown`;
  } else {
    base = `${agentLabel(id)}: ${parts.join(" · ")}`;
  }
  // Surface freshness / fallback context in the tooltip. For stale, always note the last
  // successful update time; the backend detail carries the (sanitized) current failure and,
  // on a legacy-monthly fallback, the "weekly credits unavailable" explanation.
  const notes: string[] = [];
  if (usage.status === "stale") {
    notes.push(`stale — last updated ${formatUsageTime(usage.fetched_at)}`);
  }
  if (usage.detail) notes.push(usage.detail);
  return notes.length ? `${base} · ${notes.join(" · ")}` : base;
}

/** Compact pill text: "1%·63%" = session · long-pool when both exist. */
function usageCompactText(usage: AgentUsage | undefined): {
  text: string;
  sessionPct: number | null;
  /** The long pool's percentage — weekly, monthly, or generic; see usagePoolPct(). */
  poolPct: number | null;
  warnPct: number | null;
} {
  const sessionPct = usageWindowPct(usage, SESSION_USAGE_LABELS);
  const poolPct = usagePoolPct(usage).pct;
  const primary =
    usage?.primary_pct != null && Number.isFinite(usage.primary_pct)
      ? Math.round(usage.primary_pct)
      : null;

  let text = "—";
  if (sessionPct != null && poolPct != null) {
    // Compact dual: session · longer-pool (no letter prefixes).
    text = `${sessionPct}·${poolPct}%`;
  } else if (sessionPct != null) {
    text = `${sessionPct}%`;
  } else if (poolPct != null) {
    text = `${poolPct}%`;
  } else if (primary != null) {
    text = `${primary}%`;
  }

  const candidates = [sessionPct, poolPct, primary].filter(
    (n): n is number => n != null,
  );
  const warnPct = candidates.length ? Math.min(...candidates) : null;
  return { text, sessionPct, poolPct, warnPct };
}

function statusLabel(s: Session) {
  if (s.status === "waiting") return "Pending";
  if (s.status === "done") return "Done";
  if (s.status === "error") return "Error";
  return "Running";
}

export default function App() {
  const [snapshot, setSnapshot] = useState<AppSnapshot>({ sessions: [], pending: [] });
  const [expanded, setExpanded] = useState(false);
  // All-zero until the backend answers, and on any screen without a camera
  // housing — the layout then stays a single continuous bar.
  const [notch, setNotch] = useState<NotchLayout>({
    width: 0,
    height: 0,
    offset: 0,
    mode: "none",
  });
  const docked = notch.mode !== "none" && notch.width > 0;
  // Hover owns expansion when docked. Asymmetric delays: opening on a passing
  // cursor is the annoying failure, closing early is the merely irritating one.
  const hoverTimer = useRef<number | null>(null);
  const hoverExpand = useCallback((next: boolean) => {
    if (hoverTimer.current != null) window.clearTimeout(hoverTimer.current);
    hoverTimer.current = window.setTimeout(
      () => {
        hoverTimer.current = null;
        void invoke<boolean>("set_expanded", { expanded: next })
          .then(() => setExpanded(next))
          .catch(() => undefined);
      },
      next ? 220 : 420,
    );
  }, []);
  useEffect(
    () => () => {
      if (hoverTimer.current != null) window.clearTimeout(hoverTimer.current);
    },
    [],
  );
  // The docked panel is sized to whatever it actually renders, so the island
  // never shows dead space below the last session.
  const panelRef = useRef<HTMLDivElement | null>(null);
  const [wizard, setWizard] = useState<WizardStep>("hidden");
  const [detect, setDetect] = useState<DetectResult | null>(null);
  const [openAgent, setOpenAgent] = useState<AgentId | null>(null);
  const [selected, setSelected] = useState<Record<string, boolean>>({
    claude: true,
    grok: true,
    codex: true,
  });
  const [preview, setPreview] = useState<{ agent: string; path: string; after: string } | null>(
    null,
  );
  const [installMsg, setInstallMsg] = useState("");
  const [themePref, setThemePref] = useState<ThemePreference>("system");
  const [systemDark, setSystemDark] = useState(() => readSystemDark());
  /** Per-agent: last open time (unix sec). Done pip stays green until open. */
  const [doneAckAt, setDoneAckAt] = useState<Record<AgentId, number>>({
    claude: 0,
    codex: 0,
    grok: 0,
  });
  const [usageByAgent, setUsageByAgent] = useState<Partial<Record<AgentId, AgentUsage>>>({});

  const resolvedTheme = useMemo(
    () => resolveTheme(themePref, systemDark),
    [themePref, systemDark],
  );

  // Keep html/body tokens in sync (WebView solid fill uses var(--bg) on those nodes).
  useEffect(() => {
    document.documentElement.setAttribute("data-theme", resolvedTheme);
    document.documentElement.style.colorScheme =
      resolvedTheme === "nord" ? "light" : "dark";
  }, [resolvedTheme]);

  const loadUsage = useCallback(() => {
    void invoke<UsageSnapshot>("get_usage_snapshot")
      .then((snap) => {
        const next: Partial<Record<AgentId, AgentUsage>> = {};
        for (const a of snap.agents ?? []) {
          if (a.source === "claude" || a.source === "codex" || a.source === "grok") {
            next[a.source] = a;
          }
        }
        setUsageByAgent(next);
      })
      .catch(() => undefined);
  }, []);

  useEffect(() => {
    void invoke<AppSnapshot>("get_snapshot").then(setSnapshot).catch(() => undefined);
    void invoke<boolean>("get_expanded").then(setExpanded).catch(() => undefined);
    void invoke<NotchLayout>("get_notch_layout").then(setNotch).catch(() => undefined);
    void invoke<DetectResult>("detect_agents").then(setDetect).catch(() => undefined);
    loadUsage();
    // Match Rust CACHE_TTL (180s). Polling faster hits Anthropic's 429 bucket.
    const usageTimer = window.setInterval(loadUsage, 180_000);
    void invoke<string>("get_theme_pref")
      .then((t) => setThemePref(normalizeThemePreference(t)))
      .catch(() => undefined);
    void invoke<boolean>("needs_onboarding")
      .then((need) => {
        if (need) setWizard("welcome");
      })
      .catch(() => undefined);

    let unsubs: Array<() => void> = [];
    void listen<AppSnapshot>("sessions://update", (e) => setSnapshot(e.payload)).then((u) =>
      unsubs.push(u),
    );
    void listen<boolean>("expanded://update", (e) => setExpanded(e.payload)).then((u) =>
      unsubs.push(u),
    );
    void listen<boolean>("onboarding://show", (e) => {
      if (e.payload) setWizard("welcome");
    }).then((u) => unsubs.push(u));

    const mql =
      typeof window !== "undefined" && typeof window.matchMedia === "function"
        ? window.matchMedia("(prefers-color-scheme: dark)")
        : null;
    if (mql) {
      const onScheme = () => setSystemDark(mql.matches);
      onScheme();
      if (typeof mql.addEventListener === "function") {
        mql.addEventListener("change", onScheme);
        unsubs.push(() => mql.removeEventListener("change", onScheme));
      } else {
        // Safari / older WebView
        mql.addListener(onScheme);
        unsubs.push(() => mql.removeListener(onScheme));
      }
    }

    return () => {
      window.clearInterval(usageTimer);
      for (const u of unsubs) u();
    };
  }, [loadUsage]);

  const setThemePreference = useCallback((next: ThemePreference) => {
    setThemePref(next);
    void invoke<string>("set_theme_pref", { theme: next })
      .then((saved) => setThemePref(normalizeThemePreference(saved)))
      .catch(() => undefined);
  }, []);

  const themeControl = (
    <div className="theme-seg" role="group" aria-label="Theme">
      {THEME_OPTIONS.map((opt) => (
        <button
          key={opt.id}
          type="button"
          className={themePref === opt.id ? "active" : ""}
          title={opt.title}
          aria-pressed={themePref === opt.id}
          onClick={() => setThemePreference(opt.id)}
        >
          {opt.label}
        </button>
      ))}
    </div>
  );

  const sessions = snapshot.sessions;
  useEffect(() => {
    if (!docked || !expanded) return;
    const el = panelRef.current;
    if (!el) return;
    // Measure the content wrapper, never `.app`: that one is height:100%, so
    // its scrollHeight is just the current window height and the panel would
    // keep whatever size it already had.
    const frame = window.requestAnimationFrame(() => {
      const h = Math.ceil(notch.height + el.offsetHeight);
      if (h > 0) {
        void invoke("resize_to", { width: 300, height: h }).catch(() => undefined);
      }
    });
    return () => window.cancelAnimationFrame(frame);
  }, [docked, expanded, notch.height, sessions, usageByAgent]);

  /** Drag edges/corner to resize expanded panel (solid island — no click-through). */
  const onResizePointerDown = useCallback(
    (edge: "e" | "s" | "se") => (e: React.PointerEvent) => {
      if (!expanded) return;
      e.preventDefault();
      e.stopPropagation();
      const startX = e.screenX;
      const startY = e.screenY;
      const target = e.currentTarget as HTMLElement;
      target.setPointerCapture(e.pointerId);

      void (async () => {
        const [startW, startH] = await invoke<[number, number]>("get_window_size");
        await invoke("set_resizing", { active: true });
        const onMove = (ev: PointerEvent) => {
          const dx = ev.screenX - startX;
          const dy = ev.screenY - startY;
          let w = startW;
          let h = startH;
          if (edge === "e" || edge === "se") w = startW + dx;
          if (edge === "s" || edge === "se") h = startH + dy;
          void invoke("resize_to", { width: w, height: h });
        };
        const onUp = (ev: PointerEvent) => {
          try {
            target.releasePointerCapture(ev.pointerId);
          } catch {
            /* released */
          }
          target.removeEventListener("pointermove", onMove);
          target.removeEventListener("pointerup", onUp);
          target.removeEventListener("pointercancel", onUp);
          void invoke("set_resizing", { active: false });
        };
        target.addEventListener("pointermove", onMove);
        target.addEventListener("pointerup", onUp);
        target.addEventListener("pointercancel", onUp);
      })();
    },
    [expanded],
  );

  const waiting = useMemo(
    () => snapshot.pending,
    [snapshot.pending],
  );
  const primaryWait: PendingDecisionView | undefined = waiting[0];

  const agentRows = useMemo(() => {
    return AGENTS.map((id) => {
      const own = sessions.filter((s) => s.source === id);
      const waitN = snapshot.pending.filter((pending) => pending.source === id).length;
      const runN = own.filter((s) => s.status === "running" || s.status === "waiting").length;
      const maxDoneAt = maxDoneUpdatedAt(own);
      const det = detect?.[id];
      const connected = !!(det && det.found);
      const installed = !!(det && det.installed);
      return {
        id,
        /** Full set for per-session pips (stable order handled in buildSessionPips). */
        pipSessions: own,
        sessions: own
          .slice()
          .sort((a, b) => b.updated_at - a.updated_at)
          .slice(0, 8),
        waitN,
        runN,
        maxDoneAt,
        connected,
        installed,
        kind: det?.kind ?? "",
      };
    });
  }, [sessions, snapshot.pending, detect]);

  const ackAgentDone = useCallback(
    (id: AgentId) => {
      const row = agentRows.find((a) => a.id === id);
      const maxDoneAt = row?.maxDoneAt ?? 0;
      const nowSec = Math.floor(Date.now() / 1000);
      const next = ackDoneAt(maxDoneAt, nowSec);
      setDoneAckAt((prev) => (prev[id] >= next ? prev : { ...prev, [id]: next }));
    },
    [agentRows],
  );

  const onDecision = useCallback(async (id: string, decision: "allow" | "deny") => {
    await invoke("submit_decision", { id, decision });
    const next = await invoke<AppSnapshot>("get_snapshot");
    setSnapshot(next);
  }, []);

  useEffect(() => {
    if (!primaryWait?.id) return;
    if (
      primaryWait.source === "claude" ||
      primaryWait.source === "codex" ||
      primaryWait.source === "grok"
    ) {
      setOpenAgent(primaryWait.source);
    }
    const onKey = (e: KeyboardEvent) => {
      const id = primaryWait.id;
      if (e.key === "y" || e.key === "Y") void onDecision(id, "allow");
      if (e.key === "n" || e.key === "N") void onDecision(id, "deny");
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [primaryWait, onDecision]);

  const toggle = useCallback(async () => {
    const next = !expanded;
    await invoke<boolean>("set_expanded", { expanded: next });
    setExpanded(next);
    if (!next) setOpenAgent(null);
  }, [expanded]);

  /**
   * Shared drag-vs-tap gesture for the pill and each agent capsule:
   * - move past threshold → Tauri startDragging (move window)
   * - release without moving → run that element's tap action
   */
  const pillPointer = useCallback(
    (onTap: () => void) => (e: React.PointerEvent) => {
      if (e.button !== 0) return;
      const startX = e.clientX;
      const startY = e.clientY;
      let dragged = false;

      const onMove = (ev: PointerEvent) => {
        if (dragged) return;
        if (Math.abs(ev.clientX - startX) > 4 || Math.abs(ev.clientY - startY) > 4) {
          dragged = true;
          void getCurrentWindow()
            .startDragging()
            .catch(() => undefined);
        }
      };
      const onUp = () => {
        window.removeEventListener("pointermove", onMove);
        window.removeEventListener("pointerup", onUp);
        if (!dragged) onTap();
      };
      window.addEventListener("pointermove", onMove);
      window.addEventListener("pointerup", onUp);
    },
    [],
  );

  /** Expand (if needed) and jump straight into one agent's sessions. */
  const openAgentDirect = useCallback(
    async (id: AgentId) => {
      if (!expanded) {
        await invoke<boolean>("set_expanded", { expanded: true });
        setExpanded(true);
      }
      ackAgentDone(id);
      setOpenAgent(id);
    },
    [expanded, ackAgentDone],
  );

  const loadDetect = async () => {
    const d = await invoke<DetectResult>("detect_agents");
    setDetect(d);
    setSelected({
      claude: d.claude.found,
      grok: d.grok.found,
      codex: d.codex.found,
    });
  };

  const pillLabel = waiting.length > 0 ? `${waiting.length} Pending` : "Agentic AI";
  const openRow = openAgent ? agentRows.find((a) => a.id === openAgent) : null;

  const agentDotState = useCallback(
    (id: AgentId): PipState => {
      const row = agentRows.find((a) => a.id === id);
      if (!row) return "idle";
      return resolveAgentPipState({
        waitN: row.waitN,
        runN: row.runN,
        maxDoneAt: row.maxDoneAt,
        ackedAt: doneAckAt[id] ?? 0,
      });
    },
    [agentRows, doneAckAt],
  );

  return (
    <div
      className="app"
      data-theme={resolvedTheme}
      data-notch={docked ? notch.mode : undefined}
      onPointerEnter={docked ? () => hoverExpand(true) : undefined}
      onPointerLeave={docked ? () => hoverExpand(false) : undefined}
      style={
        notch.width > 0
          ? ({
              "--notch-w": `${notch.width}px`,
              "--notch-h": `${notch.height}px`,
              "--notch-offset": `${notch.offset}px`,
            } as React.CSSProperties)
          : undefined
      }
    >
      {docked && (
        <div
          className="notch-island">
          <span className="notch-wing">
            {AGENTS.map((id) => (
              <span
                key={id}
                className={`notch-light ${agentDotState(id)}`}
                title={agentLabel(id)}
              />
            ))}
          </span>
          {/* Matches the housing exactly; nothing can be drawn here. */}
          <span className="notch-housing" aria-hidden />
          <span className="notch-tail" aria-hidden />
        </div>
      )}

      <div
        className="pill"
        title={`Bondsmiths · ${pillLabel} — drag to move · tap an agent`}
        onPointerDown={pillPointer(() => void toggle())}
      >
        {/* Left wing. Sized to the housing's offset when docked, so the gap that
            follows lands exactly on it rather than merely somewhere mid-row. */}
        <span className="pill-wing">
        <span
          className={`pill-home ${waiting.length ? "warn" : ""} ${expanded ? "open" : ""}`}
          role="button"
          tabIndex={0}
          aria-label={
            waiting.length > 0 ? `${waiting.length} pending` : expanded ? "Collapse" : "Expand"
          }
          onKeyDown={(e) => {
            if (e.key === "Enter" || e.key === " ") {
              e.preventDefault();
              void toggle();
            }
          }}
        >
          {waiting.length > 0 ? (
            <span className="home-count">{waiting.length}</span>
          ) : (
            <span className="home-chev" aria-hidden />
          )}
        </span>

        <span className="pill-sep" aria-hidden />
        </span>

        <span className="agent-caps" aria-label="Agent status">
          {AGENTS.map((id) => {
            const st = agentDotState(id);
            const row = agentRows.find((candidate) => candidate.id === id);
            const sessionPips = buildSessionPips(
              row?.pipSessions ?? [],
              doneAckAt[id] ?? 0,
            );
            const visibleSessionPips = sessionPips.slice(
              0,
              MAX_VISIBLE_SESSION_PIPS,
            );
            const overflowN = sessionPips.length - visibleSessionPips.length;
            // Idle / no sessions: keep one aggregate pip so the capsule still has a status light.
            const pipItems =
              visibleSessionPips.length > 0
                ? visibleSessionPips
                : [
                    {
                      sessionId: `${id}:aggregate`,
                      state: st,
                      updatedAt: 0,
                    },
                  ];
            const pipColumns = Math.min(
              pipItems.length,
              MAX_SESSION_PIP_COLUMNS,
            );
            const usage = usageByAgent[id];
            const { text: usageText, sessionPct, poolPct, warnPct } =
              usageCompactText(usage);
            const usageTitle = usageTitleFor(usage, id);
            const statusTitle =
              sessionPips.length > 0
                ? sessionPipSummary(sessionPips)
                : pipStateLabel(st);
            const label = `${agentLabel(id)}: ${statusTitle}; ${usageTitle}`;
            // Stale: last-good values kept but marked with a "~" symbol (never color
            // alone) so the reading isn't mistaken for fresh. See issue #10.
            const isStaleUsage = usage?.status === "stale";
            const staleMark = isStaleUsage ? "~" : "";
            const usageClass =
              (warnPct == null
                ? "unknown"
                : warnPct <= 0
                  ? "empty"
                  : warnPct < 20
                    ? "low"
                    : "") + (isStaleUsage ? " stale" : "");
            // Dual (5h + longer pool) stacks; single value (Codex/Grok) is centered.
            const isDualUsage = sessionPct != null && poolPct != null;
            const usageTop =
              sessionPct != null
                ? `${staleMark}${sessionPct}%`
                : poolPct != null
                  ? `${staleMark}${poolPct}%`
                  : usageText;
            const usageBottom = isDualUsage ? `${staleMark}${poolPct}%` : null;
            const pipsClass =
              pipItems.length > 3
                ? "cap-pips many"
                : `cap-pips cols-${Math.min(pipColumns, 3)}`;
            return (
              <span
                key={id}
                className={`agent-cap ${id} ${st}`}
                role="button"
                tabIndex={0}
                title={label}
                aria-label={label}
                onPointerDown={(e) => {
                  e.stopPropagation();
                  pillPointer(() => void openAgentDirect(id))(e);
                }}
                onKeyDown={(e) => {
                  if (e.key === "Enter" || e.key === " ") {
                    e.preventDefault();
                    void openAgentDirect(id);
                  }
                }}
              >
                <AgentIcon id={id} size={15} />
                <span
                  className={`cap-usage ${usageClass}${isDualUsage ? " dual" : " single"}`}
                  title={usageTitle}
                >
                  {isDualUsage ? (
                    <>
                      <span className="cap-usage-session">{usageTop}</span>
                      <span className="cap-usage-week">{usageBottom}</span>
                    </>
                  ) : (
                    <span className="cap-usage-single">{usageTop}</span>
                  )}
                </span>
                <span className={pipsClass} aria-hidden>
                  {pipItems.map((pip) => (
                    <span
                      key={pip.sessionId}
                      className={`cap-pip ${pip.state}`}
                    />
                  ))}
                </span>
                {overflowN > 0 && (
                  <span className="cap-pip-overflow" aria-hidden>
                    +{overflowN}
                  </span>
                )}
              </span>
            );
          })}
        </span>
      </div>

      {expanded && (
        <div
          className="panel"
          data-docked={docked && wizard === "hidden" && !openAgent ? "true" : undefined}
        >
          {docked && wizard === "hidden" && !openAgent && (
            <div className="notch-panel" ref={panelRef}>
              {AGENTS.map((id) => {
                const rows = sessions.filter((s) => s.source === id);
                const usage = usageByAgent[id];
                const { text: usageText } = usageCompactText(usage);
                const row = agentRows.find((candidate) => candidate.id === id);
                const pips = buildSessionPips(row?.pipSessions ?? [], doneAckAt[id] ?? 0);
                return (
                  <div className="na-agent" key={id}>
                    <div className="na-head">
                      <AgentIcon id={id} size={13} />
                      <span className="na-name">{agentLabel(id)}</span>
                      <span className="na-pips">
                        {pips.length > 0 ? (
                          pips.slice(0, MAX_VISIBLE_SESSION_PIPS).map((p) => (
                            <span key={p.sessionId} className={`notch-light ${p.state}`} />
                          ))
                        ) : (
                          <span className={`notch-light ${agentDotState(id)}`} />
                        )}
                      </span>
                      <span className="na-usage">{usageText}</span>
                    </div>
                    {rows.length > 0 ? (
                      <ul className="na-sessions">
                        {rows.slice(0, 4).map((s) => (
                          <li key={s.session_id} title={statusLabel(s)}>
                            <span className="na-title">{s.title || s.cwd || s.session_id}</span>
                            <span
                              className={`notch-light na-session-light ${s.status === "stale" ? "running" : s.status}`}
                            />
                          </li>
                        ))}
                      </ul>
                    ) : (
                      <p className="na-empty">No sessions</p>
                    )}
                  </div>
                );
              })}
              <div className="na-footer">
                {themeControl}
                <button
                  type="button"
                  className="na-setup"
                  title="Connect or re-check agents"
                  onClick={() => {
                    void loadDetect();
                    setWizard("welcome");
                  }}
                >
                  Setup
                </button>
              </div>
            </div>
          )}
          <div
            className="resize-handle resize-e"
            title="Drag to resize"
            onPointerDown={onResizePointerDown("e")}
          />
          <div
            className="resize-handle resize-s"
            title="Drag to resize"
            onPointerDown={onResizePointerDown("s")}
          />
          <div
            className="resize-handle resize-se"
            title="Drag to resize"
            onPointerDown={onResizePointerDown("se")}
          />
          {/* Always visible when expanded — survives agent drill-in, wizard, and reopen. */}
          <div className="toolbar theme-toolbar" aria-label="Appearance">
            <span className="theme-toolbar-label">Theme</span>
            <span className="toolbar-spacer" />
            {themeControl}
          </div>
          {wizard !== "hidden" ? (
            <div className="wizard">
              {wizard === "welcome" && (
                <>
                  <h2>Connect AI</h2>
                  <p className="msg">
                    Connect Claude, Codex, and Grok Build. Tap a name to open its conversations.
                  </p>
                  <div className="toolbar">
                    <button
                      type="button"
                      onClick={async () => {
                        await loadDetect();
                        setWizard("agents");
                      }}
                    >
                      Continue
                    </button>
                    <button
                      type="button"
                      onClick={async () => {
                        await invoke("mark_onboarded");
                        setWizard("hidden");
                      }}
                    >
                      Later
                    </button>
                  </div>
                </>
              )}

              {wizard === "agents" && detect && (
                <>
                  <h2>Choose agents to connect</h2>
                  {AGENTS.map((a) => {
                    const info = detect[a];
                    return (
                      <label
                        key={a}
                        className="row"
                        style={{
                          cursor: info.found ? "pointer" : "not-allowed",
                          opacity: info.found ? 1 : 0.5,
                        }}
                      >
                        <input
                          type="checkbox"
                          disabled={!info.found}
                          checked={!!selected[a] && info.found}
                          onChange={(e) =>
                            setSelected((s) => ({ ...s, [a]: e.target.checked }))
                          }
                        />
                        <div className="meta">
                          <div className="t">{agentLabel(a)}</div>
                          <div className="s">
                            {info.kind ? `${info.kind} · ` : ""}
                            {info.found
                              ? info.installed
                                ? "Hooks installed"
                                : "Detected · ready to install"
                              : "Not found on this machine"}
                          </div>
                        </div>
                      </label>
                    );
                  })}
                  <div className="toolbar">
                    <button
                      type="button"
                      onClick={async () => {
                        const first = AGENTS.find((a) => selected[a]);
                        if (!first) {
                          setInstallMsg("Select at least one agent");
                          return;
                        }
                        const p = await invoke<PreviewResult>("preview_install", {
                          agent: first,
                        });
                        setPreview({ agent: first, path: p.path, after: p.after });
                        setWizard("preview");
                      }}
                    >
                      Preview & install
                    </button>
                    <button type="button" onClick={() => setWizard("welcome")}>
                      Back
                    </button>
                  </div>
                  {installMsg && <p className="msg">{installMsg}</p>}
                </>
              )}

              {wizard === "preview" && (
                <>
                  <h2>Preview · {preview ? agentLabel(preview.agent) : ""}</h2>
                  <p className="msg">{preview?.path}</p>
                  {preview && <pre>{preview.after.slice(0, 1800)}</pre>}
                  <div className="toolbar">
                    <button
                      type="button"
                      onClick={async () => {
                        const agents = AGENTS.filter((a) => selected[a]);
                        const lines: string[] = [];
                        for (const a of agents) {
                          const r = await invoke<ApplyResult>("apply_install", { agent: a });
                          lines.push(
                            `${agentLabel(a)}: ${r.ok ? "OK" : "FAIL " + (r.error ?? "")}`,
                          );
                        }
                        setInstallMsg(lines.join("\n"));
                        await invoke("mark_onboarded");
                        await loadDetect();
                        setWizard("done");
                      }}
                    >
                      Install selected
                    </button>
                    <button type="button" onClick={() => setWizard("agents")}>
                      Back
                    </button>
                  </div>
                </>
              )}

              {wizard === "done" && (
                <>
                  <h2>Done</h2>
                  <p className="msg">
                    The home view always shows 3 agents. Open one to see its sessions.
                  </p>
                  {installMsg && <pre>{installMsg}</pre>}
                  <div className="toolbar">
                    <button type="button" onClick={() => setWizard("hidden")}>
                      Get started
                    </button>
                  </div>
                </>
              )}
            </div>
          ) : openRow ? (
            <>
              <div className="toolbar">
                <button type="button" onClick={() => setOpenAgent(null)}>
                  ← Agentic AI
                </button>
                <button
                  type="button"
                  onClick={() =>
                    void invoke<AppSnapshot>("inject_permission", { source: openRow.id }).then(
                      setSnapshot,
                    )
                  }
                >
                  Simulate permission
                </button>
              </div>

              <div className="row agent-head">
                <span className="avatar avatar-icon">
                  <AgentIcon id={openRow.id} size={18} />
                </span>
                <div className="meta">
                  <div className="t">{agentLabel(openRow.id)}</div>
                  <div className="s usage-detail" title={usageTitleFor(usageByAgent[openRow.id], openRow.id)}>
                    {(() => {
                      const u = usageByAgent[openRow.id];
                      if (!u || u.status === "unsupported") return "Usage unavailable";
                      if (u.status === "unknown") return "Usage unknown";
                      if (u.status === "error") return "Usage error — hover for detail";
                      const sessionPct = usageWindowPct(u, SESSION_USAGE_LABELS);
                      const pool = usagePoolPct(u);
                      const bits: string[] = [];
                      if (sessionPct != null) bits.push(`5h ${sessionPct}%`);
                      if (pool.pct != null) {
                        bits.push(`${pool.label} ${pool.pct}%`);
                      }
                      if (bits.length === 0 && u.primary_pct != null) {
                        bits.push(`${Math.round(u.primary_pct)}%`);
                      }
                      const body = bits.length ? bits.join(" · ") : "No usage windows";
                      // Explicit, non-color stale marker; hover the row for the full reason.
                      return u.status === "stale" ? `${body} · stale (hover)` : body;
                    })()}
                  </div>
                </div>
              </div>

              {openRow.sessions.length === 0 && (
                <div className="empty">No conversations yet.</div>
              )}

              {openRow.sessions
                .filter(
                  (s) =>
                    s.status === "running" || s.status === "done" || s.status === "waiting",
                )
                .map((s) => (
                  <div
                    className={`row session-row ${
                      s.status === "waiting" || s.status === "running"
                        ? "is-running"
                        : s.status === "done"
                          ? "is-done"
                          : ""
                    }`}
                    key={s.session_id}
                  >
                    <div className="meta">
                      <div className="t" title={s.title}>
                        {s.title || "Untitled conversation"}
                      </div>
                      <div className="s">
                        {s.cwd ? s.cwd.replace(/^.*[\\/]/, "") || s.cwd : ""}
                      </div>
                    </div>
                    <span
                      className={`chip ${
                        s.status === "waiting"
                          ? "wait"
                          : s.status === "running"
                            ? "run"
                            : s.status === "done"
                              ? "done"
                              : ""
                      }`}
                    >
                      {statusLabel(s)}
                    </span>
                  </div>
                ))}

              {primaryWait?.source === openRow.id && (
                  <div className="perm">
                    <div className="warn">
                      Permission needed · {primaryWait.tool}
                    </div>
                    <div className="file">{primaryWait.detail}</div>
                    <div className="btns">
                      <button
                        type="button"
                        className="btn btn-deny"
                        onClick={() =>
                          void onDecision(primaryWait.id, "deny")
                        }
                      >
                        Deny (N)
                      </button>
                      <button
                        type="button"
                        className="btn btn-allow"
                        onClick={() =>
                          void onDecision(primaryWait.id, "allow")
                        }
                      >
                        Allow (Y)
                      </button>
                    </div>
                  </div>
                )}
            </>
          ) : (
            <>
              <div className="toolbar">
                <button
                  type="button"
                  onClick={async () => {
                    await loadDetect();
                    setWizard("welcome");
                  }}
                >
                  Connect AI
                </button>
              </div>

              {agentRows.map((a) => (
                <button
                  type="button"
                  key={a.id}
                  className="row agent-row"
                  onClick={() => {
                    ackAgentDone(a.id);
                    setOpenAgent(a.id);
                  }}
                >
                  <span className="avatar avatar-icon">
                    <AgentIcon id={a.id} size={18} />
                  </span>
                  <div className="meta">
                    <div className="t">{agentLabel(a.id)}</div>
                    <div className="s">
                      {(() => {
                        const u = usageByAgent[a.id];
                        const { sessionPct } = usageCompactText(u);
                        const pool = usagePoolPct(u);
                        if (sessionPct != null && pool.pct != null) {
                          return `5h ${sessionPct}% · ${pool.label} ${pool.pct}%`;
                        }
                        if (sessionPct != null) return `5h ${sessionPct}%`;
                        if (pool.pct != null) return `${pool.label} ${pool.pct}%`;
                        return usageTitleFor(u, a.id);
                      })()}
                    </div>
                  </div>
                  {a.waitN > 0 ? (
                    <span className="chip wait">{a.waitN} Pending</span>
                  ) : a.runN > 0 ? (
                    <span className="chip run">{a.runN} Running</span>
                  ) : null}
                </button>
              ))}

              {primaryWait && (
                <div className="perm">
                  <div className="warn">
                    Permission needed · {agentLabel(primaryWait.source)} ·{" "}
                    {primaryWait.tool}
                  </div>
                  <div className="file">{primaryWait.detail}</div>
                  <div className="btns">
                    <button
                      type="button"
                      className="btn btn-deny"
                      onClick={() =>
                        void onDecision(primaryWait.id, "deny")
                      }
                    >
                      Deny (N)
                    </button>
                    <button
                      type="button"
                      className="btn btn-allow"
                      onClick={() =>
                        void onDecision(primaryWait.id, "allow")
                      }
                    >
                      Allow (Y)
                    </button>
                  </div>
                </div>
              )}

              {installMsg && <div className="empty">{installMsg}</div>}
            </>
          )}
        </div>
      )}
    </div>
  );
}
