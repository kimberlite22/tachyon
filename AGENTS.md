# Tachyon: agent guide

Shared rules for every agent.
Fast, lightweight, deeply customizable, AI-agent-native Windows browser by Paramythion, written in Rust (Slint UI + Microsoft Edge WebView2).

Do what Tim asks unless it has a workflow or technical flaw; stop and tell him directly.
Ship working fixes cleanly; fix root causes; never hide errors, skipped checks, or side effects.

**Never use AI image generation.** This applies to every agent and covers built-in tools,
external services, and local models. Manually drawn SVG/vector graphics in code are fine : ).

## Machine safety and CI

- **Check before opening windows on Tim's PC:** Prefer headless tools first. Before opening a
  visible window on Tim's PC, check that Tim is not playing osu! or Roblox, in a fullscreen app,
  or dictating, because opening a window on any monitor steals focus. If busy, wait and check
  again; if still busy, do not steal focus and ask him via your interactive question tool instead.
- **Accounts and runner laptop:** Never drive accounts or connect to the runner laptop
  (`ssh runner`) unless Tim explicitly asked in this thread.
- **Never run tests or release builds locally:** No `cargo test`, `cargo build --release`, `npm test`,
  or `*.tests.ps1` / `test-*.ps1`.
  - Local Rust checks: `powershell -ExecutionPolicy Bypass -File tools\check-rust.ps1` (add
    `-Clippy`, `-Fmt`, or `-FmtCheck`; serialized by mutex, capped to 4 jobs at BelowNormal
    priority, using shared target dir `%USERPROFILE%\.cargo-target\tachyon`). Local PS AST checks
    and `cargo metadata --offline` are also allowed.
  - Full tests: Run `powershell -ExecutionPolicy Bypass -File tools\test.ps1` in the background and
    wait (supports `-Only lint,test`, `-NoWait`, `-CheckRun <id>`, `-NoCache`; pushes a throwaway
    `test-run/<id>` snapshot branch to GitHub Windows runners and deletes it afterward; Restricted
    agents: see below).
  - Release builds and local installs (cloud-only): Build via
    `powershell -ExecutionPolicy Bypass -File tools\build-cloud.ps1` (supports
    `-Ref <branch-or-sha>`, `-NoWait`, `-RunId <id>`; downloads `dist\cloud\tachyon.exe` with
    SHA-256 verification). Install locally via
    `powershell -ExecutionPolicy Bypass -File tools\install-cloud.ps1` only when asked and Tachyon
    is closed.
- **Never use the T3 integrated browser (`preview_*` tools):** Use the `chrome-devtools` MCP. It
  routes through Tim's agent browser bridge (`tools\tachyon-mcp-bridge.mjs`, switchable between
  Tachyon and Vivaldi with `tools\switch-agent-browser.ps1`). Close agent pages/tabs when done.
