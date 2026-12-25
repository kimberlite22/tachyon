//! On-demand only. Chromium launches a renderer with its RenderProcessHost ID
//! in decimal. CEF's frame identifier carries the same ID in hexadecimal.
use super::{cpu_share, imp, CpuTime};
use std::collections::HashMap;
#[cfg(any(windows, test))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(any(windows, test))]
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// Scoped RAII guard that keeps a background renderer's priority and EcoQoS lifted
/// for an active agent operation and unconditionally restores the exact original OS
/// state on drop (including early returns, errors, or panics) unless already released
/// by cancellation or takeover.
pub struct RendererBoostGuard {
    #[cfg(windows)]
    _inner: ScopedGuard<RealBackend>,
}

/// Cloneable, idempotent release handle for an in-flight or reserved renderer boost.
/// Calling `release` restores the renderer immediately without waiting for the worker's
/// CEF call to finish.
#[derive(Clone)]
pub struct RendererBoostCancel {
    #[cfg(windows)]
    inner: BoostRelease<RealBackend>,
}

impl RendererBoostCancel {
    pub fn release(&self) {
        #[cfg(windows)]
        self.inner.release();
    }
}

#[cfg(windows)]
static BOOST_TABLE: std::sync::LazyLock<Arc<Mutex<BoostTable<RealBackend>>>> =
    std::sync::LazyLock::new(|| Arc::new(Mutex::new(BoostTable::new(RealBackend::new()))));

