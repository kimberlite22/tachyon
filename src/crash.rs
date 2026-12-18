//! How the last run ended when it did not close: Windows recorded a crash or a hang, or Tachyon
//! restarted itself after a display error. A small file marks a run as open while it runs; the
//! crash records Windows already keeps on this PC say why one was left behind. Nothing here is
//! sent anywhere, and a run that closed normally costs one tiny file write and delete.
// Elsewhere only the display error restart is known, so the Windows record reading is unused.
#![cfg_attr(not(windows), allow(dead_code))]

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::logging::log;

/// The mark of an open run: written as it starts, removed when it closes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Running {
    pub pid: u32,
    /// Unix seconds.
    pub started: u64,
    /// The local time it started, as the log writes it.
    #[serde(default)]
    pub started_local: String,
    #[serde(default)]
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// Why Tachyon ended this run itself, when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<Reason>,
}

/// A run Tachyon ended itself and started again.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    DisplayError,
}

/// Marks this run as open and hands back the last run's mark when that run never closed.
pub fn begin(path: &Path) -> Option<Running> {
    let last = std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let this = Running {
        pid: std::process::id(),
        started: crate::storage::now_secs(),
        started_local: crate::logging::timestamp(),
        version: crate::update::VERSION.into(),
        commit: crate::update::COMMIT.map(Into::into),
        reason: None,
    };
    write(path, &this);
    last
}

/// This run closed normally.
pub fn end(path: &Path) {
    let _ = std::fs::remove_file(path);
}

/// Tachyon ends this run itself for `reason` and starts again; the next start says so.
pub fn end_because(path: &Path, reason: Reason) {
    let mut this: Running = std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    this.reason = Some(reason);
    write(path, &this);
}

fn write(path: &Path, run: &Running) {
    let written = serde_json::to_vec(run)
        .map_err(std::io::Error::other)
        .and_then(|bytes| crate::paths::write_atomic(path, &bytes));
    if let Err(e) = written {
        log!("cannot mark the run as open: {e}");
    }
}

/// A local date and time.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Local {
    pub year: u16,
    pub month: u16,
    pub day: u16,
    pub hour: u16,
    pub minute: u16,
    pub second: u16,
}

impl Local {
    fn stamp(&self) -> String {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }
}

/// What Windows wrote down about the run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Record {
    /// When Windows recorded it, in local time.
    pub at: Option<Local>,
    pub module: String,
    pub module_version: String,
    pub exception: String,
    pub offset: String,
    pub report: String,
    /// The full dump Windows saved, when it is set up to save one.
    pub dump: Option<PathBuf>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Ending {
    /// Tachyon restarted itself after its display failed.
    DisplayError,
    /// Windows recorded that the run crashed.
    Crashed(Record),
    /// Windows closed the run after it stopped responding.
    Hung(Record),
}

/// The last run, which did not close, and how it ended.
#[derive(Clone, Debug, PartialEq)]
pub struct LastRun {
    pub run: Running,
    pub ending: Ending,
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// "0000000000442c70" as "0x442c70".
fn hex(digits: &str) -> String {
    match digits.trim_start_matches('0') {
        "" => "0x0".into(),
        short => format!("0x{short}"),
    }
}

/// "at 01:48" today, otherwise "on Dec 16 at 23:17".
fn when(at: &Local, today: &Local) -> String {
    let time = format!("at {:02}:{:02}", at.hour, at.minute);
    if (at.year, at.month, at.day) == (today.year, today.month, today.day) {
        return time;
    }
    let month = MONTHS
        .get(usize::from(at.month.max(1)) - 1)
        .copied()
        .unwrap_or("");
    format!("on {month} {} {time}", at.day)
}

impl LastRun {
    /// The banner line. `tabs_back` when the session came back with it.
    pub fn notice(&self, today: &Local, tabs_back: bool) -> String {
        let at = |record: &Record| {
            record
                .at
                .map(|at| format!(" {}", when(&at, today)))
                .unwrap_or_default()
        };
        let mut text = match &self.ending {
            Ending::DisplayError => "Tachyon restarted after a display error.".to_string(),
            Ending::Crashed(record) => format!("Tachyon crashed{}.", at(record)),
            Ending::Hung(record) => {
                format!("Tachyon stopped responding{} and was closed.", at(record))
            }
        };
        if tabs_back {
            text.push_str(" Your tabs are back.");
        }
        text
    }

