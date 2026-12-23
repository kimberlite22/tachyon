//! Process-tree CPU time and memory use for Tachyon and its CEF children.

mod renderer;
pub use renderer::{
    boost_renderer, reserve_renderer_boost, RendererBoostCancel, RendererBoostGuard, RendererSample,
};

#[derive(Clone, Debug, Default)]
pub struct Usage {
    /// Private working set (what Task Manager shows as "Memory") summed over the process tree.
    pub bytes: u64,
    pub processes: usize,
    /// When the sample was taken, in the same platform ticks as process start times.
    pub at: u64,
    /// CPU time each process of the tree has used so far.
    pub cpu: Vec<CpuTime>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuTime {
    pub pid: u32,
    /// Start time in platform ticks: tells a reused PID from the process that had it before.
    pub started: u64,
    /// Kernel plus user time in platform ticks, summed over all cores.
    pub used: u64,
}

#[cfg(windows)]
pub use imp::Sampler;

#[cfg(unix)]
#[derive(Default)]
pub struct Sampler;

#[cfg(unix)]
impl Sampler {
    pub fn sample(&mut self) -> Usage {
        let at = imp::sample_time();
        let pids = imp::process_tree(std::process::id());
        Usage {
            bytes: pids.iter().map(|&pid| imp::private_memory(pid)).sum(),
            processes: pids.len(),
            at,
            cpu: pids.iter().filter_map(|&pid| imp::cpu_time(pid)).collect(),
        }
    }

    pub fn invalidate(&mut self) {}

    pub fn clear(&mut self) {}
}

/// Logical processors in all processor groups.
pub fn cpu_count() -> u32 {
    imp::cpu_count()
}

/// The share of the whole machine (all cores together, 0 to 100, as Task Manager counts it) the
/// browser's processes used between two samples; `None` without an earlier sample. A process
/// started in between counts from its start. One that exited in between is left out: its CPU
/// time can't be read any more.
pub fn cpu_percent(prev: &Usage, now: &Usage, cpus: u32) -> Option<f64> {
    if prev.at == 0 {
        return None;
    }
    let wall = now.at.checked_sub(prev.at).filter(|&w| w > 0)?;
    let used: u64 = now
        .cpu
        .iter()
        .map(|p| {
            match prev
                .cpu
                .iter()
                .find(|q| q.pid == p.pid && q.started == p.started)
            {
                Some(q) => p.used.saturating_sub(q.used),
                None if p.started >= prev.at => p.used,
                // Already running at the last sample but not seen then: its time so far would
                // all land in this one interval.
                None => 0,
            }
        })
        .sum();
    Some(cpu_share(used, wall, cpus))
}

fn cpu_share(used: u64, wall: u64, cpus: u32) -> f64 {
    (used as f64 * 100.0 / (wall as f64 * f64::from(cpus.max(1)))).min(100.0)
}

/// The status bar's usage text, e.g. "CPU 2.4%, RAM 912 MB of 16 GB (5.6%)". `system_bytes` is
/// the machine's physical memory, 0 when unknown.
pub fn status_text(cpu: Option<f64>, browser_bytes: u64, system_bytes: u64) -> String {
    const GB: f64 = (1u64 << 30) as f64;
    let mut text = String::new();
    if let Some(cpu) = cpu {
        text.push_str(&format!("CPU {}, ", percent(cpu)));
    }
    if browser_bytes < 1 << 30 {
        text.push_str(&format!("RAM {} MB", browser_bytes >> 20));
    } else {
        text.push_str(&format!("RAM {:.1} GB", browser_bytes as f64 / GB));
    }
    if system_bytes > 0 {
        text.push_str(&format!(
            " of {:.0} GB ({})",
            system_bytes as f64 / GB,
            percent(browser_bytes as f64 * 100.0 / system_bytes as f64)
        ));
    }
    text
}

/// One decimal below 10%, where small changes still mean something, as Task Manager does.
fn percent(p: f64) -> String {
    if p < 9.95 {
        format!("{p:.1}%")
    } else {
        format!("{p:.0}%")
    }
}

#[cfg(any(target_os = "linux", test))]
fn stat_cpu_time(pid: u32, stat: &str) -> Option<CpuTime> {
    // The command name may contain spaces and closing parentheses. Fields
    // following the last ')' start at 3. Read utime, stime and starttime.
    let mut fields = stat.rsplit_once(')')?.1.split_whitespace();
    let user: u64 = fields.nth(11)?.parse().ok()?;
    let kernel = fields.next()?.parse().ok()?;
    let started = fields.nth(6)?.parse().ok()?;
    Some(CpuTime {
        pid,
        started,
        used: user.checked_add(kernel)?,
    })
}

/// `root` plus every process descended from it. A child only counts if it started after its
/// parent: OS PIDs are reused, and a parent PID is never updated when that parent exits.
#[cfg(any(windows, test))]
fn descendants(
    root: u32,
    pairs: &[(u32, u32)],
    mut sample: impl FnMut(u32) -> Option<(CpuTime, u64)>,
) -> Usage {
    let mut usage = Usage::default();
    let Some((cpu, bytes)) = sample(root) else {
        return usage;
    };
    usage.cpu.push(cpu);
    usage.bytes = bytes;
    let mut i = 0;
    while i < usage.cpu.len() {
        let parent = usage.cpu[i];
        for &(pid, ppid) in pairs {
            if ppid != parent.pid || pid == 0 || usage.cpu.iter().any(|p| p.pid == pid) {
                continue;
            }
            if let Some((cpu, bytes)) = sample(pid) {
                if cpu.started >= parent.started {
                    usage.cpu.push(cpu);
                    usage.bytes += bytes;
                }
            }
        }
        i += 1;
    }
    usage.processes = usage.cpu.len();
    usage
}

/// Whether the cached process-tree handles should be refreshed with a full OS snapshot.
#[cfg(any(windows, test))]
fn should_rescan(
    dirty: bool,
    empty: bool,
    last_scan: Option<std::time::Instant>,
    now: std::time::Instant,
    interval: std::time::Duration,
) -> bool {
    dirty || empty || last_scan.is_none_or(|t| now.saturating_duration_since(t) >= interval)
}

#[cfg(windows)]
mod imp {
    use super::{descendants, should_rescan, CpuTime, Usage};
    use std::collections::HashMap;
    use std::time::{Duration, Instant};
    use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
    use windows::Win32::System::Threading::{GetActiveProcessorCount, ALL_PROCESSOR_GROUPS};

