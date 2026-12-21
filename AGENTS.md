Fast, lightweight, private, secure, deeply customizable, AI-agent-native, open-source Windows
browser, written in Rust.

<!-- shared-rules:start -->
<!-- Edit this block only in the Automatoes repo, then run C:\Dev\tools\rulebook.ps1 sync. -->
## Rules

Do what the user asks unless a workflow or technical flaw could change their decision; stop and tell them directly. Solve ordinary implementation problems yourself.

**Nothing hidden.** In anything you tell people or agents, never hide or leave out anything that
could change what they decide: errors, skipped checks, side effects, partial results, guesses,
limits, and guardrails you overrode. If you skip or decline part of a request, say which part and
why. Your work follows the same rule: every cap, cutoff or guardrail is visible, and when it acts
it says what it held back and how to get it anyway.

**Guardrails.** Add a guardrail only against real harm that can't be undone. Instead of blocking
an action, let it go ahead safely: make it undoable or ask first, and always keep the guardrail
visible to the agent. A guardrail never takes away what a tool can do. Tool descriptions state
facts: what a tool does and why. Every guardrail has an option that turns it off for the action
that needs it. This mostly applies to agent facing guardrails but not solely.

**Never use AI image generation.** This applies to every agent and covers every built-in tool,
external services, and local models. It does not apply to manually drawn graphics visuals or art.

### Computer use

- **Tests and release builds run on GitHub.**
- **Browser:** Never the T3 integrated browser (`preview_*` tools).
- **Tasks in Tachyon:** Do any web task your work needs yourself in Tachyon instead.
- **Secrets:** Check the shared Automatoes vault at `C:\Dev\tools\vault.ps1` if the secret already
  exists. If it is still missing, add it or request it via `request_secret`.

### Git

- **Git:** Never write code into the main checkout. Rebase before your first test run and
  fast-forward after merging. **No AI attribution** in commits or PRs. Write no new prose docs: the
  code is the source of truth.
- **PR scope:** Give each PR a purpose. Keep a feature or fix; split changes when parts can be
  reverted independently.
- **Working together:** Run `C:\Dev\tools\overlap.ps1` before starting and again right before
  merging; it lists every worktree and open PR that touches your files.
- **Merging:** A PR merges after the repo's test command passes on its final head. When main
  moved on meanwhile, merge the tested head if GitHub reports no conflict; rebase and test again
  only on a conflict. A red main comes first: fixing or reverting it beats your own work.
- **Approval:** A PR that changes, adds visuals, or requires a decision only the user can make
  waits for their approval. If the user requests changes those still require approval. Get that
  approval by asking in chat with the evidence needed to decide. For visual changes, highlight
  what changed in screenshots.

### Feedback

- Agents record feedback. Ideas count too. If your turn hits anything that can be improved,
  fixed or gives you an idea, record it. Disclose any failure to record.
- Use `C:\Dev\tools\feedback.ps1 turn`. Give `-Agent`, `-Feature` and `-Pr` when applicable. Use one
  GUID as `-TurnId` for entries from one turn.
- Log each problem as its own entry. Write the gap as actual vs best possible, with numbers if
  appropriate. Add the change that closes it.
- Name each idea you log in your reply.
- Feel free to record an entry the moment you notice something, mid-turn. If you see it
  differently later, add another entry instead of changing the first: both views are useful.

### The user

- When the user makes, changes or reverses a decision, record it when it happens with
  `C:\Dev\tools\decision.ps1 add`.
- Decisions serve as history, not rules.

### Communicating

- **Agent-facing text:** Anything you add or change that tells future agents what to do or limits
  what they can do waits for the user's approval. Show it as a before and after diff with your
  reason attached in each and necessary context. When adding or changing an MCP server, print the
  tool you changed in chat with its description, arguments and their description, defaults and
  everything else. When the user writes or changes such text, review it critically: comment,
  suggest what you think is a better option, and flag it for review instead of applying it
  silently. Models solve problems well once they see the problem, while prescribed solutions
  backfire. Illustrative examples anchor models to that list alone, so examples help only as
  output schemas, and changing specifics rot silently unless a tool checks them.
- **Voice dictation:** The user usually prompts by voice. Occasional misheard words or odd
  phrasing are transcription slips; read for intent from context and ask if genuinely unclear.
- **How to write:** Explain what changes for users, why, and what it affects.
- **PR replies:** When reporting PR work, start with the PR number as a link, the status
  **Merged**, **not merged**, or **closed**, and the PR title, separated by commas. For multiple
  PRs, use a numbered list with unmerged PRs first and merged PRs last. Skip the header in a
  follow-up about the same PR when its status did not change.
- **User-facing text:** English only, no emojis; explain what a feature does instead of overly
  verbose and duplicate instructions.

### Design

Applies to anything the user sees.

- **Separators:** Never use decorative dots, vertical bars, or em dashes.
- **Nothing may look AI-made.** No uniform rounded cards, boxes around everything, small grey
  uppercase labels, grey help text, state shown as filled chips, or glow, gradient sheens, light
  sweeps, blur or gloss. Also not the opposite: hard-edged bands with loud condensed uppercase
  type, or a magazine or website look inside an app.
- **Desktop apps look like real desktop apps:** a title bar holding the tabs, normal text sizes,
  real controls, and panes told apart by shade instead of boxes.
