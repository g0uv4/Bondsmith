# Bondsmith

Bondsmiths is a Windows **Agentic AI** control surface: a compact, movable floating island and system tray for monitoring and approving tools from **Claude**, **Codex**, and **Grok Build**.

The GitHub repository is named `Bondsmith`; the current desktop product and package identifiers remain `Bondsmiths` for compatibility.

**Stack:** Tauri 2 + Rust + React.

## Requirements

- Windows 10/11
- Node.js 20+
- Rust stable with the MSVC toolchain and Build Tools
- WebView2 (usually preinstalled on Windows 11)

## Development

```powershell
npm ci
npm run dev
```

On Windows, `dev-tauri.cmd` can prepare the MSVC linker environment before starting the Tauri development app.

## Verification and build

```powershell
npm run verify
npm run build
```

The build creates local Tauri release artifacts under `target/`; generated binaries and installers are intentionally ignored by Git.

## Layout

```text
apps/tauri/                   Tauri 2 app (UI + Rust backend)
packages/protocol/            TypeScript protocol helpers and tests
packages/hooks-cli/           Optional Node hooks CLI and tests
crates/bondsmiths-protocol/   Shared Rust envelope types
crates/bondsmiths-hooks/      Lightweight Rust hooks binary
scripts/                      Verification, deployment, and sidecar helpers
```

## Local data and permissions

When installed, Bondsmiths uses `%APPDATA%\Bondsmiths\` for application state and stores the managed hooks binary under `%APPDATA%\Bondsmiths\bin\`. The app may install or update provider hook entries for Claude, Codex, and Grok when the user explicitly completes onboarding.

The application is designed for local development and review workflows. Do not commit real provider settings, transcripts, prompts, session data, credentials, or generated deployment backups. Use disposable profiles and directories for tests.

## Privacy and security

No provider API key is required by the source tree. Provider authentication remains in the provider's own local profile and is never part of this repository. Please report security issues through the process in [SECURITY.md](SECURITY.md); do not open a public issue containing a secret or personal data.

## License

This project is licensed under the MIT License; see [LICENSE](LICENSE).