/// Reserves an operation token and returns a cloneable, idempotent release handle so
/// tab cancellation or takeover can release (or prevent) the boost immediately on Windows.
pub fn reserve_renderer_boost() -> Option<(u64, RendererBoostCancel)> {
    #[cfg(windows)]
    {
        let (op_id, inner) = BoostTable::reserve(&BOOST_TABLE);
        Some((op_id, RendererBoostCancel { inner }))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// Temporarily lifts a background renderer's OS priority and EcoQoS on Windows while
/// the returned guard is alive and its reserved operation has not been cancelled.
/// Holds no handles or cached allocations while idle.
pub fn boost_renderer(client_id: u32, op_id: u64) -> Option<RendererBoostGuard> {
    #[cfg(windows)]
    {
        ScopedGuard::acquire_reserved(&BOOST_TABLE, op_id, client_id)
            .map(|_inner| RendererBoostGuard { _inner })
    }
    #[cfg(not(windows))]
    {
        let _ = (client_id, op_id);
        None
    }
}

#[cfg(any(windows, test))]
const PRIORITY_IDLE: u32 = 0x0000_0040;
#[cfg(any(windows, test))]
const PRIORITY_BELOW_NORMAL: u32 = 0x0000_4000;
#[cfg(any(windows, test))]
const THROTTLING_EXECUTION_SPEED: u32 = 1;
#[cfg(any(windows, test))]
const MAX_FAILED_RESTORES: usize = 16;

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PowerThrottling {
    control_mask: u32,
    state_mask: u32,
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProcessPriorityState {
    priority: Option<u32>,
    eco_qos: Option<PowerThrottling>,
}

#[cfg(any(windows, test))]
struct Restorable<H> {
    handle: H,
    prev_priority: Option<u32>,
    prev_eco_qos: Option<PowerThrottling>,
}

#[cfg(any(windows, test))]
enum RestoreResult<H> {
    Restored,
    ProcessExited,
    Failed { saved: Restorable<H>, error: String },
}

#[cfg(any(windows, test))]
trait PriorityBackend {
    type Handle: Send;
    fn acquire_boost(&self, client_id: u32) -> Option<Restorable<Self::Handle>>;
    fn restore_boost(&self, saved: Restorable<Self::Handle>) -> RestoreResult<Self::Handle>;
    fn is_handle_alive(&self, handle: &Self::Handle) -> bool;
    fn report_restore_failure(&self, client_id: u32, error: &str);
}

#[cfg(any(windows, test))]
struct ActiveBoost<H> {
    refs: usize,
    saved: Restorable<H>,
}

#[cfg(any(windows, test))]
struct BoostTable<B: PriorityBackend> {
    pending: HashMap<u64, Arc<AtomicBool>>,
    leases: HashMap<u64, u32>,
    active: HashMap<u32, ActiveBoost<B::Handle>>,
    failed_restores: HashMap<u32, Restorable<B::Handle>>,
    next_op: u64,
    backend: B,
}

#[cfg(any(windows, test))]
impl<B: PriorityBackend> BoostTable<B> {
    fn new(backend: B) -> Self {
        Self {
            pending: HashMap::new(),
            leases: HashMap::new(),
            active: HashMap::new(),
            failed_restores: HashMap::new(),
            next_op: 0,
            backend,
        }
    }

    fn reserve(table: &Arc<Mutex<Self>>) -> (u64, BoostRelease<B>) {
        let released = Arc::new(AtomicBool::new(false));
        let op_id = {
            let mut guard = table.lock().unwrap_or_else(|e| e.into_inner());
            guard.next_op += 1;
            let op_id = guard.next_op;
            guard.pending.insert(op_id, Arc::clone(&released));
            op_id
        };
        (
            op_id,
            BoostRelease {
                table: Arc::clone(table),
                op_id,
                released,
            },
        )
    }

    fn acquire_client(&mut self, client_id: u32) -> bool {
        self.prune_exited_failed_restores();
        self.retry_failed_restores(Some(client_id));
        if let Some(entry) = self.active.get_mut(&client_id) {
            entry.refs += 1;
            return true;
        }
        if let Some(prior) = self.failed_restores.remove(&client_id) {
            if self.failed_restores.is_empty() {
                self.failed_restores = HashMap::new();
            }
            // Always retry restoring any pending handle for this client before acquiring a new
            // boost so process replacement can never race or overwrite an unrestored baseline.
            if let RestoreResult::Failed { saved, error } = self.backend.restore_boost(prior) {
                self.backend.report_restore_failure(client_id, &error);
                self.record_failed_restore(client_id, saved);
                return false;
            }
        }
        if self.failed_restores.len() >= MAX_FAILED_RESTORES {
            self.backend.report_restore_failure(
                client_id,
                "refusing renderer boost: pending failed-restore capacity exhausted by live renderers",
            );
            return false;
        }
        let Some(saved) = self.backend.acquire_boost(client_id) else {
            return false;
        };
        self.active
            .insert(client_id, ActiveBoost { refs: 1, saved });
        true
    }

    fn cancel_or_release(&mut self, op_id: u64) {
        if self.pending.remove(&op_id).is_some() {
            if self.pending.is_empty() {
                self.pending = HashMap::new();
            }
            return;
        }
        let Some(client_id) = self.leases.remove(&op_id) else {
            return;
        };
        if self.leases.is_empty() {
            self.leases = HashMap::new();
        }
        self.release_client(client_id);
    }

    fn release_client(&mut self, client_id: u32) {
        let remove = match self.active.get_mut(&client_id) {
            Some(entry) if entry.refs > 1 => {
                entry.refs -= 1;
                false
            }
            Some(_) => true,
            None => return,
        };
        if remove {
            if let Some(entry) = self.active.remove(&client_id) {
                match self.backend.restore_boost(entry.saved) {
                    RestoreResult::Restored | RestoreResult::ProcessExited => {}
                    RestoreResult::Failed { saved, error } => {
                        self.backend.report_restore_failure(client_id, &error);
                        self.record_failed_restore(client_id, saved);
                    }
                }
            }
            if self.active.is_empty() {
                // Drop the bucket allocation so idle agent state costs zero heap bytes.
                self.active = HashMap::new();
            }
            self.retry_failed_restores(Some(client_id));
        }
    }

    fn prune_exited_failed_restores(&mut self) {
        if self.failed_restores.is_empty() {
            return;
        }
        self.failed_restores
            .retain(|_, saved| self.backend.is_handle_alive(&saved.handle));
        if self.failed_restores.is_empty() {
            self.failed_restores = HashMap::new();
        }
    }

    fn record_failed_restore(&mut self, client_id: u32, saved: Restorable<B::Handle>) {
        // Prune already-exited entries first; never silently evict a live pending restoration.
        self.prune_exited_failed_restores();
        self.failed_restores.insert(client_id, saved);
    }

    fn retry_failed_restores(&mut self, skip_client: Option<u32>) {
        if self.failed_restores.is_empty() {
            return;
        }
        let ids: Vec<u32> = self
            .failed_restores
            .keys()
            .copied()
            .filter(|&id| Some(id) != skip_client && !self.active.contains_key(&id))
            .collect();
        for id in ids {
            let Some(saved) = self.failed_restores.remove(&id) else {
                continue;
            };
            match self.backend.restore_boost(saved) {
                RestoreResult::Restored | RestoreResult::ProcessExited => {}
                RestoreResult::Failed { saved, error } => {
                    self.backend.report_restore_failure(id, &error);
                    self.failed_restores.insert(id, saved);
                }
            }
        }
        if self.failed_restores.is_empty() {
            self.failed_restores = HashMap::new();
        }
    }
}

#[cfg(any(windows, test))]
struct BoostRelease<B: PriorityBackend> {
    table: Arc<Mutex<BoostTable<B>>>,
    op_id: u64,
    released: Arc<AtomicBool>,
}

#[cfg(any(windows, test))]
impl<B: PriorityBackend> Clone for BoostRelease<B> {
    fn clone(&self) -> Self {
        Self {
            table: Arc::clone(&self.table),
            op_id: self.op_id,
            released: Arc::clone(&self.released),
        }
    }
}

#[cfg(any(windows, test))]
impl<B: PriorityBackend> BoostRelease<B> {
    fn release(&self) {
        if !self.released.swap(true, Ordering::AcqRel) {
            let mut guard = self.table.lock().unwrap_or_else(|e| e.into_inner());
            guard.cancel_or_release(self.op_id);
        }
    }
}

#[cfg(any(windows, test))]
struct ScopedGuard<B: PriorityBackend> {
    release: BoostRelease<B>,
}

#[cfg(any(windows, test))]
impl<B: PriorityBackend> ScopedGuard<B> {
    #[cfg(test)]
    fn acquire(table: &Arc<Mutex<BoostTable<B>>>, client_id: u32) -> Option<Self> {
        let (op_id, _) = BoostTable::reserve(table);
        Self::acquire_reserved(table, op_id, client_id)
    }

    fn acquire_reserved(
        table: &Arc<Mutex<BoostTable<B>>>,
        op_id: u64,
        client_id: u32,
    ) -> Option<Self> {
        let mut guard = table.lock().unwrap_or_else(|e| e.into_inner());
        let released = guard.pending.remove(&op_id)?;
        if guard.pending.is_empty() {
            guard.pending = HashMap::new();
        }
        if released.load(Ordering::Acquire) {
            return None;
        }
        if !guard.acquire_client(client_id) {
            released.store(true, Ordering::Release);
            return None;
        }
        guard.leases.insert(op_id, client_id);
        Some(Self {
            release: BoostRelease {
                table: Arc::clone(table),
                op_id,
                released,
            },
        })
    }
}

#[cfg(any(windows, test))]
impl<B: PriorityBackend> Drop for ScopedGuard<B> {
    fn drop(&mut self) {
        self.release.release();
    }
}

/// Decides which properties actually need lifting based on the process's observed state,
/// without inferring EcoQoS from priority class or touching unread properties.
#[cfg(any(windows, test))]
fn plan_boost(state: ProcessPriorityState) -> Option<(Option<u32>, Option<PowerThrottling>)> {
    let prev_priority = state
        .priority
        .filter(|&p| p == PRIORITY_IDLE || p == PRIORITY_BELOW_NORMAL);
    let prev_eco_qos = state
        .eco_qos
        .filter(|s| (s.control_mask & s.state_mask & THROTTLING_EXECUTION_SPEED) != 0);
    (prev_priority.is_some() || prev_eco_qos.is_some()).then_some((prev_priority, prev_eco_qos))
}

/// Turns off execution-speed throttling while preserving all other controlled bits.
#[cfg(any(windows, test))]
fn lifted_eco_qos(orig: PowerThrottling) -> PowerThrottling {
    PowerThrottling {
        control_mask: orig.control_mask | THROTTLING_EXECUTION_SPEED,
        state_mask: orig.state_mask & !THROTTLING_EXECUTION_SPEED,
    }
}

/// Confirms an opened process handle is a direct child renderer created after the browser
/// started and matching the requested Chromium client ID.
#[cfg(any(windows, test))]
#[allow(clippy::too_many_arguments)]
fn is_verified_child(
    unique_pid: Option<usize>,
    expected_pid: u32,
    parent_pid: Option<usize>,
    expected_parent: u32,
    started: Option<u64>,
    parent_started: u64,
    client: Option<u32>,
    expected_client: u32,
) -> bool {
    unique_pid == Some(expected_pid as usize)
        && parent_pid == Some(expected_parent as usize)
        && started.is_some_and(|s| s >= parent_started)
        && client == Some(expected_client)
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct CachedRenderer {
    pid: u32,
    started: u64,
}

#[cfg(any(windows, test))]
#[derive(Default)]
struct PidCache {
    entries: Mutex<HashMap<u32, CachedRenderer>>,
}

#[cfg(any(windows, test))]
impl PidCache {
    fn new() -> Self {
        Self::default()
    }

    fn resolve<H>(
        &self,
        client_id: u32,
        open_cached: impl FnOnce(CachedRenderer) -> Option<H>,
        scan: impl FnOnce(&mut HashMap<u32, CachedRenderer>) -> Option<(H, CachedRenderer)>,
    ) -> Option<H> {
        let cached = self
            .entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&client_id)
            .copied();
        if let Some(entry) = cached {
            if let Some(handle) = open_cached(entry) {
                return Some(handle);
            }
            let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
            if map.get(&client_id).copied() == Some(entry) {
                map.remove(&client_id);
                if map.is_empty() {
                    *map = HashMap::new();
                }
            }
        }
        let mut map = self.entries.lock().unwrap_or_else(|e| e.into_inner());
        let found = scan(&mut map);
        if let Some((handle, entry)) = found {
            map.insert(client_id, entry);
            Some(handle)
        } else {
            if map.is_empty() {
                *map = HashMap::new();
            }
            None
        }
    }
}

#[cfg(windows)]
struct RealBackend {
    pid_cache: PidCache,
    parent_started: std::sync::OnceLock<u64>,
}

#[cfg(windows)]
impl RealBackend {
    fn new() -> Self {
        Self {
            pid_cache: PidCache::new(),
            parent_started: std::sync::OnceLock::new(),
        }
    }

    fn browser_started(&self, root: u32) -> Option<u64> {
        if let Some(&started) = self.parent_started.get() {
            return Some(started);
        }
        use windows::Win32::System::Threading::GetCurrentProcess;
        let started = imp::cpu_time(root, unsafe { GetCurrentProcess() })?.started;
        let _ = self.parent_started.set(started);
        Some(started)
    }
}

#[cfg(windows)]
struct OwnedHandle(usize);

#[cfg(windows)]
impl OwnedHandle {
    fn raw(&self) -> windows::Win32::Foundation::HANDLE {
        windows::Win32::Foundation::HANDLE(self.0 as *mut _)
    }
}

#[cfg(windows)]
impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe {
                let _ = windows::Win32::Foundation::CloseHandle(self.raw());
            }
        }
    }
}

