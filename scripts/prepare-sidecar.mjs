#!/usr/bin/env node
// Stage the hooks binary as a Tauri external binary: Tauri resolves
// `externalBin: ["bondsmiths-hooks"]` to `bondsmiths-hooks-<host-triple><exe>`
// next to tauri.conf.json.
//
// Cross-platform replacement for the original prepare-sidecar.ps1.
import { createHash, randomUUID } from "node:crypto";
import { execFileSync } from "node:child_process";
import {
  chmodSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  readFileSync,
  renameSync,
  rmSync,
  statSync,
} from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "..");
const profile = process.argv[2] ?? "release";
if (profile !== "debug" && profile !== "release") {
  throw new Error(`profile must be "debug" or "release", got "${profile}"`);
}

const exeSuffix = process.platform === "win32" ? ".exe" : "";

function hostTriple() {
  const out = execFileSync("rustc", ["-vV"], { encoding: "utf8" });
  const line = out.split(/\r?\n/).find((l) => l.startsWith("host:"));
  if (!line) {
    throw new Error("could not read the host triple from `rustc -vV`");
  }
  return line.slice("host:".length).trim();
}

function sha256(path) {
  return createHash("sha256").update(readFileSync(path)).digest("hex").toUpperCase();
}

const source = join(repoRoot, "target", profile, `bondsmiths-hooks${exeSuffix}`);
const destination = join(
  repoRoot,
  "apps",
  "tauri",
  "src-tauri",
  `bondsmiths-hooks-${hostTriple()}${exeSuffix}`,
);

if (!existsSync(source)) {
  throw new Error(`Hooks build did not produce ${source}`);
}

mkdirSync(dirname(destination), { recursive: true });
const temporary = `${destination}.tmp-${randomUUID().replaceAll("-", "")}`;
try {
  copyFileSync(source, temporary);
  const sourceHash = sha256(source);
  if (sourceHash !== sha256(temporary)) {
    throw new Error("Sidecar staging hash mismatch");
  }
  // Tauri copies the sidecar into the bundle as-is; without the executable bit the
  // packaged app ships a hooks binary the agent CLIs cannot run.
  if (process.platform !== "win32") {
    chmodSync(temporary, statSync(source).mode | 0o755);
  }
  rmSync(destination, { force: true });
  renameSync(temporary, destination);
  const destinationHash = sha256(destination);
  if (sourceHash !== destinationHash) {
    throw new Error(
      `Sidecar destination hash mismatch: source=${sourceHash} destination=${destinationHash}`,
    );
  }
  console.log(`Prepared sidecar ${destination} SHA-256=${destinationHash}`);
} finally {
  rmSync(temporary, { force: true });
}
