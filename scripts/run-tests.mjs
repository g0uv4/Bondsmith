#!/usr/bin/env node
// Run a workspace's TypeScript tests under the Node test runner via tsx.
// Cross-platform replacement for the original run-tests.ps1.
import { spawnSync } from "node:child_process";
import { readdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const WORKSPACES = ["protocol", "hooks-cli"];
const workspace = process.argv[2];
if (!WORKSPACES.includes(workspace)) {
  throw new Error(`workspace must be one of ${WORKSPACES.join(", ")}, got "${workspace ?? ""}"`);
}

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "..");
const root = join(repoRoot, "packages", workspace, "src");

function testFiles(dir) {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const path = join(dir, entry.name);
    if (entry.isDirectory()) return testFiles(path);
    return entry.isFile() && entry.name.endsWith(".test.ts") ? [path] : [];
  });
}

const files = testFiles(root).sort();
if (files.length === 0) {
  throw new Error(`No TypeScript tests found under ${root}`);
}

// `tsx` is a workspace devDependency, so go through npm exec rather than assuming
// node_modules/.bin is on PATH.
const result = spawnSync("npm", ["exec", "--", "tsx", "--test", ...files], {
  stdio: "inherit",
  cwd: repoRoot,
  shell: process.platform === "win32",
});
process.exit(result.status ?? 1);