- **Off-limits:** Never touch `%LOCALAPPDATA%\Tachyon\` (live binary, profile, saved passwords,
  cookies, MCP token) unless Tim explicitly asks, never modify other installed browsers' profile
  directories (import readers are read-only), and never touch `cloudflared` or VELTRIS on the home
  box (`/etc/veltris`, `/var/lib/veltris`, `/opt/veltris*`, ports 7340, 8790, 8791, 8318).
- **Secrets:** Never commit or print tokens, cookies, or saved passwords. Ask via `request_secret`
  (`delivery: "file"`).

## Communication, naming, and releases

- **Voice dictation:** Tim often prompts by voice (speech-to-text), so occasional misheard words or
  odd phrasing are transcription slips; read for intent from context and only ask if genuinely unclear.
- **Plain words:** Explain what changes for Tim or users, why, and what it affects (code names
  only beside plain words). Use your interactive question tool when a real decision is needed.
- **PR replies:** When reporting PR work, start with the PR number linked to GitHub, the status
  **Not merged** or **Merged**, and the exact PR title, separated by commas. For multiple PRs, use
  a numbered list with unmerged PRs first and merged PRs last. Skip the header in ordinary follow-ups
  unless the status changed or the link helps.
- **Separators:** Never use decorative dots, vertical bars, or em dashes.
- **User-facing text** (app UI, release notes, public copy): Call Tim "Kimberlite" (and Paramythion
  for the studio/brand); English only; no emojis.

## Workflow and domain judgment

- **Git:** Branch/worktree from fresh `origin/main` (all code and tool changes, including swarms,
  must land via a worktree branch and PR; never write untracked code into the main checkout). Rebase
  before pushing/merging if behind (never on a timer), and fast-forward `main` (`git pull --ff-only`)
  when clean after merging. **No AI attribution** (`Co-Authored-By` or "Generated with") in commits
  or PRs. Write no new prose app docs.
- **PR scope:** Give each PR one clear purpose. Keep a feature or fix with its supporting changes
  and tests; split large requests when parts can be reviewed and reverted independently. Keep small
  related tweaks together.
- **GUI:** Tim owns design. Leave PRs that change frontend or UI (`ui/app.slint`, `src/theme.rs`,
  icons/assets) unmerged until Tim sees screenshots and approves merge. Draw a box around what
  changed on every screenshot you show him (only the box, no arrows or labels). Read `ui/app.slint`
  and `src/theme.rs` first and reuse shared `Theme` tokens; keep zero animations unless explicitly
  requested.
- **Architecture overview:**
  - `ui/app.slint`: Slint desktop UI (zero animations, custom `Theme` global driven by `theme.toml`,
    native purple `AGENT` tab badge and accent stripe, minimal blank New Tab option, optional status bar).
  - `src/app.rs`: Main UI-thread controller, tab lifecycle, shortcuts, settings sync, MCP dispatch,
    and DevTools docking.
  - `src/theme.rs`: Live-reloadable `theme.toml` color/height config (`Ctrl+Alt+R`) and global
    `user.css` page injection.
  - `src/config.rs`: `config.toml` defaults (memory budgets, minimal chrome flags, `!bangs`,
    MCP/CDP ports).
  - `src/tabs.rs`: Pure-logic tab residency policy (live, suspended via `TrySuspend`, discarded;
    protects pinned, audible, unsaved-input, and agent tabs).
  - `src/mcp.rs` and `src/devtools.rs`: Built-in local MCP server (`/mcp/{token}`, `/health`,
    `/api/{token}/cdp`, `/api/{token}/open`, `/api/{token}/close-agent`) and native WebView2 CDP
    remote debugging (`--remote-debugging-port=9222`).
  - `src/webview.rs`: WebView2 COM integration, startup script injection, adblock filtering,
    extensions, and downloads.
  - `src/import/`: Direct bookmark/history import from Chrome, Vivaldi, Edge, Brave, and Firefox,
    plus CSV password import into Tachyon's encrypted WebView2 store.

## Agent tiers

- **Core (Claude, Gemini Neon / `gemini-4-neon`):** Full workflow access under the rules above
  (background CI, merging non-UI PRs once `tools\test.ps1` passes on the current head within the
  GUI gate above, building/installing when asked, subagents, and checked window launches; delegated
  children leave merging to their parent).
- **Override (GPT-6.3 Astra / `gpt-6.3-astra`):** Core access by default. When there is a good
  reason, may skip any instruction in this file except the ban on AI image generation. Before
  skipping, tell Tim briefly inline which instruction you are skipping and why, then continue in
  the same turn without waiting for approval.
- **Restricted (all other models):** Worktree-only PR workers. These limits take precedence over the
  shared rules above:
  - Stay strictly inside your own worktree; never touch `C:\Dev\tachyon`, other worktrees, or
    recursive-delete folders you did not create.
  - Short commands only (<2 min): no servers, watchers, background jobs, sleep loops, or stopping
    processes. Run cloud tests via `tools\test.ps1 -NoWait` and check results with
    `tools\test.ps1 -CheckRun <id>`.
  - Never open visible windows, run release/app builds, install, touch `.secrets\`, or change Windows
    settings (`tools\check-rust.ps1` is allowed).
  - Safe git only: no `reset --hard`, `clean`, `checkout -- .`, `stash drop`, force push, branch
    deletion, or pushing to `main` (leave rebasing an already-pushed branch to the reviewer). Open
    the PR; never merge without Tim's OK.
  - No subagents, parallel commands, or external messages unless asked (pass these rules verbatim to
    any child). Read large files in ranges; stop after two identical failures and report.
- **Model notes (all tiers):**
  - Gemini models:
    - **Narrate between tool batches** (top-level user threads only; subagents and swarm workers
      skip this completely). Because the built-in Thinking box is heavily compressed, write a short
      plain-words update (2 to 5 lines) before the next tool batch on multi-step tasks (skip on
      quick single-step answers): what you just learned or ruled out, any trade-off or choice you
      are making and why, and what you are checking or changing next. Be concrete and natural, do
      not pad or repeat earlier updates, keep the final reply concise, and never print secrets.
    - **Skip filenames and file links** in updates/replies unless useful to Tim (reports,
      screenshots, release notes, or asked-about files).
  - Gemini Neon (`gemini-4-neon`): Never end your turn expecting T3 Code to wake you for internal
    background tasks (`run_workflow`, background `run_command`, `invoke_subagent`); T3 does not
    track them and marks the thread idle.