#[cfg(windows)]
fn process_exited(handle: windows::Win32::Foundation::HANDLE) -> bool {
    use windows::Win32::Foundation::STILL_ACTIVE;
    use windows::Win32::System::Threading::GetExitCodeProcess;
    let mut code = 0u32;
    unsafe { GetExitCodeProcess(handle, &mut code) }.is_ok() && code != STILL_ACTIVE.0 as u32
}

#[cfg(windows)]
fn windows_basic_ids(handle: windows::Win32::Foundation::HANDLE) -> Option<(usize, usize)> {
    use windows::Wdk::System::Threading::{NtQueryInformationProcess, ProcessBasicInformation};
    #[repr(C)]
    #[derive(Default)]
    struct ProcessBasicInfo {
        exit_status: i32,
        peb_base_address: usize,
        affinity_mask: usize,
        base_priority: i32,
        unique_process_id: usize,
        inherited_from_unique_process_id: usize,
    }
    let mut info = ProcessBasicInfo::default();
    let mut len = 0u32;
    let status = unsafe {
        NtQueryInformationProcess(
            handle,
            ProcessBasicInformation,
            std::ptr::from_mut(&mut info).cast(),
            size_of::<ProcessBasicInfo>() as u32,
            &mut len,
        )
    };
    status.is_ok().then_some((
        info.unique_process_id,
        info.inherited_from_unique_process_id,
    ))
}

#[cfg(windows)]
fn read_eco_qos(handle: windows::Win32::Foundation::HANDLE) -> Option<PowerThrottling> {
    use windows::Win32::System::Threading::{
        GetProcessInformation, ProcessPowerThrottling, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_STATE,
    };
    let mut state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: 0,
        StateMask: 0,
    };
    unsafe {
        GetProcessInformation(
            handle,
            ProcessPowerThrottling,
            std::ptr::from_mut(&mut state).cast(),
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
        .ok()
        .map(|()| PowerThrottling {
            control_mask: state.ControlMask,
            state_mask: state.StateMask,
        })
    }
}

#[cfg(windows)]
fn write_eco_qos(
    handle: windows::Win32::Foundation::HANDLE,
    throttling: PowerThrottling,
) -> windows::core::Result<()> {
    use windows::Win32::System::Threading::{
        ProcessPowerThrottling, SetProcessInformation, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        PROCESS_POWER_THROTTLING_STATE,
    };
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: throttling.control_mask,
        StateMask: throttling.state_mask,
    };
    unsafe {
        SetProcessInformation(
            handle,
            ProcessPowerThrottling,
            std::ptr::from_ref(&state).cast(),
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    }
}

#[cfg(windows)]
fn open_cached_renderer(
    entry: CachedRenderer,
    root: u32,
) -> Option<windows::Win32::Foundation::HANDLE> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION,
    };
    unsafe {
        let handle = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_INFORMATION,
            false,
            entry.pid,
        )
        .ok()?;
        let alive = !process_exited(handle);
        let ids = alive.then(|| windows_basic_ids(handle)).flatten();
        let started = ids
            .is_some()
            .then(|| imp::cpu_time(entry.pid, handle).map(|p| p.started))
            .flatten();
        if ids == Some((entry.pid as usize, root as usize)) && started == Some(entry.started) {
            Some(handle)
        } else {
            let _ = CloseHandle(handle);
            None
        }
    }
}

