//! On-demand only. Chromium launches a renderer with its RenderProcessHost ID
//! in decimal. CEF's frame identifier carries the same ID in hexadecimal.
use super::{cpu_share, imp, CpuTime};
use std::collections::HashMap;
use std::time::Instant;

pub struct RendererSample {
    pub taken: Instant,
    at: u64,
    clients: HashMap<u32, Option<CpuTime>>,
}

impl RendererSample {
    pub fn take() -> Self {
        let mut sample = Self {
            taken: Instant::now(),
            at: imp::sample_time(),
            clients: HashMap::new(),
        };
        visit_renderers(|client, cpu| sample.insert(client, cpu));
        sample
    }

    fn insert(&mut self, client: u32, cpu: CpuTime) {
        // During replacement or on an ambiguous match, don't pick either PID.
        self.clients
            .entry(client)
            .and_modify(|p| *p = None)
            .or_insert(Some(cpu));
    }

    pub fn process(&self, client: u32) -> Option<CpuTime> {
        self.clients.get(&client).copied().flatten()
    }

    pub fn percent(&self, before: &Self, client: u32, cpus: u32) -> Option<f64> {
        let old = before.process(client)?;
        let new = self.process(client)?;
        if (old.pid, old.started) != (new.pid, new.started) || before.at == 0 {
            return None;
        }
        let wall = self.at.checked_sub(before.at).filter(|&n| n > 0)?;
        Some(cpu_share(new.used.checked_sub(old.used)?, wall, cpus))
    }
}

fn renderer_id(args: impl IntoIterator<Item = impl AsRef<str>>) -> Option<u32> {
    let mut renderer = false;
    let mut id = None;
    for arg in args {
        let arg = arg.as_ref();
        if arg == "--" {
            break;
        }
        if let Some(kind) = arg.strip_prefix("--type=") {
            if renderer || kind != "renderer" {
                return None;
            }
            renderer = true;
        }
        if let Some(value) = arg.strip_prefix("--renderer-client-id=") {
            if id.is_some() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            id = Some(value.parse::<u32>().ok()?);
        }
    }
    id.filter(|&n| renderer && n > 0)
}

#[cfg(windows)]
fn visit_renderers(mut visit: impl FnMut(u32, CpuTime)) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    // CEF launches Windows renderers directly. Never query unrelated processes.
    let root = std::process::id();
    let Some(parent) = imp::cpu_time(root, unsafe { GetCurrentProcess() }) else {
        return;
    };
    for (pid, ppid) in imp::process_pairs() {
        if ppid != root {
            continue;
        }
        unsafe {
            let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                continue;
            };
            if let Some(cpu) = imp::cpu_time(pid, handle).filter(|p| p.started >= parent.started) {
                if let Some(client) = windows_client(handle) {
                    visit(client, cpu);
                }
            }
            let _ = CloseHandle(handle);
        }
    }
}

#[cfg(windows)]
fn windows_client(handle: windows::Win32::Foundation::HANDLE) -> Option<u32> {
    use windows::core::PCWSTR;
    use windows::Wdk::System::Threading::{
        NtQueryInformationProcess, ProcessCommandLineInformation,
    };
    use windows::Win32::Foundation::{LocalFree, HLOCAL, UNICODE_STRING};
    use windows::Win32::UI::Shell::CommandLineToArgvW;

    // The returned UNICODE_STRING and its text share one allocation. Check the
    // extent and terminator before handing it to the Windows argument parser.
    unsafe {
        let mut bytes = 0;
        let _ = NtQueryInformationProcess(
            handle,
            ProcessCommandLineInformation,
            std::ptr::null_mut(),
            0,
            &mut bytes,
        );
        if !(size_of::<UNICODE_STRING>()..=65536 + size_of::<UNICODE_STRING>())
            .contains(&(bytes as usize))
        {
            return None;
        }
        let mut buf = vec![0usize; (bytes as usize).div_ceil(size_of::<usize>()) + 1];
        let base = buf.as_mut_ptr();
        if NtQueryInformationProcess(
            handle,
            ProcessCommandLineInformation,
            base.cast(),
            bytes,
            std::ptr::null_mut(),
        )
        .is_err()
        {
            return None;
        }
        let line = &*base.cast::<UNICODE_STRING>();
        let text = line.Buffer.0;
        if text != base.cast::<UNICODE_STRING>().add(1).cast()
            || line.Length == 0
            || !line.Length.is_multiple_of(2)
            || size_of::<UNICODE_STRING>() + usize::from(line.Length) > bytes as usize
            || *text.add(usize::from(line.Length) / 2) != 0
        {
            return None;
        }
        let mut count = 0;
        let argv = CommandLineToArgvW(PCWSTR(text), &mut count);
        if argv.is_null() {
            return None;
        }
        let args = std::slice::from_raw_parts(argv, count as usize);
        let id = renderer_id(
            args.iter()
                .skip(1)
                .map(|s| String::from_utf16_lossy(s.as_wide())),
        );
        let _ = LocalFree(Some(HLOCAL(argv.cast())));
        id
    }
}

