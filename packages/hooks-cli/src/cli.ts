#!/usr/bin/env node
/**
 * Agent hook entrypoint.
 * stdin: agent-native JSON (Claude / Grok / Codex shapes)
 * connects to Bondsmiths bridge; fail-open if unavailable.
 */
import net from "node:net";
import {
  DEFAULT_BRIDGE_PORT,
  encodeLine,
  type Decision,
  type Envelope,
  type Source,
} from "@bondsmiths/protocol";
import { normalize } from "./normalize.js";

function parseArgs(argv: string[]) {
  let source: Source = "claude";
  let timeoutMs = 120_000;
  let port = Number(process.env.WIN_ISLAND_BRIDGE_PORT) || DEFAULT_BRIDGE_PORT;
  for (let i = 0; i < argv.length; i++) {
    const a = argv[i];
    if (a === "--source" && argv[i + 1]) {
      const s = argv[++i]!.toLowerCase();
      if (s === "claude" || s === "codex" || s === "grok") source = s;
    } else if (a === "--timeout-ms" && argv[i + 1]) {
      timeoutMs = Number(argv[++i]);
    } else if (a === "--port" && argv[i + 1]) {
      port = Number(argv[++i]);
    }
  }
  return { source, timeoutMs, port };
}

export function emitDecision(source: Source, decision: Decision): number {
  const allow = decision.decision === "allow";
  if (source === "grok") {
    if (allow) {
      process.stdout.write(`${JSON.stringify({ decision: "allow" })}\n`);
      return 0;
    }
    process.stdout.write(
      `${JSON.stringify({
        decision: "deny",
        reason: decision.reason || "denied by Bondsmiths",
      })}\n`,
    );
    return 2;
  }
  // PermissionRequest decision schema: hookSpecificOutput.decision.behavior.
  const body = {
    hookSpecificOutput: {
      hookEventName: "PermissionRequest",
      decision: { behavior: allow ? "allow" : "deny" },
    },
  };
  process.stdout.write(`${JSON.stringify(body)}\n`);
  // Claude only parses structured JSON on exit 0. Deny is carried by
  // decision.behavior rather than mixing JSON with a blocking exit 2.
  return 0;
}

/** A decision we could not obtain is denied, never silently allowed — matching
 * fallback_decision() in crates/bondsmiths-hooks. Events that need no decision
 * yield null so the agent continues unimpeded. */
function fallbackDecision(env: Envelope, reason: string): Decision | null {
  return env.needs_decision
    ? { id: env.id, decision: "deny", reason }
    : null;
}

function sendToBridge(
  env: Envelope,
  port: number,
  timeoutMs: number,
): Promise<Decision | null> {
  return new Promise((resolve) => {
    const socket = net.connect({ host: "127.0.0.1", port });
    let settled = false;
    const finish = (d: Decision | null) => {
      if (settled) return;
      settled = true;
      try {
        socket.destroy();
      } catch {
        /* ignore */
      }
      resolve(d);
    };

    const timer = setTimeout(() => {
      finish(fallbackDecision(env, "timeout"));
    }, timeoutMs);

    socket.setEncoding("utf8");
    socket.on("error", () => {
      clearTimeout(timer);
      finish(fallbackDecision(env, "bridge_unavailable"));
    });
    socket.on("connect", () => {
      socket.write(encodeLine(env));
      if (!env.needs_decision) {
        clearTimeout(timer);
        finish({ id: env.id, decision: "allow", reason: "no_decision_needed" });
      }
    });

    let buf = "";
    socket.on("data", (chunk: string) => {
      buf += chunk;
      const nl = buf.indexOf("\n");
      if (nl >= 0) {
        const line = buf.slice(0, nl);
        try {
          const d = JSON.parse(line) as Decision;
          clearTimeout(timer);
          finish(d);
        } catch {
          clearTimeout(timer);
          finish(fallbackDecision(env, "bad_json"));
        }
      }
    });
  });
}

async function main() {
  const { source, timeoutMs, port } = parseArgs(process.argv.slice(2));
  const chunks: Buffer[] = [];
  for await (const c of process.stdin) chunks.push(c as Buffer);
  const text = Buffer.concat(chunks).toString("utf8").trim() || "{}";
  let raw: Record<string, unknown> = {};
  try {
    raw = JSON.parse(text) as Record<string, unknown>;
  } catch {
    raw = { message: text.slice(0, 200) };
  }

  const envelope = normalize(source, raw);
  const decision = await sendToBridge(envelope, port, timeoutMs);

  if (decision === null) {
    process.exit(0);
  }

  if (!envelope.needs_decision) {
    process.exit(0);
  }

  process.exit(emitDecision(source, decision));
}

main().catch(() => process.exit(0));
