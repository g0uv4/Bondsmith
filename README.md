# Bondsmith

Bondsmiths is an **Agentic AI** control surface for Windows and macOS: a compact, movable floating island plus a system tray / menu bar presence for monitoring and approving tools from **Claude**, **Codex**, and **Grok Build**.

The GitHub repository is named `Bondsmith`; the current desktop product and package identifiers remain `Bondsmiths` for compatibility.

**Stack:** Tauri 2 + Rust + React.

## Requirements

Common to both platforms:

- Node.js 20+
- Rust stable

Windows:

- Windows 10/11
- The MSVC toolchain and Build Tools
- WebView2 (usually preinstalled on Windows 11)

macOS:

- macOS 12 Monterey or newer (Apple silicon or Intel) — the notch-docking code calls `NSScreen` selectors (`safeAreaInsets`, `auxiliaryTopLeftArea`/`auxiliaryTopRightArea`) that don't exist before Monterey; running on 11 would crash on launch, not degrade gracefully
- Xcode Command Line Tools (`xcode-select --install`) — provides `cc`, the linker, and WebKit

## Development

```bash
npm ci
npm run dev
```

On Windows, `dev-tauri.cmd` can prepare the MSVC linker environment before starting the Tauri development app.

On macOS the app runs as a menu bar utility: it has no Dock tile and no app menu (accessory activation policy), and the island follows you across Spaces. Quit it from the menu bar icon.

## Verification and build

```bash
npm run verify
npm run build
```

`npm run verify` runs the same steps on every platform, apart from the PowerShell parse check for the Windows-only `scripts/deploy-local.ps1`, which is skipped elsewhere.

The build creates local Tauri release artifacts under `target/`: an NSIS installer on Windows, and `Bondsmiths.app` plus a `.dmg` under `target/release/bundle/` on macOS. Generated binaries and installers are intentionally ignored by Git.

macOS builds are unsigned and un-notarized. Gatekeeper will therefore block the first launch of a `.dmg` copied from another machine; open it once via right-click → Open, or run `xattr -dr com.apple.quarantine /Applications/Bondsmiths.app`. A locally built `.app` run from `target/` is not quarantined and starts normally.

## Layout

```text
apps/tauri/                   Tauri 2 app (UI + Rust backend)
packages/protocol/            TypeScript protocol helpers and tests
packages/hooks-cli/           Optional Node hooks CLI and tests
crates/bondsmiths-protocol/   Shared Rust envelope types
crates/bondsmiths-hooks/      Lightweight Rust hooks binary
scripts/                      Verification, deployment, and sidecar helpers
```

Platform differences in the Rust backend are confined to `apps/tauri/src-tauri/src/paths.rs` (data directories, home resolution, binary names, desktop app detection) plus a few `cfg(target_os = "macos")` blocks in `lib.rs` for the activation policy, menu bar template icon, and Spaces behaviour. macOS bundle settings live in `apps/tauri/src-tauri/tauri.macos.conf.json`, which Tauri merges over `tauri.conf.json` automatically.

## Local data and permissions

Bondsmiths keeps application state in a per-user data directory and stores the managed hooks binary in its `bin/` subdirectory:

| Platform | Data directory |
| --- | --- |
| Windows | `%APPDATA%\Bondsmiths\` |
| macOS | `~/Library/Application Support/Bondsmiths/` |

The app may install or update provider hook entries for Claude, Codex, and Grok when the user explicitly completes onboarding. It does not keep backup copies of the files it rewrites — `apply_*` runs unconditionally on every launch, so a backup step there would just be an unbounded pile of copies rather than a real safeguard.

The application is designed for local development and review workflows. Do not commit real provider settings, transcripts, prompts, session data, credentials, or generated deployment backups. Use disposable profiles and directories for tests.

## Privacy and security

No provider API key is required by the source tree. Provider authentication remains in the provider's own local profile and is never part of this repository. Please report security issues through the process in [SECURITY.md](SECURITY.md); do not open a public issue containing a secret or personal data.

## License

This project is licensed under the MIT License; see [LICENSE](LICENSE).
