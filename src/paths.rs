//! Where Tachyon keeps its files.
//!
//! Lookup order for the data directory:
//! 1. `TACHYON_DATA` environment variable
//! 2. `<exe dir>\data` when `<exe dir>\portable.txt` or `<exe dir>\data` exists (portable mode)
//! 3. `%LOCALAPPDATA%\Tachyon`
//! 4. `.\TachyonData` as a last resort

use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Paths {
    pub root: PathBuf,
}

impl Paths {
    pub fn detect() -> Self {
        let root = data_root();
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        let _ = builder.create(&root);
        let paths = Self { root };
        let _ = std::fs::create_dir_all(paths.extensions_dir());
        paths
    }

    pub fn config(&self) -> PathBuf {
        self.root.join("config.toml")
    }
    pub fn theme(&self) -> PathBuf {
        self.root.join("theme.toml")
    }
    pub fn user_css(&self) -> PathBuf {
        self.root.join("user.css")
    }
    pub fn bookmarks(&self) -> PathBuf {
        self.root.join("bookmarks.json")
    }
    pub fn history(&self) -> PathBuf {
        self.root.join("history.json")
    }
    pub fn session(&self) -> PathBuf {
        self.root.join("session.json")
    }
    pub fn zoom(&self) -> PathBuf {
        self.root.join("zoom.json")
    }
    pub fn blocklist(&self) -> PathBuf {
        self.root.join("blocklist.txt")
    }
    pub fn autofill(&self) -> PathBuf {
        self.root.join("autofill.json")
    }
    pub fn autofill_key(&self) -> PathBuf {
        self.root.join("autofill.key")
    }
    /// Where the current MCP endpoint URL (including its per-run token) is written.
    pub fn mcp_url(&self) -> PathBuf {
        self.root.join("mcp-url.txt")
    }
    /// Where the active Chromium CDP port is written for local tools.
    pub fn cdp_port(&self) -> PathBuf {
        self.root.join("cdp-port.txt")
    }
    /// Marks a run as open; see `crash`.
    pub fn running(&self) -> PathBuf {
        self.root.join("running.json")
    }
    pub fn log(&self) -> PathBuf {
        self.root.join("tachyon.log")
    }
    pub fn extensions_dir(&self) -> PathBuf {
        self.root.join("extensions")
    }
    /// Made only when a plugin is put there or its folder is opened.
    pub fn plugins_dir(&self) -> PathBuf {
        self.root.join("plugins")
    }
    /// CEF user data / root cache folder (cookies, cache, saved passwords, DevToolsActivePort).
    pub fn webview_data(&self) -> PathBuf {
        self.root.join("cef")
    }
}

/// `%LOCALAPPDATA%\Tachyon`, where an installed Tachyon keeps its data.
#[cfg(windows)]
pub fn installed_data_root() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(|local| PathBuf::from(local).join("Tachyon"))
}

fn data_root() -> PathBuf {
    if let Some(dir) = std::env::var_os("TACHYON_DATA").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    if let Some(exe_dir) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf))
    {
        let data = exe_dir.join("data");
        if exe_dir.join("portable.txt").exists() || data.is_dir() {
            return data;
        }
    }
    #[cfg(windows)]
    if let Some(installed) = installed_data_root() {
        return installed;
    }
    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        return PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join("Tachyon");
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        if let Some(xdg) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(xdg).join("tachyon");
        }
        if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
            return PathBuf::from(home)
                .join(".local")
                .join("share")
                .join("tachyon");
        }
    }
    PathBuf::from("TachyonData")
}

/// Writes `contents` to `path` via a temp file + rename so a crash never leaves a half-written file.
pub fn write_atomic(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    #[cfg(unix)]
    {
        use std::{io::Write, os::unix::fs::OpenOptionsExt};
        let mut file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)?;
        file.write_all(contents)?;
    }
    #[cfg(windows)]
    std::fs::write(&tmp, contents)?;
    std::fs::rename(&tmp, path)
}
