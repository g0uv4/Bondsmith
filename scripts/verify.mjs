#!/usr/bin/env node
// Full workspace verification. Cross-platform replacement for verify.ps1: every
// step runs on Windows, macOS, and Linux, except the PowerShell deploy-script
// parse, which is skipped where PowerShell is not the platform's shell.
import { spawnSync } from "node:child_process";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const repoRoot = join(dirname(fileURLToPath(import.meta.url)), "..");
const onWindows = process.platform === "win32";
const failures = [];

function run(command, args, { shell = false } = {}) {
  const result = spawnSync(command, args, { stdio: "inherit", cwd: repoRoot, shell });
  if (result.error) throw result.error;
  if (result.status !== 0) {
    throw new Error(`${command} ${args.join(" ")} exited with code ${result.status}`);
  }
}

// Since Node 18.20 / 20.12, spawning a `.cmd` shim without a shell throws, so npm
// on Windows has to go through one. Everything else is a real executable, and the
// PowerShell step below passes an argument containing spaces — neither wants a shell.
const npm = (args) => run(onWindows ? "npm.cmd" : "npm", args, { shell: onWindows });

function step(name, action) {
  console.log(`VERIFY ${name}`);
  try {
    action();
    console.log(`PASS ${name}`);
  } catch (error) {
    console.log(`FAIL ${name} : ${error.message}`);
    failures.push(name);
  }
}

step("prepare hooks sidecar", () => {
  run("cargo", ["build", "-p", "bondsmiths-hooks", "--release"]);
  npm(["run", "prepare:sidecar"]);
});
step("npm typecheck", () => npm(["run", "typecheck"]));
step("npm tests", () => npm(["test"]));
step("cargo fmt check", () => run("cargo", ["fmt", "--all", "--", "--check"]));
step("workspace tests", () => run("cargo", ["test", "--workspace"]));
step("workspace check", () => run("cargo", ["check", "--workspace"]));

if (onWindows) {
  step("deploy script AST", () =>
    run("powershell", [
      "-NoProfile",
      "-ExecutionPolicy",
      "Bypass",
      "-Command",
      "$errors = $null; [System.Management.Automation.Language.Parser]::ParseFile(" +
        "(Join-Path $PWD 'scripts/deploy-local.ps1'), [ref]$null, [ref]$errors) | Out-Null; " +
        "if ($errors.Count -gt 0) { throw (($errors | ForEach-Object { $_.Message }) -join '; ') }",
    ]),
  );
} else {
  console.log("SKIP deploy script AST (Windows-only local deployment helper)");
}

step("tauri frontend build", () => npm(["run", "build", "-w", "bondsmiths-tauri"]));

if (failures.length > 0) {
  console.error(`Verification failed: ${failures.join(", ")}`);
  process.exit(1);
}
console.log("PASS verify");