    /// What "Copy details" copies: enough for an agent to find the cause on this PC.
    pub fn details(&self, log: &Path) -> String {
        let run = &self.run;
        let build = match &run.commit {
            Some(commit) => format!("Tachyon {} (commit {commit})", run.version),
            None => format!("Tachyon {}", run.version),
        };
        let mut lines = Vec::new();
        let record = match &self.ending {
            Ending::DisplayError => {
                lines.push(format!(
                    "{build} restarted itself after its display stopped (wgpu surface error)."
                ));
                None
            }
            Ending::Crashed(record) => {
                lines.push(format!(
                    "{build} crashed{}.",
                    record
                        .at
                        .map(|at| format!(" at {}", at.stamp()))
                        .unwrap_or_default()
                ));
                lines.push(format!(
                    "Exception {} in {} {} at offset {}.",
                    record.exception,
                    record.module,
                    record.module_version,
                    hex(&record.offset)
                ));
                Some(record)
            }
            Ending::Hung(record) => {
                lines.push(format!(
                    "{build} stopped responding and Windows closed it{}.",
                    record
                        .at
                        .map(|at| format!(" at {}", at.stamp()))
                        .unwrap_or_default()
                ));
                Some(record)
            }
        };
        lines.push(format!(
            "Process {}, started {}.",
            run.pid,
            if run.started_local.is_empty() {
                format!("at Unix time {}", run.started)
            } else {
                run.started_local.clone()
            }
        ));
        if let Some(record) = record {
            if let Some(dump) = &record.dump {
                lines.push(format!("Crash dump: {}", dump.display()));
            }
            if !record.report.is_empty() {
                lines.push(format!("Windows report: {}", record.report));
            }
        }
        lines.push(format!("Log: {}", log.display()));
        lines.join("\n")
    }

    /// For agents, in browser_status.
    pub fn status(&self) -> Value {
        let mut status = json!({
            "pid": self.run.pid,
            "version": self.run.version,
            "commit": self.run.commit,
            "started": self.run.started_local,
        });
        let record = match &self.ending {
            Ending::DisplayError => {
                status["ended"] = json!("display_error");
                return status;
            }
            Ending::Crashed(record) => {
                status["ended"] = json!("crash");
                status["exception"] = json!(record.exception);
                status["module"] = json!(record.module);
                status["module_version"] = json!(record.module_version);
                status["offset"] = json!(hex(&record.offset));
                record
            }
            Ending::Hung(record) => {
                status["ended"] = json!("hang");
                record
            }
        };
        status["at"] = json!(record.at.map(|at| at.stamp()));
        status["dump"] = json!(record.dump.as_ref().map(|d| d.display().to_string()));
        status["windows_report"] = json!(record.report);
        status
    }

