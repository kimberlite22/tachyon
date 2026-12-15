//! Measures how much memory and CPU the whole browser uses: this process plus every process it
//! started (the WebView2 browser, renderer, GPU and utility processes).

use windows::Win32::Foundation::{CloseHandle, FILETIME};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    PROCESS_MEMORY_COUNTERS_EX2,
};
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows::Win32::System::Threading::{
    GetActiveProcessorCount, GetProcessTimes, OpenProcess, ALL_PROCESSOR_GROUPS,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
};

#[derive(Clone, Debug, Default)]
pub struct Usage {
    /// Private working set (what Task Manager shows as "Memory") summed over the process tree.
    pub bytes: u64,
    pub processes: usize,
    /// When the sample was taken, in FILETIME ticks (100 ns since 1601), as process start times.
    pub at: u64,
    /// CPU time each process of the tree has used so far.
    pub cpu: Vec<CpuTime>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CpuTime {
    pub pid: u32,
    /// Start time in FILETIME ticks: tells a reused PID from the process that had it before.
    pub started: u64,
    /// Kernel plus user time in 100 ns ticks, summed over all cores.
    pub used: u64,
}

pub fn browser_usage() -> Usage {
    let at = filetime_ticks(unsafe { GetSystemTimeAsFileTime() });
    let pids = process_tree(std::process::id());
    Usage {
        bytes: pids.iter().map(|&pid| private_memory(pid)).sum(),
        processes: pids.len(),
        at,
        cpu: pids.iter().filter_map(|&pid| cpu_time(pid)).collect(),
    }
}

/// Logical processors in all processor groups.
pub fn cpu_count() -> u32 {
    unsafe { GetActiveProcessorCount(ALL_PROCESSOR_GROUPS) }.max(1)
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
    Some((used as f64 * 100.0 / (wall as f64 * f64::from(cpus.max(1)))).min(100.0))
}

fn process_tree(root: u32) -> Vec<u32> {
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
    descendants(root, &pairs, started)
}

/// `root` plus every process descended from it. A child only counts if it started after its
/// parent: Windows reuses PIDs, and a parent PID is never updated when that parent exits. Seen
/// on a VM: a WebView2 process got smss's old PID, which made csrss, services and every svchost
/// look like ours.
fn descendants(root: u32, pairs: &[(u32, u32)], started: impl Fn(u32) -> Option<u64>) -> Vec<u32> {
    let mut tree = vec![root];
    let mut i = 0;
    while i < tree.len() {
        let parent = tree[i];
        let parent_started = started(parent);
        for &(pid, ppid) in pairs {
            if ppid == parent
                && pid != parent
                && pid != 0
                && !tree.contains(&pid)
                && matches!((parent_started, started(pid)), (Some(p), Some(c)) if c >= p)
            {
                tree.push(pid);
            }
        }
        i += 1;
    }
    tree
}

/// Process creation time as a FILETIME tick count, or `None` if the process can't be opened.
fn started(pid: u32) -> Option<u64> {
    cpu_time(pid).map(|t| t.started)
}

fn cpu_time(pid: u32) -> Option<CpuTime> {
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
        let ok = GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user).is_ok();
        let _ = CloseHandle(handle);
        ok.then(|| CpuTime {
            pid,
            started: filetime_ticks(created),
            used: filetime_ticks(kernel) + filetime_ticks(user),
        })
    }
}

