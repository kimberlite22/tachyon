# Tachyon: Agent Guide

Tachyon (by Paramythion) is a fast, lightweight, deeply customizable, AI-agent-native browser written in Rust (Slint UI + Windows Edge WebView2).

Ship working fixes cleanly; fix root causes; never hide errors, skipped checks, or side effects.

**Never use AI image generation.** Manually drawn SVG/vector graphics in code are fine.

## Machine Safety and Cloud CI

- **Never run `cargo test` or `cargo build --release` locally on Tim's PC:**
  - Local fast Rust checks: `powershell -ExecutionPolicy Bypass -File tools\check-rust.ps1` (add `-Clippy`, `-Fmt`, or `-FmtCheck`). Serialized by mutex, capped to 4 jobs at BelowNormal priority, using shared target dir `%USERPROFILE%\.cargo-target\tachyon`.
  - Full test and lint suites (cloud-only): `powershell -ExecutionPolicy Bypass -File tools\test.ps1` (supports `-Only lint,test`, `-NoWait`, `-CheckRun <id>`, `-NoCache`). Pushes a throwaway `test-run/<id>` snapshot branch to GitHub, runs `.github/workflows/tests.yml` on GitHub's Windows runners, prints PASS/FAIL + wall times, and deletes the throwaway branch.
  - Optimized release builds (cloud-only): `powershell -ExecutionPolicy Bypass -File tools\build-cloud.ps1` (supports `-Ref <branch-or-sha>`, `-NoWait`, `-RunId <id>`). Builds `tachyon.exe` on GitHub's Windows runner and downloads it into `dist\cloud\tachyon.exe` with SHA-256 verification.
- **Check before opening visible windows:** Prefer headless checks first. Do not steal focus while Tim is playing a fullscreen game or dictating.
- **No AI attribution:** Never add `Co-Authored-By` or "Generated with" lines in commits or PRs.
- **Secrets:** Never commit or print tokens, cookies, or saved passwords.

## Git Workflow

- Branch/worktree from fresh `origin/main` for feature and fix PRs; rebase before pushing if behind.
- Run `tools\check-rust.ps1 -Clippy` locally and `tools\test.ps1` in the cloud before merging.
- Fast-forward `main` (`git pull --ff-only`) after merging.

## Architecture Overview

- `ui/app.slint`: Slint desktop UI (zero animations, custom `Theme` global driven by `theme.toml`, native purple `AGENT` tab badge and accent stripe, minimal blank New Tab option, optional status bar).
- `src/app.rs`: Main UI-thread controller, tab lifecycle, shortcuts, settings sync, MCP dispatch, and DevTools docking.
- `src/theme.rs`: Live-reloadable `theme.toml` color/height config (`Ctrl+Alt+R`) and global `user.css` page injection.
- `src/config.rs`: `config.toml` defaults (memory budgets, minimal chrome flags, `!bangs`, MCP/CDP ports).
- `src/tabs.rs`: Pure-logic tab residency policy (live, suspended via `TrySuspend`, discarded; protects pinned, audible, unsaved-input, and agent tabs).
- `src/mcp.rs` & `src/devtools.rs`: Built-in local MCP server (`/mcp/{token}`, `/health`, `/api/{token}/cdp`, `/api/{token}/open`, `/api/{token}/close-agent`) and native WebView2 CDP remote debugging (`--remote-debugging-port=9222`).
- `src/webview.rs`: WebView2 COM integration, startup script injection, adblock filtering, extensions, and downloads.
- `src/import/`: Direct bookmark/history import from Chrome, Vivaldi, Edge, Brave, and Firefox, plus CSV password import into Tachyon's own encrypted WebView2 store.
