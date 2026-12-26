//! Tiny file logger. The release build has no console, so errors and panics go to
//! `tachyon.log` in the data directory.
//!
//! Every line carries the source file and line that wrote it. `log!` always writes; `debug!` and
//! `trace!` only when the user raised the level in Settings, and skip formatting otherwise.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Mutex;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Info = 0,
    /// What the user did and what pages did: actions, navigations, page errors, blocked requests.
    Debug = 1,
    /// Everything else that moves: every event, memory each tick, window messages, layout.
    Trace = 2,
}

impl Level {
    pub fn from_name(name: &str) -> Level {
        match name {
            "debug" => Level::Debug,
            "trace" => Level::Trace,
            _ => Level::Info,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Level::Info => "info",
            Level::Debug => "debug",
            Level::Trace => "trace",
        }
    }

    fn tag(self) -> &'static str {
        match self {
            Level::Info => "INFO ",
            Level::Debug => "DEBUG",
            Level::Trace => "TRACE",
        }
    }
}

struct Log {
    file: File,
    path: PathBuf,
    len: u64,
    /// The size at which it moves aside next.
    limit: u64,
}

static LOG: Mutex<Option<Log>> = Mutex::new(None);
static LEVEL: AtomicU8 = AtomicU8::new(Level::Info as u8);

/// A full log moves aside instead of being emptied: the run a user is reporting is usually the one
/// before it filled up. Checked while running too, since trace can fill it within one session.
pub(crate) const MAX_LOG_BYTES: u64 = 4 * 1024 * 1024;
/// When the old copy cannot be replaced (open in an editor), the log keeps growing and tries
/// again after this much more, rather than lose what it holds.
pub(crate) const RETRY_BYTES: u64 = 1024 * 1024;

fn append(path: &Path) -> std::io::Result<File> {
    OpenOptions::new().create(true).append(true).open(path)
}

/// The browser already has an append handle when its log fills. Plugins also rotate
/// at startup, when the log may not exist yet.
pub(crate) fn rotate(
    path: &Path,
    old: &Path,
    current: Option<File>,
) -> std::io::Result<(File, u64, u64)> {
    let error = match std::fs::rename(path, old) {
        Ok(()) => return Ok((append(path)?, 0, MAX_LOG_BYTES)),
        Err(e) if current.is_none() && e.kind() == std::io::ErrorKind::NotFound => {
            return Ok((append(path)?, 0, MAX_LOG_BYTES));
        }
        Err(e) => e,
    };
    let retry_mb = RETRY_BYTES >> 20;
    let plugin = current.is_none();
    let (mut file, note) = match current {
        Some(file) => (
            file,
            format!(
                "[{}] INFO  logging.rs could not move the full log to {} ({error}), so it keeps \
             growing and tries again after {retry_mb} MB more\n",
                timestamp(),
                old.display()
            ),
        ),
        None => (
            append(path)?,
            format!(
                "\n[Tachyon could not move this log to {} ({error}), so it keeps growing and \
             tries again after {retry_mb} MB more]\n",
                old.file_name().unwrap_or_default().to_string_lossy()
            ),
        ),
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let written = if file.write_all(note.as_bytes()).is_ok() {
        note.len() as u64
    } else {
        0
    };
    let limit = if plugin { len + written } else { len } + RETRY_BYTES;
    Ok((file, len + written, limit))
}

fn open(path: &Path) -> Option<Log> {
    let file = append(path).ok()?;
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let (file, len, limit) = if len > MAX_LOG_BYTES {
        rotate(path, &path.with_extension("old.log"), Some(file)).ok()?
    } else {
        (file, len, MAX_LOG_BYTES)
    };
    Some(Log {
        file,
        path: path.to_path_buf(),
        len,
        limit,
    })
}

pub fn init(path: &Path) {
    *LOG.lock().unwrap_or_else(|e| e.into_inner()) = open(path);
    std::panic::set_hook(Box::new(|info| {
        let (file, line) = info.location().map_or(("?", 0), |l| (l.file(), l.line()));
        write_line(Level::Info, file, line, &format!("PANIC: {info}"));
    }));
}

pub fn set_level(level: Level) {
    LEVEL.store(level as u8, Ordering::Relaxed);
}

pub fn enabled(level: Level) -> bool {
    level as u8 <= LEVEL.load(Ordering::Relaxed)
}

/// Local wall-clock time to the millisecond, so a line can be matched with what the user saw.
#[cfg(windows)]
pub fn timestamp() -> String {
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond, t.wMilliseconds
    )
}

#[cfg(not(windows))]
pub fn timestamp() -> String {
    let now = crate::storage::unix_time();
    format!("{}.{:03}", now.as_secs(), now.subsec_millis())
}

pub fn write_line(level: Level, file: &str, line: u32, msg: &str) {
    let file = file
        .strip_prefix("src/")
        .or_else(|| file.strip_prefix("src\\"))
        .unwrap_or(file);
    let text = format!("[{}] {} {file}:{line} {msg}\n", timestamp(), level.tag());
    if cfg!(debug_assertions) {
        eprint!("{text}");
    }
    let mut guard = LOG.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(log) = guard.as_mut() {
        let _ = log.file.write_all(text.as_bytes());
        log.len += text.len() as u64;
        if log.len > log.limit {
            let path = log.path.clone();
            *guard = open(&path);
        }
    }
}

macro_rules! log {
    ($($arg:tt)*) => {
        $crate::logging::write_line($crate::logging::Level::Info, file!(), line!(), &format!($($arg)*))
    };
}
macro_rules! debug {
    ($($arg:tt)*) => {
        if $crate::logging::enabled($crate::logging::Level::Debug) {
            $crate::logging::write_line($crate::logging::Level::Debug, file!(), line!(), &format!($($arg)*))
        }
    };
}
macro_rules! trace {
    ($($arg:tt)*) => {
        if $crate::logging::enabled($crate::logging::Level::Trace) {
            $crate::logging::write_line($crate::logging::Level::Trace, file!(), line!(), &format!($($arg)*))
        }
    };
}
pub(crate) use {debug, log, trace};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_full_log_rolls_over_to_old_log() {
        let dir = crate::storage::TestDir::new();
        let path = dir.join("tachyon.log");
        std::fs::write(&path, vec![b'x'; MAX_LOG_BYTES as usize + 1]).unwrap();
        let log = open(&path).unwrap();
        assert_eq!(log.len, 0, "the new log starts empty");
        assert_eq!(
            std::fs::metadata(dir.join("tachyon.old.log"))
                .unwrap()
                .len(),
            MAX_LOG_BYTES + 1
        );
    }

    #[test]
    fn a_full_log_that_cannot_move_is_kept() {
        let dir = crate::storage::TestDir::new();
        let path = dir.join("tachyon.log");
        std::fs::write(&path, vec![b'x'; MAX_LOG_BYTES as usize + 1]).unwrap();
        // A folder where the old copy goes: no file can replace it.
        std::fs::create_dir(dir.join("tachyon.old.log")).unwrap();
        let log = open(&path).unwrap();
        let kept = std::fs::read(&path).unwrap();
        assert!(kept.starts_with(&vec![b'x'; MAX_LOG_BYTES as usize + 1]));
        assert!(String::from_utf8_lossy(&kept).contains("could not move the full log"));
        assert_eq!(log.len, kept.len() as u64);
        assert_eq!(log.limit, MAX_LOG_BYTES + 1 + RETRY_BYTES);
    }
}