fn filetime_ticks(t: FILETIME) -> u64 {
    (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime)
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

/// Splits renderer memory over tabs. `tab_frames` is each tab's main frame id (None without a
/// WebView); `renderers` is each renderer PID with the main-frame ids of the pages it runs frames
/// of. Tabs of the same site share a renderer, so each gets an equal share of it.
pub fn per_tab(
    tab_frames: &[Option<u32>],
    renderers: &[(u32, Vec<u32>)],
    bytes: impl Fn(u32) -> u64,
) -> Vec<u64> {
    let mut out = vec![0; tab_frames.len()];
    for (pid, frames) in renderers {
        let owners: Vec<usize> = (0..tab_frames.len())
            .filter(|&i| tab_frames[i].is_some_and(|f| frames.contains(&f)))
            .collect();
        if owners.is_empty() {
            continue;
        }
        let share = bytes(*pid) / owners.len() as u64;
        for i in owners {
            out[i] += share;
        }
    }
    out
}

/// One line of where the engine's memory sits: per process kind, the count and total MB, with
/// renderers split by whether any open tab owns them. `processes` is (kind, pages run, bytes).
pub fn by_kind(processes: &[(&str, &[u32], u64)], tab_frames: &[Option<u32>]) -> String {
    let mut rows: Vec<(String, usize, u64)> = Vec::new();
    for &(kind, pages, bytes) in processes {
        let label = if kind != "renderer" {
            kind.to_string()
        } else if pages.iter().any(|p| tab_frames.contains(&Some(*p))) {
            "renderer".to_string()
        } else {
            // Spare renderers, DevTools, the extensions page's hidden view — or a leak.
            "renderer without a tab".to_string()
        };
        match rows.iter_mut().find(|r| r.0 == label) {
            Some(row) => {
                row.1 += 1;
                row.2 += bytes;
            }
            None => rows.push((label, 1, bytes)),
        }
    }
    rows.iter()
        .map(|(label, n, bytes)| format!("{label} {n}×{} MB", bytes >> 20))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn private_memory(pid: u32) -> u64 {
    unsafe {
        let handle = match OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ,
            false,
            pid,
        )
        .or_else(|_| OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid))
        {
            Ok(h) => h,
            Err(_) => return 0,
        };
        // EX2 (private working set) needs a recent Windows 10; fall back to private bytes.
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
        let _ = CloseHandle(handle);
        bytes as u64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reused_parent_pid_does_not_adopt_older_processes() {
        // 10 = us, 20 = our WebView2 child, which got the PID of a long-dead parent of 30;
        // 30's own child 40 must not come along either. 50 is a real child of 20.
        let pairs = [(10, 1), (20, 10), (30, 20), (40, 30), (50, 20)];
        let started = |pid: u32| {
            Some(match pid {
                30 | 40 => 5,
                10 => 100,
                20 => 110,
                50 => 120,
                _ => return None,
            })
        };
        assert_eq!(descendants(10, &pairs, started), vec![10, 20, 50]);
    }

    #[test]
    fn renderer_memory_is_split_over_the_tabs_it_runs() {
        // Tabs 0 and 1 are the same site (renderer 100); renderer 200 runs tab 2 plus one of its
        // iframes (frame 8). Tab 3 has no WebView; renderer 300 runs only a frame we don't know.
        let tab_frames = [Some(1), Some(2), Some(3), None];
        let renderers = [(100, vec![1, 2]), (200, vec![3, 8]), (300, vec![9])];
        let bytes = |pid: u32| u64::from(pid);
        assert_eq!(
            per_tab(&tab_frames, &renderers, bytes),
            vec![50, 50, 200, 0]
        );
    }

    #[test]
    fn renderers_no_open_tab_owns_are_reported_apart() {
        // A renderer left behind by a closed tab is what a leak looks like in the log, so it must
        // not hide among the ones that run pages.
        const MB: u64 = 1 << 20;
        let tab_frames = [Some(1), None];
        let processes: [(&str, &[u32], u64); 4] = [
            ("browser", &[], 60 * MB),
            ("renderer", &[1], 300 * MB),
            ("renderer", &[7], 40 * MB),
            ("gpu", &[], 90 * MB),
        ];
        assert_eq!(
            by_kind(&processes, &tab_frames),
            "browser 1×60 MB, renderer 1×300 MB, renderer without a tab 1×40 MB, gpu 1×90 MB"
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
    fn processes_we_cannot_open_are_left_out() {
        let pairs = [(10, 1), (20, 10)];
        assert_eq!(
            descendants(10, &pairs, |pid| (pid == 10).then_some(100)),
            vec![10]
        );
    }
}