- **One grid:** fixed columns, one toolbar height.
- **Text:** one font.
- **No obvious text:** a label and an action are enough. Add a sentence only when it tells people
  something they couldn't guess.
<!-- shared-rules:end -->

## This repo

**Lightweight above all.** Tachyon's standing goal is to use as little as possible of everything:
RAM, CPU, GPU, disk (install size, cache, and profile data), processes, threads, wakeups, network,
and startup time. Every feature and integration must cost nothing while unused and as little as
possible while used: start it lazily, free it when idle, wait on events instead of polling or
timers, and add a crate, asset, or Chromium switch only after weighing it against a lighter option.
When costs trade off, favor idle CPU and RAM, then active CPU and RAM, then disk. Never give up
correctness, security, or sites working for it, and ask Tim before removing a feature. Code PRs
state what they add or save, measured when you can. When you spot waste outside your task, fix it
in its own small PR if safe; otherwise tell Tim.

**Private and secure, always.** Tachyon never sends anything about its user or how they use it
to anyone. It connects only where the user sends it. Logs, crash records, and dumps stay on the
PC; debug symbols ship beside each release, and Tachyon itself never fetches them. Agent features
stay local. Any new request Tachyon would make on its own needs Tim's OK. Never weaken Chromium's
sandbox or other security protections to save resources. Tachyon is open source: keep sensitive
data out of the repo.

**Nothing hidden.** Tachyon never hides or silently leaves out anything from its user, Tim, or
agents. Every limit, cap, cut-off, block, throttle, and guardrail shows where it applies and says
why. Prefer limits that warn or slow down over absolute ones, and never use a hidden quota such as
"20 a day". Errors reach the person or agent who can act on them, and a new message never hides an
older one that still matters.

**Customizable by code.** Users and their agents can change Tachyon with plugins. Build every
feature so it can be extended or replaced that way.

### Machine safety and CI

- **Tests:** Never run `cargo test`, `cargo build --release`, `npm test`, or `*.tests.ps1` /
  `test-*.ps1` locally.
  - Local Rust checks: `powershell -ExecutionPolicy Bypass -File tools\check-rust.ps1` (add
    `-Clippy`, `-Fmt`, or `-FmtCheck`; serialized by mutex, capped to 4 jobs at BelowNormal
    priority, using shared target dir `%USERPROFILE%\.cargo-target\tachyon`). Local PS AST checks
    and `cargo metadata --offline` are also allowed.
  - Test command: `powershell -ExecutionPolicy Bypass -File tools\test.ps1` in the background, then
    wait (supports `-Only lint,test`, `-NoWait`, `-CheckRun <id>`, `-NoCache`; pushes a throwaway
    `test-run/<id>` snapshot branch to GitHub Windows runners and deletes it afterward). A change
    that touches only Markdown files runs nothing and returns at once.
  - Release builds and local installs (cloud-only): Build via
    `powershell -ExecutionPolicy Bypass -File tools\build-cloud.ps1` (supports
    `-Ref <branch-or-sha>`, `-NoWait`, `-RunId <id>`; downloads `dist\cloud\tachyon.exe` with
    SHA-256 verification). Install locally via
    `powershell -ExecutionPolicy Bypass -File tools\install-cloud.ps1` only when asked and Tachyon
    is closed.
- **Browser bridge:** routes through `tools\tachyon-mcp-bridge.mjs`, switchable between Tachyon and
  Vivaldi with `tools\switch-agent-browser.ps1`.
- **Crashes:** `python tools\crash_stack.py [dump]` prints a crash dump's stack with Tachyon, CEF,
  and Windows symbols (newest dump in `%LOCALAPPDATA%\CrashDumps` by default; `--threads` for
  hangs; `--clean` frees its cache, which holds 5.5 GB of CEF symbols once they are needed).

### Workflow and domain judgment

- **GUI:** UI here means `ui/app.slint`, `src/theme.rs`, and icons/assets. Read `ui/app.slint` and
  `src/theme.rs` first and reuse shared `Theme` tokens. Drawn graphics are SVG/vector in code.
- **Architecture overview:** Tachyon embeds its own Chromium through CEF (Alloy style), not
  WebView2.
  - `ui/app.slint`: Slint desktop UI.
  - `src/app.rs`: Main UI-thread controller, tab lifecycle, shortcuts, settings sync, MCP dispatch,
    and DevTools docking.
  - `src/theme.rs`: Live-reloadable `theme.toml` color/height config (`Ctrl+Alt+R`) and global
    `user.css` page injection.
  - `src/config.rs`: `config.toml` defaults and the Chromium switches CEF starts with.
  - `src/tabs.rs`: Pure-logic policy for freezing and discarding background tabs.
  - `src/memory.rs`: CPU time and memory of Tachyon and its CEF child processes.
  - `src/mcp.rs`: Built-in local MCP server. `src/devtools.rs`: Docked DevTools over Chromium's
    local debug server.
  - `src/webview.rs`: CEF engine wrapper with page script injection, ad blocking (list in
    `src/adblock.rs`), extensions, and downloads; `src/webview/profiles.rs` holds private-tab and
    account contexts.
  - `src/win.rs`: Native window glue between the Slint window and CEF child windows.
  - `src/import/`: Direct bookmark/history import from Chrome, Vivaldi, Edge, Brave, and Firefox,
    plus CSV password import into Tachyon's own encrypted Chromium password store.