#[cfg(windows)]
fn open_verified_renderer(
    pid: u32,
    root: u32,
    parent_started: u64,
    client_id: u32,
) -> Option<(windows::Win32::Foundation::HANDLE, u64)> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_INFORMATION,
    };
    unsafe {
        let handle = OpenProcess(
            PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SET_INFORMATION,
            false,
            pid,
        )
        .ok()?;
        if process_exited(handle) {
            let _ = CloseHandle(handle);
            return None;
        }
        let ids = windows_basic_ids(handle);
        let started = imp::cpu_time(pid, handle).map(|p| p.started);
        let client = windows_client(handle);
        if is_verified_child(
            ids.map(|(u, _)| u),
            pid,
            ids.map(|(_, p)| p),
            root,
            started,
            parent_started,
            client,
            client_id,
        ) {
            Some((handle, started?))
        } else {
            let _ = CloseHandle(handle);
            None
        }
    }
}

#[cfg(windows)]
impl PriorityBackend for RealBackend {
    type Handle = OwnedHandle;

    fn acquire_boost(&self, client_id: u32) -> Option<Restorable<Self::Handle>> {
        use windows::Win32::System::Threading::{
            GetPriorityClass, SetPriorityClass, NORMAL_PRIORITY_CLASS,
        };
        let root = std::process::id();
        let parent_started = self.browser_started(root)?;
        let found = self.pid_cache.resolve(
            client_id,
            |entry| open_cached_renderer(entry, root),
            |cache| {
                let children: Vec<u32> = imp::process_pairs()
                    .into_iter()
                    .filter_map(|(pid, ppid)| (ppid == root).then_some(pid))
                    .collect();
                cache.retain(|_, entry| children.contains(&entry.pid));
                for pid in children {
                    if let Some((handle, started)) =
                        open_verified_renderer(pid, root, parent_started, client_id)
                    {
                        return Some((handle, CachedRenderer { pid, started }));
                    }
                }
                None
            },
        );
        let handle = OwnedHandle(found?.0 as usize);
        let raw = handle.raw();
        let priority = match unsafe { GetPriorityClass(raw) } {
            0 => None,
            p => Some(p),
        };
        let eco_qos = read_eco_qos(raw);
        let state = ProcessPriorityState { priority, eco_qos };
        let (want_priority, eco) = plan_boost(state)?;
        let prev_priority = want_priority
            .filter(|_| unsafe { SetPriorityClass(raw, NORMAL_PRIORITY_CLASS) }.is_ok());
        let prev_eco_qos = eco.filter(|&orig| write_eco_qos(raw, lifted_eco_qos(orig)).is_ok());
        if prev_priority.is_none() && prev_eco_qos.is_none() {
            return None;
        }
        Some(Restorable {
            handle,
            prev_priority,
            prev_eco_qos,
        })
    }

    fn restore_boost(&self, mut saved: Restorable<Self::Handle>) -> RestoreResult<Self::Handle> {
        use windows::Win32::System::Threading::{SetPriorityClass, PROCESS_CREATION_FLAGS};
        let handle = saved.handle.raw();
        let mut errors = Vec::new();
        if let Some(prev) = saved.prev_priority {
            match unsafe { SetPriorityClass(handle, PROCESS_CREATION_FLAGS(prev)) } {
                Ok(()) => saved.prev_priority = None,
                Err(e) => errors.push(format!("SetPriorityClass({prev:#x}): {e}")),
            }
        }
        if let Some(orig) = saved.prev_eco_qos {
            match write_eco_qos(handle, orig) {
                Ok(()) => saved.prev_eco_qos = None,
                Err(e) => errors.push(format!("SetProcessInformation(EcoQoS): {e}")),
            }
        }
        if errors.is_empty() {
            return RestoreResult::Restored;
        }
        if process_exited(handle) {
            return RestoreResult::ProcessExited;
        }
        RestoreResult::Failed {
            saved,
            error: errors.join("; "),
        }
    }

    fn is_handle_alive(&self, handle: &Self::Handle) -> bool {
        !process_exited(handle.raw())
    }

