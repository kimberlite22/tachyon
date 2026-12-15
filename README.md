# Tachyon

A fast, lightweight, deeply customizable, AI-agent-native Windows browser written in Rust (Slint UI + Microsoft Edge WebView2), by **Paramythion**.

Originally forked from [linzeyan/LiteBrowser](https://github.com/linzeyan/LiteBrowser) under GPL-3.0.

## Highlights

- **Zero bloat, zero animations:** Minimal dark-first chrome, blank New Tab canvas by default, optional bookmarks bar and status bar, no widgets, no telemetry.
- **Aggressive RAM efficiency:** Background tabs suspend (`TrySuspend`) after 60s and discard when idle or over your memory budget. Pinned, audible, unsaved-input, and active agent tabs stay protected.
- **Live customization (`Ctrl+Alt+R`):**
  - `theme.toml` controls every UI color, AGENT tab accent, and tab/toolbar heights with instant hot-reload.
  - `user.css` injects global custom CSS into every website on load and hot-reloads into open tabs.
  - Custom `!bangs` (`!g`, `!gh`, `!yt`, `!r`, `!w`, `!rs`, plus your own in `config.toml`).
  - Built-in ad/tracker blocker plus user-editable `blocklist.txt`.
- **First-class AI Agent integration:**
  - Native **Chrome DevTools Protocol (CDP)** on port `9222` (`--remote-debugging-port=9222`) for `chrome-devtools-mcp` and Playwright.
  - Built-in local **MCP server** on `127.0.0.1:9340` (token URL written to `%LOCALAPPDATA%\Tachyon\mcp-url.txt`).
  - Agent-opened tabs appear visibly in the background without stealing focus, marked with a purple **AGENT** pill badge and top stripe, with one-click **Close All Agent Tabs** in the tab menu.
- **Easy transition:**
  - Direct bookmark & history import from Chrome, Vivaldi, Edge, Brave, and Firefox (`tachyon://import`).
  - CSV password import into Tachyon's encrypted WebView2 store (`tachyon://passwords`).
  - Chrome Web Store & Edge Add-ons extension installer (`tachyon://extensions`).

## Keyboard Shortcuts

| Shortcut | Action |
|---|---|
| `Ctrl+T` / `Ctrl+N` | New tab |
| `Ctrl+W` / `Ctrl+F4` | Close tab |
| `Ctrl+Shift+T` | Reopen closed tab |
| `Ctrl+Shift+N` | New private tab |
| `Ctrl+L` / `Alt+D` / `F6` | Focus address bar |
| `Ctrl+D` | Toggle bookmark |
| `Ctrl+H` / `Ctrl+Shift+O` / `Ctrl+J` | History / Bookmarks / Downloads |
| `Ctrl+Alt+R` | Hot-reload `theme.toml` and `user.css` |
| `F12` / `Ctrl+Shift+I` | Docked DevTools |
| `F11` | Full screen |
| `Ctrl+0` | Reset zoom to 100% |

## Development Workflow (Cloud-First)

Tachyon keeps local development fast and offloads full test runs and release builds to GitHub Actions Windows runners:

```powershell
# Fast guarded local check (fmt + check or clippy, mutex-serialized, 4 jobs, BelowNormal priority)
powershell -ExecutionPolicy Bypass -File tools\check-rust.ps1 -Clippy

# Run full lint + test suite on GitHub's Windows runners (snapshots uncommitted changes safely)
powershell -ExecutionPolicy Bypass -File tools\test.ps1

# Build an optimized release tachyon.exe on GitHub's Windows runner and download to dist\cloud\
powershell -ExecutionPolicy Bypass -File tools\build-cloud.ps1

# Install the downloaded cloud release binary to %LOCALAPPDATA%\Tachyon\bin\ and update shortcuts
powershell -ExecutionPolicy Bypass -File tools\install-cloud.ps1

# Switch your global AI agent browser bridge between Tachyon and Vivaldi
powershell -ExecutionPolicy Bypass -File tools\switch-agent-browser.ps1 -Browser tachyon
```

## License

GPL-3.0-only. See [LICENSE](LICENSE).