    /// Refresh the process tree with a full OS snapshot at most this often unless views change.
    const RESCAN_INTERVAL: Duration = Duration::from_secs(30);

    pub fn cpu_count() -> u32 {
        unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) }.max(1)
    }
    pub fn sample_time() -> u64 {
        filetime_ticks(unsafe { GetSystemTimeAsFileTime() })
    }

    use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
        PROCESS_MEMORY_COUNTERS_EX2,
    };
    use windows::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
    };

    struct Tracked {
        pid: u32,
        started: u64,
        handle: HANDLE,
    }

    /// Reuses open process handles across periodic ticks so Windows only pays for
    /// `CreateToolhelp32Snapshot` when views change or every `RESCAN_INTERVAL`.
    #[derive(Default)]
    pub struct Sampler {
        cached: Vec<Tracked>,
        last_scan: Option<Instant>,
        dirty: bool,
    }

    impl Drop for Sampler {
        fn drop(&mut self) {
            self.clear();
        }
    }

    impl Sampler {
        pub fn invalidate(&mut self) {
            self.dirty = true;
        }

        pub fn clear(&mut self) {
            for entry in self.cached.drain(..) {
                unsafe {
                    let _ = CloseHandle(entry.handle);
                }
            }
            self.last_scan = None;
            self.dirty = false;
        }

        pub fn sample(&mut self) -> Usage {
            let now = Instant::now();
            if should_rescan(
                self.dirty,
                self.cached.is_empty(),
                self.last_scan,
                now,
                RESCAN_INTERVAL,
            ) {
                return self.rescan(now);
            }
            let at = sample_time();
            let mut usage = Usage {
                at,
                ..Default::default()
            };
            let mut i = 0;
            while i < self.cached.len() {
                let entry = &self.cached[i];
                match sample_handle(entry.handle, entry.pid, Some(entry.started)) {
                    Some((cpu, bytes)) => {
                        usage.cpu.push(cpu);
                        usage.bytes += bytes;
                        i += 1;
                    }
                    None => {
                        let gone = self.cached.swap_remove(i);
                        unsafe {
                            let _ = CloseHandle(gone.handle);
                        }
                    }
                }
            }
            if usage.cpu.is_empty() {
                return self.rescan(now);
            }
            usage.processes = usage.cpu.len();
            usage
        }

        fn rescan(&mut self, now: Instant) -> Usage {
            let at = sample_time();
            let pairs = process_pairs();
            let mut reusable: HashMap<u32, Tracked> = self
                .cached
                .drain(..)
                .map(|entry| (entry.pid, entry))
                .collect();
            let mut next = Vec::with_capacity(reusable.len().max(8));
            let usage = descendants(std::process::id(), &pairs, |pid| {
                if let Some(entry) = reusable.remove(&pid) {
                    if let Some((cpu, bytes)) =
                        sample_handle(entry.handle, pid, Some(entry.started))
                    {
                        next.push(entry);
                        return Some((cpu, bytes));
                    }
                    unsafe {
                        let _ = CloseHandle(entry.handle);
                    }
                }
                let handle = open_process(pid)?;
                match sample_handle(handle, pid, None) {
                    Some((cpu, bytes)) => {
                        next.push(Tracked {
                            pid,
                            started: cpu.started,
                            handle,
                        });
                        Some((cpu, bytes))
                    }
                    None => {
                        unsafe {
                            let _ = CloseHandle(handle);
                        }
                        None
                    }
                }
            });
            for (_, leftover) in reusable {
                unsafe {
                    let _ = CloseHandle(leftover.handle);
                }
            }
            self.cached = next;
            self.last_scan = Some(now);
            self.dirty = false;
            Usage { at, ..usage }
        }
    }

    pub(super) fn process_pairs() -> Vec<(u32, u32)> {
        let mut pairs: Vec<(u32, u32)> = Vec::with_capacity(256);
        unsafe {
            if let Ok(snapshot) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) {
                let mut entry = PROCESSENTRY32W {
                    dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                    ..Default::default()
                };
                if Process32FirstW(snapshot, &mut entry).is_ok() {
                    loop {
                        pairs.push((entry.th32ProcessID, entry.th32ParentProcessID));
                        if Process32NextW(snapshot, &mut entry).is_err() {
                            break;
                        }
                    }
                }
                let _ = CloseHandle(snapshot);
            }
        }
        pairs
    }

    fn filetime_ticks(t: FILETIME) -> u64 {
        (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
    }

    pub(super) fn cpu_time(
        pid: u32,
        handle: windows::Win32::Foundation::HANDLE,
    ) -> Option<CpuTime> {
        let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
        unsafe { GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user) }
            .ok()?;
        Some(CpuTime {
            pid,
            started: filetime_ticks(created),
            used: filetime_ticks(kernel) + filetime_ticks(user),
        })
    }

    fn open_process(pid: u32) -> Option<HANDLE> {
        unsafe {
            OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ,
                false,
                pid,
            )
            .or_else(|_| OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid))
            .ok()
        }
    }

    fn sample_handle(
        handle: HANDLE,
        pid: u32,
        expected_started: Option<u64>,
    ) -> Option<(CpuTime, u64)> {
        unsafe {
            let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
            if GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user).is_err() {
                return None;
            }
            // A non-zero exit time means the process has already terminated.
            if filetime_ticks(exited) != 0 {
                return None;
            }
            let started = filetime_ticks(created);
            if expected_started.is_some_and(|want| want != started) {
                return None;
            }
            let mut ex2 = PROCESS_MEMORY_COUNTERS_EX2::default();
            let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
            let bytes = if GetProcessMemoryInfo(
                handle,
                &mut ex2 as *mut _ as *mut PROCESS_MEMORY_COUNTERS,
                size,
            )
            .is_ok()
                && ex2.PrivateWorkingSetSize > 0
            {
                ex2.PrivateWorkingSetSize
            } else {
                let mut ex = PROCESS_MEMORY_COUNTERS_EX::default();
                let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
                if GetProcessMemoryInfo(
                    handle,
                    &mut ex as *mut _ as *mut PROCESS_MEMORY_COUNTERS,
                    size,
                )
                .is_ok()
                {
                    ex.PrivateUsage
                } else {
                    0
                }
            };
            Some((
                CpuTime {
                    pid,
                    started,
                    used: filetime_ticks(kernel) + filetime_ticks(user),
                },
                bytes as u64,
            ))
        }
    }
}