    fn report_restore_failure(&self, client_id: u32, error: &str) {
        crate::logging::log!("renderer {client_id}: failed to restore priority/EcoQoS ({error})");
    }
}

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

    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    struct ProcessIdentity {
        pid: u32,
        started: u64,
    }

    #[derive(Clone)]
    struct MockProc {
        client_id: u32,
        state: ProcessPriorityState,
        alive: bool,
        fail_priority_restore: bool,
        fail_eco_restore: bool,
    }

    #[derive(Clone)]
    struct MockBackend {
        current: Arc<Mutex<HashMap<u32, ProcessIdentity>>>,
        processes: Arc<Mutex<HashMap<ProcessIdentity, MockProc>>>,
        log: Arc<Mutex<Vec<String>>>,
        failures: Arc<Mutex<Vec<(u32, String)>>>,
    }

    impl MockBackend {
        fn with(entries: impl IntoIterator<Item = (u32, ProcessPriorityState)>) -> Self {
            let mut current = HashMap::new();
            let mut processes = HashMap::new();
            for (client_id, state) in entries {
                let identity = ProcessIdentity {
                    pid: 1000 + client_id,
                    started: 100,
                };
                current.insert(client_id, identity);
                processes.insert(
                    identity,
                    MockProc {
                        client_id,
                        state,
                        alive: true,
                        fail_priority_restore: false,
                        fail_eco_restore: false,
                    },
                );
            }
            Self {
                current: Arc::new(Mutex::new(current)),
                processes: Arc::new(Mutex::new(processes)),
                log: Arc::new(Mutex::new(Vec::new())),
                failures: Arc::new(Mutex::new(Vec::new())),
            }
        }

        fn state(&self, client_id: u32) -> ProcessPriorityState {
            let identity = self.current.lock().unwrap()[&client_id];
            self.processes.lock().unwrap()[&identity].state
        }

        fn identity_of(&self, client_id: u32) -> ProcessIdentity {
            self.current.lock().unwrap()[&client_id]
        }

        fn state_of(&self, identity: ProcessIdentity) -> ProcessPriorityState {
            self.processes.lock().unwrap()[&identity].state
        }

        fn set_restore_failures_of(&self, identity: ProcessIdentity, priority: bool, eco: bool) {
            let mut procs = self.processes.lock().unwrap();
            let proc = procs.get_mut(&identity).unwrap();
            proc.fail_priority_restore = priority;
            proc.fail_eco_restore = eco;
        }

        fn events(&self) -> Vec<String> {
            self.log.lock().unwrap().clone()
        }

        fn failures(&self) -> Vec<(u32, String)> {
            self.failures.lock().unwrap().clone()
        }

        fn set_alive(&self, client_id: u32, alive: bool) {
            let identity = self.current.lock().unwrap()[&client_id];
            self.processes
                .lock()
                .unwrap()
                .get_mut(&identity)
                .unwrap()
                .alive = alive;
        }

        fn set_restore_failures(&self, client_id: u32, priority: bool, eco: bool) {
            let identity = self.current.lock().unwrap()[&client_id];
            let mut procs = self.processes.lock().unwrap();
            let proc = procs.get_mut(&identity).unwrap();
            proc.fail_priority_restore = priority;
            proc.fail_eco_restore = eco;
        }

        fn replace_process(
            &self,
            client_id: u32,
            new_pid: u32,
            new_started: u64,
            new_state: ProcessPriorityState,
            old_still_alive: bool,
        ) {
            let mut cur = self.current.lock().unwrap();
            let mut procs = self.processes.lock().unwrap();
            if let Some(old_id) = cur.get(&client_id).copied() {
                if let Some(old_proc) = procs.get_mut(&old_id) {
                    old_proc.alive = old_still_alive;
                }
            }
            let new_id = ProcessIdentity {
                pid: new_pid,
                started: new_started,
            };
            cur.insert(client_id, new_id);
            procs.insert(
                new_id,
                MockProc {
                    client_id,
                    state: new_state,
                    alive: true,
                    fail_priority_restore: false,
                    fail_eco_restore: false,
                },
            );
        }
    }

    impl PriorityBackend for MockBackend {
        type Handle = ProcessIdentity;

        fn acquire_boost(&self, client_id: u32) -> Option<Restorable<Self::Handle>> {
            let identity = self.current.lock().unwrap().get(&client_id).copied()?;
            let mut procs = self.processes.lock().unwrap();
            let proc = procs.get_mut(&identity)?;
            if !proc.alive {
                return None;
            }
            let (prev_priority, prev_eco_qos) = plan_boost(proc.state)?;
            if prev_priority.is_some() {
                proc.state.priority = Some(0x20);
            }
            if let Some(orig) = prev_eco_qos {
                proc.state.eco_qos = Some(lifted_eco_qos(orig));
            }
            self.log.lock().unwrap().push(format!(
                "boost:{client_id}:p={prev_priority:?}:e={prev_eco_qos:?}"
            ));
            Some(Restorable {
                handle: identity,
                prev_priority,
                prev_eco_qos,
            })
        }

        fn restore_boost(
            &self,
            mut saved: Restorable<Self::Handle>,
        ) -> RestoreResult<Self::Handle> {
            let mut procs = self.processes.lock().unwrap();
            let Some(proc) = procs.get_mut(&saved.handle) else {
                return RestoreResult::ProcessExited;
            };
            if !proc.alive {
                return RestoreResult::ProcessExited;
            }
            let mut errors = Vec::new();
            if let Some(prev) = saved.prev_priority {
                if proc.fail_priority_restore {
                    errors.push("SetPriorityClass failed".to_owned());
                } else {
                    proc.state.priority = Some(prev);
                    saved.prev_priority = None;
                }
            }
            if let Some(orig) = saved.prev_eco_qos {
                if proc.fail_eco_restore {
                    errors.push("SetProcessInformation failed".to_owned());
                } else {
                    proc.state.eco_qos = Some(orig);
                    saved.prev_eco_qos = None;
                }
            }
            if errors.is_empty() {
                self.log
                    .lock()
                    .unwrap()
                    .push(format!("restore:{}", proc.client_id));
                RestoreResult::Restored
            } else {
                RestoreResult::Failed {
                    saved,
                    error: errors.join("; "),
                }
            }
        }

        fn is_handle_alive(&self, handle: &Self::Handle) -> bool {
            self.processes
                .lock()
                .unwrap()
                .get(handle)
                .is_some_and(|p| p.alive)
        }

        fn report_restore_failure(&self, client_id: u32, error: &str) {
            self.failures
                .lock()
                .unwrap()
                .push((client_id, error.to_owned()));
        }
    }

    #[test]
    fn scoped_guard_restores_exact_state_on_exit_error_and_panic_with_zero_idle_memory() {
        let orig = ProcessPriorityState {
            priority: Some(PRIORITY_IDLE),
            eco_qos: Some(PowerThrottling {
                control_mask: THROTTLING_EXECUTION_SPEED | 4,
                state_mask: THROTTLING_EXECUTION_SPEED | 4,
            }),
        };
        let backend = MockBackend::with([(42, orig)]);
        let table = Arc::new(Mutex::new(BoostTable::new(backend.clone())));

        // Normal exit restores both priority and EcoQoS (preserving non-speed bits while boosted).
        {
            let _guard = ScopedGuard::acquire(&table, 42).unwrap();
            let lifted = backend.state(42);
            assert_eq!(lifted.priority, Some(0x20));
            assert_eq!(
                lifted.eco_qos,
                Some(PowerThrottling {
                    control_mask: THROTTLING_EXECUTION_SPEED | 4,
                    state_mask: 4,
                })
            );
        }
        assert_eq!(backend.state(42), orig);
        assert_eq!(table.lock().unwrap().active.capacity(), 0);

        // Early error return restores via RAII Drop.
        let run_err = || -> Result<(), &'static str> {
            let _guard = ScopedGuard::acquire(&table, 42).unwrap();
            assert_eq!(backend.state(42).priority, Some(0x20));
            Err("simulated failure")
        };
        assert_eq!(run_err(), Err("simulated failure"));
        assert_eq!(backend.state(42), orig);
        assert_eq!(table.lock().unwrap().active.capacity(), 0);

        // Panic while holding the guard still unwinds and restores exact state.
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _guard = ScopedGuard::acquire(&table, 42).unwrap();
            assert_eq!(backend.state(42).priority, Some(0x20));
            panic!("simulated panic");
        }));
        assert!(panicked.is_err());
        assert_eq!(backend.state(42), orig);
        assert_eq!(table.lock().unwrap().active.capacity(), 0);
    }

    #[test]
    fn eco_qos_is_saved_and_restored_verbatim_never_inferred_from_priority() {
        let idle_no_eco = ProcessPriorityState {
            priority: Some(PRIORITY_IDLE),
            eco_qos: Some(PowerThrottling {
                control_mask: 0,
                state_mask: 0,
            }),
        };
        let normal_with_eco = ProcessPriorityState {
            priority: Some(0x20),
            eco_qos: Some(PowerThrottling {
                control_mask: THROTTLING_EXECUTION_SPEED,
                state_mask: THROTTLING_EXECUTION_SPEED,
            }),
        };
        let idle_unknown_eco = ProcessPriorityState {
            priority: Some(PRIORITY_IDLE),
            eco_qos: None,
        };
        let already_normal = ProcessPriorityState {
            priority: Some(0x20),
            eco_qos: Some(PowerThrottling {
                control_mask: 0,
                state_mask: 0,
            }),
        };
        let backend = MockBackend::with([
            (1, idle_no_eco),
            (2, normal_with_eco),
            (3, idle_unknown_eco),
            (4, already_normal),
        ]);
        let table = Arc::new(Mutex::new(BoostTable::new(backend.clone())));

        // IDLE with EcoQoS off boosts/restores only priority and never turns EcoQoS on.
        {
            let _g = ScopedGuard::acquire(&table, 1).unwrap();
            assert_eq!(backend.state(1).priority, Some(0x20));
            assert_eq!(backend.state(1).eco_qos, idle_no_eco.eco_qos);
        }
        assert_eq!(backend.state(1), idle_no_eco);

        // NORMAL with EcoQoS on boosts/restores only EcoQoS without touching priority.
        {
            let _g = ScopedGuard::acquire(&table, 2).unwrap();
            assert_eq!(backend.state(2).priority, Some(0x20));
            assert_eq!(
                backend.state(2).eco_qos,
                Some(PowerThrottling {
                    control_mask: THROTTLING_EXECUTION_SPEED,
                    state_mask: 0,
                })
            );
        }
        assert_eq!(backend.state(2), normal_with_eco);

        // Unreadable EcoQoS leaves EcoQoS untouched while boosting/restoring priority.
        {
            let _g = ScopedGuard::acquire(&table, 3).unwrap();
            assert_eq!(backend.state(3).priority, Some(0x20));
            assert_eq!(backend.state(3).eco_qos, None);
        }
        assert_eq!(backend.state(3), idle_unknown_eco);

        // Already normal and unthrottled acquires no guard and touches nothing.
        assert!(ScopedGuard::acquire(&table, 4).is_none());
        assert_eq!(table.lock().unwrap().active.capacity(), 0);
    }

    #[test]
    fn overlapping_guards_refcount_and_restore_only_once_after_last_drop() {
        let orig = ProcessPriorityState {
            priority: Some(PRIORITY_BELOW_NORMAL),
            eco_qos: Some(PowerThrottling {
                control_mask: THROTTLING_EXECUTION_SPEED,
                state_mask: THROTTLING_EXECUTION_SPEED,
            }),
        };
        let backend = MockBackend::with([(7, orig)]);
        let table = Arc::new(Mutex::new(BoostTable::new(backend.clone())));
        let g1 = ScopedGuard::acquire(&table, 7).unwrap();
        let g2 = ScopedGuard::acquire(&table, 7).unwrap();
        assert_eq!(backend.events().len(), 1);
        drop(g1);
        assert_eq!(backend.events().len(), 1);
        assert_eq!(backend.state(7).priority, Some(0x20));
        drop(g2);
        assert_eq!(backend.events().len(), 2);
        assert_eq!(backend.state(7), orig);
        assert_eq!(table.lock().unwrap().active.capacity(), 0);
    }

    #[test]
    fn identity_verification_rejects_wrong_parent_reused_pid_or_client_mismatch() {
        let check = |u, p, s, c| is_verified_child(u, 500, p, 100, s, 1000, c, 9);
        assert!(check(Some(500), Some(100), Some(2000), Some(9)));
        // Wrong parent PID (e.g. PID reused by another browser instance).
        assert!(!check(Some(500), Some(101), Some(2000), Some(9)));
        // Missing parent PID.
        assert!(!check(Some(500), None, Some(2000), Some(9)));
        // Process started before this browser process (parent PID reuse).
        assert!(!check(Some(500), Some(100), Some(999), Some(9)));
        // Unique PID mismatch.
        assert!(!check(Some(501), Some(100), Some(2000), Some(9)));
        // Different renderer client ID.
        assert!(!check(Some(500), Some(100), Some(2000), Some(10)));
    }

    #[test]
    fn cancellation_releases_boost_immediately_before_guard_drops() {
        let orig = ProcessPriorityState {
            priority: Some(PRIORITY_IDLE),
            eco_qos: Some(PowerThrottling {
                control_mask: THROTTLING_EXECUTION_SPEED,
                state_mask: THROTTLING_EXECUTION_SPEED,
            }),
        };
        let backend = MockBackend::with([(42, orig)]);
        let table = Arc::new(Mutex::new(BoostTable::new(backend.clone())));

        let (op_id, cancel) = BoostTable::reserve(&table);
        let guard = ScopedGuard::acquire_reserved(&table, op_id, 42).unwrap();
        assert_eq!(backend.state(42).priority, Some(0x20));

        // Cloning and dropping a clone does not release the boost.
        let cloned = cancel.clone();
        drop(cloned);
        assert_eq!(backend.state(42).priority, Some(0x20));

        // Cancellation restores immediately while the worker guard is still alive.
        cancel.release();
        assert_eq!(backend.state(42), orig);
        {
            let t = table.lock().unwrap();
            assert_eq!(t.active.capacity(), 0);
            assert_eq!(t.leases.capacity(), 0);
            assert_eq!(t.pending.capacity(), 0);
        }
        assert_eq!(backend.events().len(), 2);

        // Repeat release and later guard drop are idempotent no-ops.
        cancel.release();
        drop(guard);
        assert_eq!(backend.events().len(), 2);
        assert_eq!(backend.state(42), orig);

        // Cancelling before acquire prevents boosting completely.
        let (op_early, cancel_early) = BoostTable::reserve(&table);
        cancel_early.release();
        assert!(ScopedGuard::acquire_reserved(&table, op_early, 42).is_none());
        assert_eq!(backend.events().len(), 2);
        assert_eq!(table.lock().unwrap().pending.capacity(), 0);

        // Cancelling one overlapping op keeps the other op's boost active until it ends.
        let (op_a, cancel_a) = BoostTable::reserve(&table);
        let (op_b, cancel_b) = BoostTable::reserve(&table);
        let guard_a = ScopedGuard::acquire_reserved(&table, op_a, 42).unwrap();
        let guard_b = ScopedGuard::acquire_reserved(&table, op_b, 42).unwrap();
        cancel_a.release();
        assert_eq!(backend.state(42).priority, Some(0x20));
        drop(guard_a);
        assert_eq!(backend.state(42).priority, Some(0x20));
        cancel_b.release();
        assert_eq!(backend.state(42), orig);
        drop(guard_b);
        assert_eq!(table.lock().unwrap().active.capacity(), 0);
    }

    #[test]
    fn restore_failure_distinguishes_live_renderer_from_exited_renderer() {
        let orig_eco = PowerThrottling {
            control_mask: THROTTLING_EXECUTION_SPEED,
            state_mask: THROTTLING_EXECUTION_SPEED,
        };
        let orig = ProcessPriorityState {
            priority: Some(PRIORITY_IDLE),
            eco_qos: Some(orig_eco),
        };
        let backend = MockBackend::with([(50, orig), (60, orig), (61, orig)]);
        let table = Arc::new(Mutex::new(BoostTable::new(backend.clone())));

        // Already-exited renderer: restore failure is ignored cleanly with no retained state.
        {
            let _g = ScopedGuard::acquire(&table, 50).unwrap();
            backend.set_alive(50, false);
        }
        assert!(backend.failures().is_empty());
        {
            let t = table.lock().unwrap();
            assert_eq!(t.failed_restores.capacity(), 0);
            assert_eq!(t.active.capacity(), 0);
        }

        // Live renderer full failure: failure is reported and original baseline is preserved.
        {
            let _g = ScopedGuard::acquire(&table, 60).unwrap();
            backend.set_restore_failures(60, true, true);
        }
        assert_eq!(backend.failures().len(), 1);
        assert_eq!(backend.failures()[0].0, 60);
        assert!(backend.failures()[0].1.contains("SetPriorityClass"));
        assert!(backend.failures()[0].1.contains("SetProcessInformation"));
        assert_eq!(backend.state(60).priority, Some(0x20));
        {
            let t = table.lock().unwrap();
            let saved = &t.failed_restores[&60];
            assert_eq!(saved.prev_priority, Some(PRIORITY_IDLE));
            assert_eq!(saved.prev_eco_qos, Some(orig_eco));
        }
        // While restoration still fails, acquire retries restore first, retains the entry, and
        // skips acquiring a new boost.
        assert!(ScopedGuard::acquire(&table, 60).is_none());
        assert_eq!(backend.failures().len(), 2);
        {
            let t = table.lock().unwrap();
            let saved = &t.failed_restores[&60];
            assert_eq!(saved.prev_priority, Some(PRIORITY_IDLE));
            assert_eq!(saved.prev_eco_qos, Some(orig_eco));
        }
        // Once restoration succeeds, retry-first clears the entry and the new operation boosts and
        // restores the exact original baseline cleanly.
        backend.set_restore_failures(60, false, false);
        {
            let _g = ScopedGuard::acquire(&table, 60).unwrap();
            assert_eq!(backend.state(60).priority, Some(0x20));
        }
        assert_eq!(backend.state(60), orig);
        {
            let t = table.lock().unwrap();
            assert_eq!(t.failed_restores.capacity(), 0);
            assert_eq!(t.active.capacity(), 0);
        }

        // Live renderer partial failure: only the failed EcoQoS baseline is retained and retried.
        {
            let _g = ScopedGuard::acquire(&table, 61).unwrap();
            backend.set_restore_failures(61, false, true);
        }
        assert_eq!(backend.failures().len(), 3);
        assert_eq!(backend.failures()[2].0, 61);
        assert_eq!(backend.state(61).priority, Some(PRIORITY_IDLE));
        assert_eq!(
            backend.state(61).eco_qos,
            Some(PowerThrottling {
                control_mask: THROTTLING_EXECUTION_SPEED,
                state_mask: 0,
            })
        );
        {
            let t = table.lock().unwrap();
            let saved = &t.failed_restores[&61];
            assert_eq!(saved.prev_priority, None);
            assert_eq!(saved.prev_eco_qos, Some(orig_eco));
        }
        // Retrying while EcoQoS restore still fails skips re-boosting priority and keeps EcoQoS.
        assert!(ScopedGuard::acquire(&table, 61).is_none());
        assert_eq!(backend.state(61).priority, Some(PRIORITY_IDLE));
        backend.set_restore_failures(61, false, false);
        {
            let _g = ScopedGuard::acquire(&table, 61).unwrap();
            assert_eq!(backend.state(61).priority, Some(0x20));
        }
        assert_eq!(backend.state(61), orig);
        {
            let t = table.lock().unwrap();
            assert_eq!(t.failed_restores.capacity(), 0);
            assert_eq!(t.active.capacity(), 0);
        }
    }

    #[test]
    fn failed_restore_state_never_transfers_to_a_replacement_process() {
        let old_state = ProcessPriorityState {
            priority: Some(PRIORITY_IDLE),
            eco_qos: Some(PowerThrottling {
                control_mask: THROTTLING_EXECUTION_SPEED,
                state_mask: THROTTLING_EXECUTION_SPEED,
            }),
        };
        let new_state = ProcessPriorityState {
            priority: Some(PRIORITY_BELOW_NORMAL),
            eco_qos: Some(PowerThrottling {
                control_mask: 0,
                state_mask: 0,
            }),
        };
        let backend = MockBackend::with([(70, old_state), (71, old_state), (72, old_state)]);
        let table = Arc::new(Mutex::new(BoostTable::new(backend.clone())));

        // Case 1: old process exited and was replaced by a new PID.
        {
            let _g = ScopedGuard::acquire(&table, 70).unwrap();
            backend.set_restore_failures(70, true, true);
        }
        backend.replace_process(70, 2070, 200, new_state, false);
        {
            let _g = ScopedGuard::acquire(&table, 70).unwrap();
            assert_eq!(backend.state(70).priority, Some(0x20));
            assert_eq!(backend.state(70).eco_qos, new_state.eco_qos);
        }
        assert_eq!(backend.state(70), new_state);

        // Case 2: old process is still alive and fails to restore when replaced by a new PID.
        // Its pending entry (with any remaining unrestored fields) is retained, the replacement
        // is not boosted, and a subsequent recovery restores the original process cleanly.
        let old_71 = backend.identity_of(71);
        {
            let _g = ScopedGuard::acquire(&table, 71).unwrap();
            backend.set_restore_failures(71, true, true);
        }
        backend.replace_process(71, 2071, 200, new_state, true);
        // Allow priority to restore while EcoQoS still fails to verify partial-field retention.
        backend.set_restore_failures_of(old_71, false, true);
        assert!(ScopedGuard::acquire(&table, 71).is_none());
        assert_eq!(backend.state(71), new_state);
        assert_eq!(backend.state_of(old_71).priority, Some(PRIORITY_IDLE));
        {
            let t = table.lock().unwrap();
            let saved = &t.failed_restores[&71];
            assert_eq!(saved.handle, old_71);
            assert_eq!(saved.prev_priority, None);
            assert_eq!(saved.prev_eco_qos, old_state.eco_qos);
        }
        // Once the original process can finish restoring, recovery clears it and boosts the new one.
        backend.set_restore_failures_of(old_71, false, false);
        {
            let _g = ScopedGuard::acquire(&table, 71).unwrap();
            assert_eq!(backend.state_of(old_71), old_state);
            assert_eq!(backend.state(71).priority, Some(0x20));
            assert_eq!(backend.state(71).eco_qos, new_state.eco_qos);
        }
        assert_eq!(backend.state(71), new_state);

        // Case 3: PID reused with a different creation timestamp restores the old live process
        // and never transfers its saved state to the replacement.
        let old_72 = backend.identity_of(72);
        {
            let _g = ScopedGuard::acquire(&table, 72).unwrap();
            backend.set_restore_failures(72, true, true);
        }
        backend.replace_process(72, 1072, 200, new_state, true);
        backend.set_restore_failures_of(old_72, false, false);
        {
            let _g = ScopedGuard::acquire(&table, 72).unwrap();
            assert_eq!(backend.state_of(old_72), old_state);
            assert_eq!(backend.state(72).priority, Some(0x20));
            assert_eq!(backend.state(72).eco_qos, new_state.eco_qos);
        }
        assert_eq!(backend.state(72), new_state);
        {
            let t = table.lock().unwrap();
            assert_eq!(t.failed_restores.capacity(), 0);
            assert_eq!(t.active.capacity(), 0);
        }
    }

    #[test]
    fn failed_restore_cap_prunes_exited_and_refuses_new_boosts_without_evicting_live_entries() {
        let orig = ProcessPriorityState {
            priority: Some(PRIORITY_IDLE),
            eco_qos: Some(PowerThrottling {
                control_mask: THROTTLING_EXECUTION_SPEED,
                state_mask: THROTTLING_EXECUTION_SPEED,
            }),
        };
        let total = (MAX_FAILED_RESTORES + 2) as u32;
        let backend = MockBackend::with((1..=total).map(|id| (id, orig)));
        let table = Arc::new(Mutex::new(BoostTable::new(backend.clone())));

        // Fill all MAX_FAILED_RESTORES slots with live renderers whose restore fails.
        for id in 1..=(MAX_FAILED_RESTORES as u32) {
            let _g = ScopedGuard::acquire(&table, id).unwrap();
            backend.set_restore_failures(id, true, true);
        }
        assert_eq!(
            table.lock().unwrap().failed_restores.len(),
            MAX_FAILED_RESTORES
        );

        // Next client boost is refused explicitly instead of evicting any live pending entry.
        let overflow_id = (MAX_FAILED_RESTORES + 1) as u32;
        assert!(ScopedGuard::acquire(&table, overflow_id).is_none());
        assert_eq!(backend.state(overflow_id), orig);
        {
            let t = table.lock().unwrap();
            assert_eq!(t.failed_restores.len(), MAX_FAILED_RESTORES);
            for id in 1..=(MAX_FAILED_RESTORES as u32) {
                assert!(t.failed_restores.contains_key(&id));
            }
        }
        assert!(backend
            .failures()
            .iter()
            .any(|(id, msg)| *id == overflow_id && msg.contains("capacity exhausted")));

        // Once an occupied failed-restore renderer exits, pruning frees capacity without eviction.
        backend.set_alive(1, false);
        {
            let _g = ScopedGuard::acquire(&table, overflow_id).unwrap();
            assert_eq!(backend.state(overflow_id).priority, Some(0x20));
        }
        assert_eq!(backend.state(overflow_id), orig);
        {
            let t = table.lock().unwrap();
            assert_eq!(t.failed_restores.len(), MAX_FAILED_RESTORES - 1);
            assert!(!t.failed_restores.contains_key(&1));
            for id in 2..=(MAX_FAILED_RESTORES as u32) {
                assert!(t.failed_restores.contains_key(&id));
            }
        }
    }

    #[test]
    fn pid_cache_reuses_verified_entry_and_invalidates_on_exit_or_reuse() {
        let cache = PidCache::new();
        let mut scans = 0usize;
        let mut live = CachedRenderer {
            pid: 4001,
            started: 10_000,
        };

        // Cold lookup triggers a single scan and caches (pid, started).
        let first = cache.resolve(
            7,
            |_| panic!("cold cache should not attempt fast path"),
            |_| {
                scans += 1;
                Some((live.pid, live))
            },
        );
        assert_eq!(first, Some(4001));
        assert_eq!(scans, 1);

        // Warm lookup hits the cache without running the process snapshot scan.
        let warm = cache.resolve(
            7,
            |entry| (entry == live).then_some(entry.pid),
            |_| {
                scans += 1;
                None
            },
        );
        assert_eq!(warm, Some(4001));
        assert_eq!(scans, 1);

        // PID reuse or process replacement invalidates the stale entry and rescans.
        live = CachedRenderer {
            pid: 4001,
            started: 20_000,
        };
        let refreshed = cache.resolve(
            7,
            |entry| (entry == live).then_some(entry.pid),
            |_| {
                scans += 1;
                Some((live.pid, live))
            },
        );
        assert_eq!(refreshed, Some(4001));
        assert_eq!(scans, 2);

        // Once the process exits and is gone, cache invalidates and returns None with zero capacity.
        let gone = cache.resolve(
            7,
            |_| None,
            |_| {
                scans += 1;
                None::<(u32, CachedRenderer)>
            },
        );
        assert_eq!(gone, None);
        assert_eq!(scans, 3);
        assert_eq!(cache.entries.lock().unwrap().capacity(), 0);
    }
}