    /// One line for tachyon.log.
    pub fn log_line(&self) -> String {
        self.details(Path::new(""))
            .lines()
            .filter(|line| *line != "Log: ")
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// How the run in `mark` ended, from its own mark and Windows' records. None when neither says,
/// such as when the PC restarted or something outside Tachyon ended it.
pub fn last_run(mark: Running) -> Option<LastRun> {
    let ending = match mark.reason {
        Some(Reason::DisplayError) => Ending::DisplayError,
        None => windows_record(&mark)?,
    };
    Some(LastRun { run: mark, ending })
}

/// The value of `<Data Name='name'>` in an event's XML.
fn field(xml: &str, name: &str) -> Option<String> {
    let open = format!("<Data Name='{name}'>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find("</Data>")? + start;
    Some(
        xml[start..end]
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"")
            .replace("&apos;", "'")
            .replace("&amp;", "&"),
    )
}

/// "2026-12-18T00:48:07.1234567Z" as UTC date and time parts.
fn utc_of(xml: &str) -> Option<Local> {
    let key = "SystemTime='";
    let start = xml.find(key)? + key.len();
    let s = xml.get(start..start + 19)?;
    let num = |range: std::ops::Range<usize>| s.get(range)?.parse::<u16>().ok();
    Some(Local {
        year: num(0..4)?,
        month: num(5..7)?,
        day: num(8..10)?,
        hour: num(11..13)?,
        minute: num(14..16)?,
        second: num(17..19)?,
    })
}

/// The Windows event for `pid`, when `xml` is one: a crash (1000) or a hang (1002) of
/// tachyon.exe. `local` turns its UTC time into local time.
fn parse_event(xml: &str, pid: u32, local: impl Fn(Local) -> Option<Local>) -> Option<Ending> {
    let app = field(xml, "AppName")?;
    if !app.eq_ignore_ascii_case("tachyon.exe") {
        return None;
    }
    let id = field(xml, "ProcessId")?;
    let id = id.trim();
    let id = match id.strip_prefix("0x") {
        Some(hex) => u32::from_str_radix(hex, 16).ok()?,
        None => id.parse().ok()?,
    };
    if id != pid {
        return None;
    }
    let mut record = Record {
        at: utc_of(xml).and_then(local),
        ..Record::default()
    };
    if xml.contains("<EventID>1002</EventID>") {
        record.report = field(xml, "ReportId").unwrap_or_default();
        return Some(Ending::Hung(record));
    }
    if !xml.contains("<EventID>1000</EventID>") {
        return None;
    }
    record.module = field(xml, "ModuleName").unwrap_or_default();
    record.module_version = field(xml, "ModuleVersion").unwrap_or_default();
    record.exception = field(xml, "ExceptionCode").unwrap_or_default();
    record.offset = field(xml, "FaultingOffset").unwrap_or_default();
    record.report = field(xml, "IntegratorReportId").unwrap_or_default();
    Some(Ending::Crashed(record))
}

/// Today's local date and time.
pub fn now_local() -> Local {
    #[cfg(windows)]
    {
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        Local {
            year: t.wYear,
            month: t.wMonth,
            day: t.wDay,
            hour: t.wHour,
            minute: t.wMinute,
            second: t.wSecond,
        }
    }
    #[cfg(not(windows))]
    Local::default()
}

#[cfg(not(windows))]
fn windows_record(_mark: &Running) -> Option<Ending> {
    None
}

/// Reads the Application log for the run's crash or hang. wevtapi.dll is loaded only here, so
/// a run that closed normally, and every Chromium child process, never loads it.
#[cfg(windows)]
fn windows_record(mark: &Running) -> Option<Ending> {
    use windows::Win32::Foundation::SYSTEMTIME;
    use windows::Win32::System::Time::SystemTimeToTzSpecificLocalTime;

    let local = |utc: Local| -> Option<Local> {
        let utc = SYSTEMTIME {
            wYear: utc.year,
            wMonth: utc.month,
            wDay: utc.day,
            wHour: utc.hour,
            wMinute: utc.minute,
            wSecond: utc.second,
            ..SYSTEMTIME::default()
        };
        let mut t = SYSTEMTIME::default();
        unsafe { SystemTimeToTzSpecificLocalTime(None, &utc, &mut t) }.ok()?;
        Some(Local {
            year: t.wYear,
            month: t.wMonth,
            day: t.wDay,
            hour: t.wHour,
            minute: t.wMinute,
            second: t.wSecond,
        })
    };

    // Everything Windows recorded since the run started, newest first, with a minute to spare.
    let since_ms = crate::storage::now_secs()
        .saturating_sub(mark.started)
        .saturating_add(60)
        .saturating_mul(1000);
    let query = format!(
        "*[System[Provider[@Name='Application Error' or @Name='Application Hang'] and \
         (EventID=1000 or EventID=1002) and TimeCreated[timediff(@SystemTime) <= {since_ms}]]]"
    );
    find_in_log(&query, &mut |xml| parse_event(xml, mark.pid, local))
        .map(|ending| with_dump(ending, mark.pid))
}

/// Hands each record of the Application log that `query` selects, newest first, to `visit`
/// until it finds what it looks for.
#[cfg(windows)]
fn find_in_log(query: &str, visit: &mut dyn FnMut(&str) -> Option<Ending>) -> Option<Ending> {
    use windows::core::w;
    use windows::Win32::Foundation::FreeLibrary;
    use windows::Win32::System::LibraryLoader::LoadLibraryW;

    let query: Vec<u16> = query.encode_utf16().chain([0]).collect();
    unsafe {
        let lib = LoadLibraryW(w!("wevtapi.dll")).ok()?;
        let found = read_records(lib, &query, visit);
        let _ = FreeLibrary(lib);
        found
    }
}

#[cfg(windows)]
unsafe fn read_records(
    lib: windows::Win32::Foundation::HMODULE,
    query: &[u16],
    visit: &mut dyn FnMut(&str) -> Option<Ending>,
) -> Option<Ending> {
    use windows::core::{w, PCSTR, PCWSTR};
    use windows::Win32::System::LibraryLoader::GetProcAddress;

    type Query = unsafe extern "system" fn(isize, PCWSTR, PCWSTR, u32) -> isize;
    type Next = unsafe extern "system" fn(isize, u32, *mut isize, u32, u32, *mut u32) -> i32;
    type Render = unsafe extern "system" fn(
        isize,
        isize,
        u32,
        u32,
        *mut core::ffi::c_void,
        *mut u32,
        *mut u32,
    ) -> i32;
    type Close = unsafe extern "system" fn(isize) -> i32;
    const CHANNEL_PATH: u32 = 0x1;
    const REVERSE: u32 = 0x200;
    const RENDER_XML: u32 = 1;
    const WAIT_MS: u32 = 5000;

    unsafe {
        let symbol = |name: &[u8]| GetProcAddress(lib, PCSTR(name.as_ptr()));
        let query_fn: Query = std::mem::transmute(symbol(b"EvtQuery\0")?);
        let next: Next = std::mem::transmute(symbol(b"EvtNext\0")?);
        let render: Render = std::mem::transmute(symbol(b"EvtRender\0")?);
        let close: Close = std::mem::transmute(symbol(b"EvtClose\0")?);

        let results = query_fn(
            0,
            w!("Application"),
            PCWSTR(query.as_ptr()),
            CHANNEL_PATH | REVERSE,
        );
        if results == 0 {
            log!("cannot read the Windows crash records");
            return None;
        }
        let mut found = None;
        let mut buffer: Vec<u16> = Vec::new();
        let mut events = [0isize; 16];
        'batches: loop {
            let mut count = 0u32;
            if next(results, 16, events.as_mut_ptr(), WAIT_MS, 0, &mut count) == 0 {
                break;
            }
            let batch = &events[..(count as usize).min(events.len())];
            for (i, &event) in batch.iter().enumerate() {
                let mut used = 0u32;
                let mut props = 0u32;
                // The first call only asks for the size.
                render(
                    0,
                    event,
                    RENDER_XML,
                    0,
                    std::ptr::null_mut(),
                    &mut used,
                    &mut props,
                );
                if used > 0 {
                    buffer.resize((used as usize).div_ceil(2), 0);
                    let bytes = (buffer.len() * 2) as u32;
                    let ptr = buffer.as_mut_ptr().cast();
                    if render(0, event, RENDER_XML, bytes, ptr, &mut used, &mut props) != 0 {
                        let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
                        let xml = String::from_utf16_lossy(&buffer[..len]);
                        found = visit(&xml);
                    }
                }
                if found.is_some() {
                    for &rest in &batch[i..] {
                        close(rest);
                    }
                    break 'batches;
                }
                close(event);
            }
        }
        close(results);
        found
    }
}

/// Adds the full dump Windows saved for `pid`, when its local dumps are on with the usual folder.
#[cfg(windows)]
fn with_dump(ending: Ending, pid: u32) -> Ending {
    let dump = std::env::var_os("LOCALAPPDATA")
        .map(|dir| {
            PathBuf::from(dir)
                .join("CrashDumps")
                .join(format!("tachyon.exe.{pid}.dmp"))
        })
        .filter(|path| path.is_file());
    match ending {
        Ending::Crashed(record) => Ending::Crashed(Record { dump, ..record }),
        Ending::Hung(record) => Ending::Hung(Record { dump, ..record }),
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CRASH: &str = "<Event xmlns='http://schemas.microsoft.com/win/2004/08/events/event'><System>\
        <Provider Name='Application Error' Guid='{a0e9b465-b939-57d7-b27d-95d8e925ff57}'/>\
        <EventID>1000</EventID><TimeCreated SystemTime='2026-12-18T00:48:07.1234567Z'/></System>\
        <EventData><Data Name='AppName'>tachyon.exe</Data><Data Name='AppVersion'>0.1.0.0</Data>\
        <Data Name='ModuleName'>libcef.dll</Data><Data Name='ModuleVersion'>158.0.7.0</Data>\
        <Data Name='ExceptionCode'>c0000005</Data><Data Name='FaultingOffset'>0000000000442c70</Data>\
        <Data Name='ProcessId'>0x8a34</Data><Data Name='AppPath'>C:\\A&amp;B\\tachyon.exe</Data>\
        <Data Name='IntegratorReportId'>a02fb59f-004f-4661-b40d-8ad5741067ac</Data></EventData></Event>";

    const HANG: &str = "<Event><System><Provider Name='Application Hang'/><EventID>1002</EventID>\
        <TimeCreated SystemTime='2026-12-16T22:17:00.5Z'/></System><EventData>\
        <Data Name='AppName'>tachyon.exe</Data><Data Name='ProcessId'>0x1a4</Data>\
        <Data Name='ReportId'>222dd336-f293-4f86-8c19-a10d60579348</Data></EventData></Event>";

    fn same(t: Local) -> Option<Local> {
        Some(t)
    }

    fn at(day: u16, hour: u16, minute: u16) -> Local {
        Local {
            year: 2026,
            month: 12,
            day,
            hour,
            minute,
            second: 7,
        }
    }

    fn run() -> Running {
        Running {
            pid: 0x8a34,
            started: 1_797_000_000,
            started_local: "2026-12-18 01:20:11.123".into(),
            version: "0.1.0.299".into(),
            commit: Some("acbafa7".into()),
            reason: None,
        }
    }

    #[test]
    fn a_crash_of_the_run_is_read_from_its_windows_record() {
        let Some(Ending::Crashed(record)) = parse_event(CRASH, 0x8a34, same) else {
            panic!("the crash is found");
        };
        assert_eq!(record.at, Some(at(18, 0, 48)));
        assert_eq!(record.module, "libcef.dll");
        assert_eq!(record.module_version, "158.0.7.0");
        assert_eq!(record.exception, "c0000005");
        assert_eq!(record.offset, "0000000000442c70");
        assert_eq!(record.report, "a02fb59f-004f-4661-b40d-8ad5741067ac");
        assert_eq!(
            field(CRASH, "AppPath").as_deref(),
            Some("C:\\A&B\\tachyon.exe")
        );
    }

    #[test]
    fn records_of_other_processes_are_not_the_run() {
        // A Chromium child process is tachyon.exe too, under another ID.
        assert_eq!(parse_event(CRASH, 0x8a35, same), None);
        let other = CRASH.replace(">tachyon.exe<", ">other.exe<");
        assert_eq!(parse_event(&other, 0x8a34, same), None);
        let Some(Ending::Hung(record)) = parse_event(HANG, 0x1a4, same) else {
            panic!("the hang is found");
        };
        assert_eq!(record.report, "222dd336-f293-4f86-8c19-a10d60579348");
        assert_eq!(
            record.at,
            Some(Local {
                second: 0,
                ..at(16, 22, 17)
            })
        );
    }

    #[test]
    fn the_notice_says_what_happened_and_when() {
        let today = at(18, 9, 0);
        let crash = |day, hour, minute| LastRun {
            run: run(),
            ending: Ending::Crashed(Record {
                at: Some(at(day, hour, minute)),
                ..Record::default()
            }),
        };
        assert_eq!(
            crash(18, 1, 48).notice(&today, true),
            "Tachyon crashed at 01:48. Your tabs are back."
        );
        assert_eq!(
            crash(16, 23, 17).notice(&today, false),
            "Tachyon crashed on Dec 16 at 23:17."
        );
        let hang = LastRun {
            run: run(),
            ending: Ending::Hung(Record {
                at: Some(at(18, 8, 5)),
                ..Record::default()
            }),
        };
        assert_eq!(
            hang.notice(&today, true),
            "Tachyon stopped responding at 08:05 and was closed. Your tabs are back."
        );
        let display = LastRun {
            run: run(),
            ending: Ending::DisplayError,
        };
        assert_eq!(
            display.notice(&today, true),
            "Tachyon restarted after a display error. Your tabs are back."
        );
    }

    #[test]
    fn details_hold_what_an_agent_needs_to_find_the_cause() {
        let Some(ending) = parse_event(CRASH, 0x8a34, same) else {
            panic!("the crash is found");
        };
        let mut last = LastRun { run: run(), ending };
        if let Ending::Crashed(record) = &mut last.ending {
            record.dump = Some(PathBuf::from("C:\\Dumps\\tachyon.exe.35380.dmp"));
        }
        let details = last.details(Path::new("C:\\Tachyon\\tachyon.log"));
        assert_eq!(
            details,
            "Tachyon 0.1.0.299 (commit acbafa7) crashed at 2026-12-18 00:48:07.\n\
             Exception c0000005 in libcef.dll 158.0.7.0 at offset 0x442c70.\n\
             Process 35380, started 2026-12-18 01:20:11.123.\n\
             Crash dump: C:\\Dumps\\tachyon.exe.35380.dmp\n\
             Windows report: a02fb59f-004f-4661-b40d-8ad5741067ac\n\
             Log: C:\\Tachyon\\tachyon.log"
        );
        assert!(!last.log_line().contains("Log:"));
        assert_eq!(hex("0000000000000000"), "0x0");
        let status = last.status();
        assert_eq!(status["ended"], "crash");
        assert_eq!(status["offset"], "0x442c70");
        assert_eq!(status["dump"], "C:\\Dumps\\tachyon.exe.35380.dmp");
    }

    #[cfg(windows)]
    #[test]
    fn the_windows_application_log_is_read() {
        let mut newest = String::new();
        let found = find_in_log("*", &mut |xml| {
            newest = xml.to_owned();
            Some(Ending::DisplayError)
        });
        assert_eq!(found, Some(Ending::DisplayError), "the log has a record");
        assert!(newest.starts_with("<Event xmlns="), "{newest}");
        assert!(
            newest.contains("<Channel>Application</Channel>"),
            "{newest}"
        );
        // No run has process ID 0, so nothing in the last hour is one of its records.
        let mark = Running {
            pid: 0,
            started: crate::storage::now_secs() - 3600,
            ..run()
        };
        assert_eq!(windows_record(&mark), None);
    }

    #[test]
    fn the_mark_says_whether_the_last_run_closed() {
        let dir = std::env::temp_dir().join(format!("tachyon-crash-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("running.json");
        assert_eq!(begin(&path), None, "a first run finds no mark");
        let left = begin(&path).expect("a run that never closed leaves its mark");
        assert_eq!(left.pid, std::process::id());
        assert_eq!(left.reason, None);
        end_because(&path, Reason::DisplayError);
        let restarted = begin(&path).expect("the restart finds the reason");
        assert_eq!(restarted.reason, Some(Reason::DisplayError));
        assert_eq!(
            last_run(restarted).map(|last| last.ending),
            Some(Ending::DisplayError)
        );
        end(&path);
        assert_eq!(begin(&path), None, "a run that closed leaves no mark");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