#[cfg(unix)]
mod imp {
    use super::CpuTime;

    pub fn cpu_count() -> u32 {
        std::thread::available_parallelism().map_or(1, |n| n.get() as u32)
    }

    #[cfg(target_os = "linux")]
    pub fn sample_time() -> u64 {
        // /proc/<pid>/stat stores times in clock ticks since boot.
        let mut now = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        if ticks <= 0 || unsafe { libc::clock_gettime(libc::CLOCK_BOOTTIME, &mut now) } != 0 {
            return 0;
        }
        let ticks = ticks as u64;
        now.tv_sec as u64 * ticks + now.tv_nsec as u64 * ticks / 1_000_000_000
    }

    #[cfg(target_os = "linux")]
    pub fn cpu_time(pid: u32) -> Option<CpuTime> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        super::stat_cpu_time(pid, &stat)
    }

    #[cfg(target_os = "macos")]
    pub fn sample_time() -> u64 {
        // proc_pid_rusage reports Mach absolute time units.
        unsafe extern "C" {
            fn mach_absolute_time() -> u64;
        }
        unsafe { mach_absolute_time() }
    }

    #[cfg(target_os = "macos")]
    pub fn cpu_time(pid: u32) -> Option<CpuTime> {
        let info = process_info(pid)?;
        Some(CpuTime {
            pid,
            started: info.ri_proc_start_abstime,
            used: info.ri_user_time.saturating_add(info.ri_system_time),
        })
    }

    pub fn process_tree(root: u32) -> Vec<u32> {
        let mut tree = vec![root];
        let mut i = 0;
        while i < tree.len() {
            let parent = tree[i];
            children(parent, |child| {
                if child > 0 && !tree.contains(&child) {
                    tree.push(child);
                }
            });
            i += 1;
        }
        tree
    }

    #[cfg(target_os = "linux")]
    fn children(pid: u32, mut visit: impl FnMut(u32)) {
        // Chromium can spawn from any thread, including zygote threads.
        let Ok(threads) = std::fs::read_dir(format!("/proc/{pid}/task")) else {
            return;
        };
        for thread in threads.flatten() {
            if let Ok(pids) = std::fs::read_to_string(thread.path().join("children")) {
                for child in pids.split_whitespace().filter_map(|s| s.parse().ok()) {
                    visit(child);
                }
            }
        }
    }

    #[cfg(target_os = "linux")]
    pub fn private_memory(pid: u32) -> u64 {
        // Anonymous resident pages avoid charging each renderer for the same
        // mapped libcef.so. No separate ps processes are spawned on each tick.
        std::fs::read_to_string(format!("/proc/{pid}/status"))
            .ok()
            .and_then(|status| {
                status.lines().find_map(|line| {
                    line.strip_prefix("RssAnon:")?
                        .split_whitespace()
                        .next()?
                        .parse::<u64>()
                        .ok()
                })
            })
            .unwrap_or(0)
            * 1024
    }

    #[cfg(target_os = "macos")]
    fn children(pid: u32, mut visit: impl FnMut(u32)) {
        let mut pids = vec![0i32; 32];
        loop {
            let bytes = std::mem::size_of_val(pids.as_slice());
            // libproc takes a byte capacity and returns a count of PIDs.
            let count = unsafe {
                libc::proc_listchildpids(pid as i32, pids.as_mut_ptr().cast(), bytes as i32)
            }
            .max(0) as usize;
            if count < pids.len() {
                for &child in &pids[..count] {
                    if child > 0 {
                        visit(child as u32);
                    }
                }
                return;
            }
            pids.resize(pids.len() * 2, 0);
        }
    }

    #[cfg(target_os = "macos")]
    fn process_info(pid: u32) -> Option<libc::rusage_info_v2> {
        let mut info = std::mem::MaybeUninit::<libc::rusage_info_v2>::uninit();
        // The flavor specifies the exact output struct initialized on success.
        unsafe {
            if libc::proc_pid_rusage(pid as i32, libc::RUSAGE_INFO_V2, info.as_mut_ptr().cast())
                == 0
            {
                Some(info.assume_init())
            } else {
                None
            }
        }
    }

    #[cfg(target_os = "macos")]
    pub fn private_memory(pid: u32) -> u64 {
        process_info(pid).map_or(0, |info| info.ri_phys_footprint)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reused_parent_pid_does_not_adopt_older_processes() {
        let pairs = [(10, 1), (20, 10), (30, 20), (40, 30), (50, 20)];
        let sampled = std::cell::RefCell::new(Vec::new());
        let sample = |pid: u32| {
            sampled.borrow_mut().push(pid);
            let started = match pid {
                30 | 40 => 5,
                10 => 100,
                20 => 110,
                50 => 120,
                _ => return None,
            };
            Some((
                CpuTime {
                    pid,
                    started,
                    used: 0,
                },
                u64::from(pid),
            ))
        };
        let usage = descendants(10, &pairs, sample);
        assert_eq!(sampled.into_inner(), [10, 20, 30, 50]);
        assert_eq!(usage.processes, 3);
        assert_eq!(usage.bytes, 80);
        assert_eq!(
            usage.cpu.iter().map(|p| p.pid).collect::<Vec<_>>(),
            [10, 20, 50]
        );
    }

    #[test]
    fn cpu_share_counts_new_processes_from_their_start_and_skips_late_finds() {
        let cpu = |pid, started, used| CpuTime { pid, started, used };
        let prev = Usage {
            at: 1_000,
            cpu: vec![cpu(10, 100, 500), cpu(20, 200, 300)],
            ..Default::default()
        };
        // 1000 ticks later on 4 cores, so 4000 ticks of CPU would be 100%. 10 used 200 more;
        // 20 exited and its PID went to a new process (started at 1500) that used 100; 30 started
        // in between and used 100; 40 was already running but missed last time, so it is skipped.
        let now = Usage {
            at: 2_000,
            cpu: vec![
                cpu(10, 100, 700),
                cpu(20, 1_500, 100),
                cpu(30, 1_200, 100),
                cpu(40, 900, 5_000),
            ],
            ..Default::default()
        };
        assert_eq!(cpu_percent(&prev, &now, 4), Some(10.0));
        assert_eq!(cpu_percent(&Usage::default(), &now, 4), None);
        assert_eq!(cpu_percent(&now, &prev, 4), None);
    }

    #[test]
    fn status_text_shows_cpu_and_the_share_of_system_memory() {
        const MB: u64 = 1 << 20;
        // 15.9 GB is what Windows reports on a 16 GB machine.
        let system = 16_280 * MB;
        assert_eq!(
            status_text(Some(2.43), 912 * MB, system),
            "CPU 2.4%, RAM 912 MB of 16 GB (5.6%)"
        );
        assert_eq!(
            status_text(Some(37.6), 2_560 * MB, system),
            "CPU 38%, RAM 2.5 GB of 16 GB (16%)"
        );
        assert_eq!(status_text(None, 300 * MB, 0), "RAM 300 MB");
    }

    #[test]
    fn linux_cpu_stat_accepts_spaces_and_parentheses_in_the_process_name() {
        let line = "31 (Tachyon (GPU)) R 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23";
        assert_eq!(
            stat_cpu_time(31, line),
            Some(CpuTime {
                pid: 31,
                started: 22,
                used: 29
            })
        );
        assert_eq!(stat_cpu_time(31, "31 (gone) R"), None);
    }

    #[test]
    fn processes_we_cannot_open_are_left_out() {
        let pairs = [(10, 1), (20, 10)];
        let usage = descendants(10, &pairs, |pid| {
            (pid == 10).then_some((
                CpuTime {
                    pid,
                    started: 100,
                    used: 0,
                },
                42,
            ))
        });
        assert_eq!(usage.processes, 1);
        assert_eq!(usage.bytes, 42);
    }

    #[test]
    fn rescan_only_runs_on_cold_dirty_or_expired_cache() {
        let start = std::time::Instant::now();
        let interval = std::time::Duration::from_secs(30);
        assert!(should_rescan(false, true, None, start, interval));
        assert!(should_rescan(true, false, Some(start), start, interval));
        assert!(!should_rescan(
            false,
            false,
            Some(start),
            start + std::time::Duration::from_secs(29),
            interval
        ));
        assert!(should_rescan(
            false,
            false,
            Some(start),
            start + interval,
            interval
        ));
    }
}