#[cfg(unix)]
fn visit_renderers(mut visit: impl FnMut(u32, CpuTime)) {
    let root = std::process::id();
    for pid in imp::process_tree(root)
        .into_iter()
        .filter(|&pid| pid != root)
    {
        let Some(cpu) = imp::cpu_time(pid) else {
            continue;
        };
        if let Some(client) = unix_client(pid) {
            if imp::cpu_time(pid).is_some_and(|p| p.started == cpu.started) {
                visit(client, cpu);
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn unix_client(pid: u32) -> Option<u32> {
    let bytes = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    renderer_id(std::str::from_utf8(&bytes).ok()?.split('\0').skip(1))
}

#[cfg(target_os = "macos")]
fn unix_client(pid: u32) -> Option<u32> {
    // KERN_PROCARGS2 starts with argc and a padded executable path. Stop
    // exactly at argc so environment entries can never count as switches.
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid as i32];
    let mut bytes = vec![0u8; 256 * 1024];
    let mut len = bytes.len();
    if unsafe {
        libc::sysctl(
            mib.as_mut_ptr(),
            3,
            bytes.as_mut_ptr().cast(),
            &mut len,
            std::ptr::null_mut(),
            0,
        )
    } != 0
    {
        return None;
    }
    let (argc, data) = bytes.get(..len)?.split_at_checked(4)?;
    let argc = u32::from_ne_bytes(argc.try_into().ok()?) as usize;
    let data = &data[data.iter().position(|&b| b == 0)?..];
    let args = data
        .split(|&b| b == 0)
        .skip_while(|a| a.is_empty())
        .take(argc)
        .skip(1);
    renderer_id(args.map(String::from_utf8_lossy))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_unique_renderer_switch_counts() {
        let kind = "--type=renderer";
        let id = "--renderer-client-id=13";
        assert_eq!(renderer_id([id, kind]), Some(13));
        for args in [
            vec![kind],
            vec![id],
            vec![kind, id, id],
            vec![kind, "--", id],
            vec![kind, "--renderer-client-id=0"],
            vec!["--type=gpu-process", id],
            vec![kind, "--title=--renderer-client-id=13"],
        ] {
            assert_eq!(renderer_id(args), None);
        }
    }

    #[test]
    fn requires_same_process_at_both_ends() {
        let sample = |at, pid, started, used| {
            let mut s = RendererSample {
                taken: Instant::now(),
                at,
                clients: HashMap::new(),
            };
            s.insert(11, CpuTime { pid, started, used });
            s
        };
        let before = sample(100, 25, 4, 10);
        let mut after = sample(200, 25, 4, 60);
        assert_eq!(after.percent(&before, 11, 2), Some(25.0));
        assert_eq!(after.percent(&before, 12, 2), None);
        for changed in [
            sample(200, 25, 5, 65),
            sample(200, 26, 4, 65),
            sample(100, 25, 4, 10),
            sample(200, 25, 4, 0),
        ] {
            assert_eq!(changed.percent(&before, 11, 2), None);
        }
        after.insert(
            11,
            CpuTime {
                pid: 26,
                started: 180,
                used: 1,
            },
        );
        assert_eq!(after.process(11), None);
        assert_eq!(after.percent(&before, 11, 2), None);
    }
}
