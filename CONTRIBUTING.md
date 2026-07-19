# Contributing

## Before opening a change

- Use a disposable Windows profile or test directory for provider-hook tests.
- Do not include real provider settings, transcripts, prompts, session IDs, credentials, tokens, screenshots, deployment backups, or generated binaries.
- Keep changes scoped and explain any change that affects hook installation, permission decisions, window geometry, or local data.

## Local checks

```powershell
npm ci
npm run verify
```

Rust formatting requires the `rustfmt` component. The release build is optional for source-only changes, but changes to Tauri packaging or the sidecar must also run `npm run build`.

## Pull requests

- Use a focused branch and descriptive commit.
- Include the checks you ran and any environment limitation.
- Do not request a review until the staged diff has been checked for secrets and personal information.
- Never use real credentials to reproduce a bug in a pull request.
