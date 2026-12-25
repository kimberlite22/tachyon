Fast, lightweight, private, secure, deeply customizable, AI-agent-native, open-source Windows
browser, written in Rust.

## This repo

**Lightweight above all.** Tachyon's standing goal is minimal resource use across RAM, CPU, GPU,
disk, processes, threads, wakeups, network, and startup time. Unused features consume no resources;
active features minimize ongoing cost, and any new dependency, asset, or Chromium flag carries a
permanent cost to weigh against lighter options. When costs trade off, favor idle CPU and RAM,
then active CPU and RAM, then disk. Never trade away correctness, security, or site compatibility
for resource savings, and ask the user before removing a feature. Code PRs state what they add or save,
measured when possible. When you spot waste outside your task, fix it in its own small PR if safe;
otherwise tell the user.

**Private and secure, always.** Tachyon never sends anything about its user or how they use it
to anyone. It connects only where the user sends it. Logs, crash records, and dumps stay on the
PC; debug symbols ship beside each release, and Tachyon itself never fetches them. Agent features
stay local. Any new request Tachyon would make on its own needs the user's OK. Never weaken Chromium's
sandbox or other security protections to save resources, which exposes the host PC to untrusted
web content. Tachyon is open source: anything committed is permanently public, so keep sensitive
data out of the repo.

**Limits and errors.** Prefer visible warnings or slowdowns over hard limits or silent quotas;
hard cutoffs block legitimate work without giving the user a way through. Keep unresolved errors
visible to the person or agent who can act on them, so a newer message never hides an older
failure that still matters.

**Customizable by code.** Users and their agents can change Tachyon with plugins. Build every
feature so it can be extended or replaced that way.

### Machine safety and CI

- **Tests:** Never run `cargo test`, `cargo build --release`, `npm test`, or Chromium/CEF
  integration tests locally (they saturate the PC). Lightweight pure-script unit tests
  (`node --test`, `python -m unittest`, `*.tests.ps1`) may run locally.
  - Local Rust checks: `powershell -ExecutionPolicy Bypass -File tools\check-rust.ps1` (add
    `-Clippy`, `-Fmt`, or `-FmtCheck`; serialized by mutex, default 6 jobs at BelowNormal
    priority, using shared target dir `%USERPROFILE%\.cargo-target\tachyon`). Local PS AST checks
    and `cargo metadata --offline` are also allowed.
  - Test command: `powershell -ExecutionPolicy Bypass -File tools\test.ps1` in the background, then
    wait (supports `-Only lint,test,macos`, `-NoWait`, `-CheckRun <id>`, `-NoCache`; `macos` is
    auto-skipped unless macOS/build/CEF files change; pushes a throwaway
    `test-run/<id>` snapshot branch to GitHub Windows runners and deletes it afterward). A change
    that touches only Markdown files runs nothing and returns at once.
  - Release builds and local installs (cloud-only): Build via
    `powershell -ExecutionPolicy Bypass -File tools\build-cloud.ps1` (supports
    `-Ref <branch-or-sha>`, `-NoWait`, `-RunId <id>`; downloads `dist\cloud\tachyon.exe` with
    SHA-256 verification). Install locally via
    `powershell -ExecutionPolicy Bypass -File tools\install-cloud.ps1` only when asked and Tachyon
    is closed (a running executable cannot be overwritten).
- **Browser bridge:** routes through `tools\tachyon-mcp-bridge.mjs`, switchable between Tachyon and
  Vivaldi with `tools\switch-agent-browser.ps1`.
- **Crashes:** `python tools\crash_stack.py [dump]` prints a crash dump's stack with Tachyon, CEF,
  and Windows symbols (newest dump in `%LOCALAPPDATA%\CrashDumps` by default; `--threads` for
  hangs; `--clean` frees its cache, which holds multi-GB CEF symbols once fetched).

### Workflow and domain judgment

- **GUI:** Read `ui/app.slint` and `src/theme.rs` first and reuse shared `Theme` tokens. Drawn
  graphics are SVG or vector in code.
- **Architecture:** Tachyon embeds its own Chromium through CEF (Alloy style), not WebView2, with
  native window glue hosting CEF child windows inside the Slint window. Key entry points:
  - `ui/app.slint`: Slint desktop UI.
  - `src/app.rs`: UI-thread coordination (tab lifecycle, shortcuts, settings, MCP, DevTools).
  - `src/webview.rs`: Chromium/CEF Alloy integration.
  Other non-obvious facts: `theme.toml` colors and heights reload live (`Ctrl+Alt+R`), DevTools
  docks over Chromium's local debug server, and imported passwords go into Tachyon's own encrypted
  Chromium store. Read the source files directly for module details instead of relying on a list
  here.
