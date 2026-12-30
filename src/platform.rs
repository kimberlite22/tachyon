//! Process- and OS-level helpers: DPAPI/keychain, system memory, single instance, app identity,
//! file-open dialogs, and clipboard. (Window glue lives in `win`.)

use std::path::PathBuf;

use crate::win::NativeWindow;

#[derive(Clone, Copy, Debug, Default)]
pub struct SystemMemory {
    pub free_bytes: u64,
    pub total_bytes: u64,
}

#[cfg(windows)]
pub use imp::{is_windows_11, os_build, pc_allowed, set_pc_allowed};

pub use imp::{
    acquire_single_instance, copy_secret_to_clipboard, ctrl_down, dpapi_protect, dpapi_unprotect,
    end_process, external_app_name, is_default_browser, make_default_browser, open_csv_dialog,
    open_external, os_version, refresh_browser_registration, set_dark_menus, show_error,
    system_memory,
};

#[cfg(windows)]
pub use imp::{create_singleton_window, destroy_singleton_window, save_file_dialog};

pub use imp::open_file_dialog;

#[cfg(windows)]
pub(crate) use imp::set_reg_string;
pub(crate) use imp::shell_launch;
#[cfg(target_os = "macos")]
pub(crate) use imp::spawn_reaped;

pub use imp::game_running;

/// The Roblox players and launcher that Desk also refuses to disturb, by executable name.
pub fn is_game_process(name: &str) -> bool {
    let stem = name
        .len()
        .checked_sub(4)
        .filter(|&i| name.is_char_boundary(i) && name[i..].eq_ignore_ascii_case(".exe"))
        .map_or(name, |i| &name[..i]);
    [
        "RobloxPlayerBeta",
        "RobloxPlayerLauncher",
        "RobloxPlayer",
        "Windows10Universal",
    ]
    .iter()
    .any(|game| stem.eq_ignore_ascii_case(game))
}

#[cfg(windows)]
mod imp {
    use super::*;
    use std::cell::{Cell, RefCell};

    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, WPARAM,
    };
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    use windows::Win32::System::DataExchange::COPYDATASTRUCT;
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL};
    use windows::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId, MessageBoxW,
        SendMessageTimeoutW, MB_ICONERROR, MB_OK, MB_SETFOREGROUND, SMTO_ABORTIFHUNG, WM_COPYDATA,
    };

    /// Added to the lock and window names, so each data folder has its own browser. Set by
    /// [`acquire_single_instance`], which runs first.
    static INSTANCE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

    /// The hidden window a second launch finds the running instance by.
    fn singleton_class() -> HSTRING {
        let instance = INSTANCE.get().map_or("", String::as_str);
        HSTRING::from(format!("Tachyon_Singleton{instance}"))
    }

    /// Nothing for the installed data folder, which keeps the names older builds use.
    pub(super) fn instance_suffix(
        root: &std::path::Path,
        installed: Option<&std::path::Path>,
    ) -> String {
        use sha2::{Digest, Sha256};
        // Two spellings of one folder must share a browser: Chromium allows one per profile.
        let key = |path: &std::path::Path| {
            let full = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
            full.to_string_lossy().to_lowercase()
        };
        let root = key(root);
        if installed.is_some_and(|installed| key(installed) == root) {
            return String::new();
        }
        let digest = Sha256::digest(root.as_bytes());
        digest[..8]
            .iter()
            .fold(String::from("_"), |name, byte| format!("{name}{byte:02x}"))
    }

    const WM_COPYDATA_OPEN_URL: usize = 0x4C42; // 'LB'

    /// Copies a DPAPI result out and frees it.
    ///
    /// # Safety
    /// `output` must come from a successful DPAPI call and must not be used again.
    unsafe fn take_dpapi_output(output: CRYPT_INTEGER_BLOB) -> Option<Vec<u8>> {
        use windows::Win32::Foundation::{LocalFree, HLOCAL};
        if output.pbData.is_null() {
            return None;
        }
        unsafe {
            let data = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            let _ = LocalFree(Some(HLOCAL(output.pbData.cast())));
            Some(data)
        }
    }

    pub fn dpapi_protect(plain: &[u8]) -> Option<Vec<u8>> {
        unsafe {
            let input = CRYPT_INTEGER_BLOB {
                cbData: plain.len() as u32,
                pbData: plain.as_ptr() as *mut u8,
            };
            let mut output = CRYPT_INTEGER_BLOB::default();
            CryptProtectData(
                &input,
                None,
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut output,
            )
            .ok()?;
            take_dpapi_output(output)
        }
    }

    pub fn dpapi_unprotect(blob: &[u8]) -> Option<Vec<u8>> {
        unsafe {
            let input = CRYPT_INTEGER_BLOB {
                cbData: blob.len() as u32,
                pbData: blob.as_ptr() as *mut u8,
            };
            let mut output = CRYPT_INTEGER_BLOB::default();
            CryptUnprotectData(&input, None, None, None, None, 0, &mut output).ok()?;
            take_dpapi_output(output)
        }
    }

    /// One snapshot of every process in every Windows session, taken only when asked.
    /// `None` when Windows refuses the snapshot.
    pub fn game_running() -> Option<bool> {
        use windows::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };
        unsafe {
            let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
            let mut entry = PROCESSENTRY32W {
                dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
                ..Default::default()
            };
            let mut found = Process32FirstW(snapshot, &mut entry)
                .is_ok()
                .then_some(false);
            while found == Some(false) {
                let name = &entry.szExeFile;
                let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
                if is_game_process(&String::from_utf16_lossy(&name[..len])) {
                    found = Some(true);
                } else if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
            let _ = CloseHandle(snapshot);
            found
        }
    }

    pub fn system_memory() -> SystemMemory {
        unsafe {
            let mut status = MEMORYSTATUSEX {
                dwLength: std::mem::size_of::<MEMORYSTATUSEX>() as u32,
                ..Default::default()
            };
            if GlobalMemoryStatusEx(&mut status).is_ok() {
                SystemMemory {
                    free_bytes: status.ullAvailPhys,
                    total_bytes: status.ullTotalPhys,
                }
            } else {
                SystemMemory::default()
            }
        }
    }

    const URL_PROGID: &str = "TachyonURL";
    /// ProgID of the files Tachyon opens: web pages, PDFs, and the images browsers show.
    const FILE_PROGID: &str = "TachyonHTML";
    /// The file types Chrome registers, so everything a browser opens can move to Tachyon.
    const FILE_TYPES: [&str; 8] = [
        ".htm", ".html", ".pdf", ".shtml", ".svg", ".webp", ".xht", ".xhtml",
    ];
    const CLIENT_KEY: &str = r"Software\Clients\StartMenuInternet\Tachyon";

    /// Writes a string under HKCU; an empty `name` is the key's default value.
    pub(crate) fn set_reg_string(subkey: &str, name: &str, value: &str) -> Result<(), String> {
        use windows::Win32::System::Registry::{RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ};
        let data: Vec<u16> = value.encode_utf16().chain([0]).collect();
        let name = (!name.is_empty()).then(|| HSTRING::from(name));
        let err = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                &HSTRING::from(subkey),
                name.as_ref().map_or(PCWSTR::null(), |n| PCWSTR(n.as_ptr())),
                REG_SZ.0,
                Some(data.as_ptr().cast()),
                (data.len() * 2) as u32,
            )
        };
        err.ok()
            .map_err(|e| format!(r"HKCU\{subkey}: {}", e.message()))
    }

    // Shared only with the local Desk companion. Keep these out of imported
    // profiles and ordinary settings saves, which must never grant PC access.
    const PC_PERMISSIONS: &str = r"Software\Tachyon\PcPermissions";

    fn is_pc_mode(mode: &str) -> bool {
        matches!(mode, "observe" | "guide" | "steer")
    }

    pub fn pc_allowed(mode: &str) -> bool {
        use windows::Win32::System::Registry::HKEY_CURRENT_USER;
        is_pc_mode(mode) && reg_value(HKEY_CURRENT_USER, PC_PERMISSIONS, mode) == "Always"
    }

    pub fn set_pc_allowed(mode: &str, enabled: bool) -> Result<(), String> {
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION};
        if !is_pc_mode(mode) {
            return Err("Unknown PC permission".into());
        }
        if !enabled {
            return set_reg_string(PC_PERMISSIONS, mode, "Ask");
        }
        // Never allow an agent steering the browser or a remote Desk session
        // to use Settings to grant itself more access. Keep the handle open
        // across the write so a new request cannot race this change.
        if unsafe { GetSystemMetrics(SM_REMOTESESSION) } != 0 {
            return Err("Change permissions on your PC".into());
        }
        let name = HSTRING::from(r"Local\TachyonDesk-PC");
        let handle = unsafe { CreateMutexW(None, false, &name) }
            .map_err(|_| "Could not check PC access".to_string())?;
        let result =
            if unsafe { windows::Win32::Foundation::GetLastError() } == ERROR_ALREADY_EXISTS {
                Err("Stop PC sharing before allowing more access".into())
            } else {
                set_reg_string(PC_PERMISSIONS, mode, "Always")
            };
        unsafe {
            let _ = CloseHandle(handle);
        }
        result
    }

    fn open_command(exe: &std::path::Path) -> String {
        format!("\"{}\" \"%1\"", exe.display())
    }

    /// Every HKCU value that registers `exe` as a browser for web links and web files.
    fn registration(exe: &std::path::Path) -> Vec<(String, &'static str, String)> {
        let open = open_command(exe);
        let icon = format!("\"{}\",0", exe.display());
        let caps = format!(r"{CLIENT_KEY}\Capabilities");
        let mut values = Vec::new();
        for (progid, description) in [
            (URL_PROGID, "Tachyon URL"),
            (FILE_PROGID, "Tachyon Document"),
        ] {
            let key = format!(r"Software\Classes\{progid}");
            values.push((format!(r"{key}\DefaultIcon"), "", icon.clone()));
            values.push((format!(r"{key}\shell\open\command"), "", open.clone()));
            values.push((key, "", description.to_string()));
        }
        values.push((
            format!(r"Software\Classes\{URL_PROGID}"),
            "URL Protocol",
            String::new(),
        ));
        values.extend([
            (CLIENT_KEY.to_string(), "", "Tachyon".to_string()),
            (format!(r"{CLIENT_KEY}\DefaultIcon"), "", icon.clone()),
            (
                format!(r"{CLIENT_KEY}\shell\open\command"),
                "",
                format!("\"{}\"", exe.display()),
            ),
            (caps.clone(), "ApplicationName", "Tachyon".into()),
            (caps.clone(), "ApplicationDescription", "Tachyon".into()),
            (caps.clone(), "ApplicationIcon", icon),
            (
                format!(r"{caps}\StartMenu"),
                "StartMenuInternet",
                "Tachyon".into(),
            ),
        ]);
        for scheme in ["http", "https"] {
            values.push((
                format!(r"{caps}\URLAssociations"),
                scheme,
                URL_PROGID.into(),
            ));
        }
        for ext in FILE_TYPES {
            values.push((format!(r"{caps}\FileAssociations"), ext, FILE_PROGID.into()));
            // Offered under "Open with" too, whichever app is the default.
            values.push((
                format!(r"Software\Classes\{ext}\OpenWithProgids"),
                FILE_PROGID,
                String::new(),
            ));
        }
        values.push((r"Software\RegisteredApplications".into(), "Tachyon", caps));
        values
    }

    /// Writes the registration values that differ; true when any did.
    fn write_registration(exe: &std::path::Path) -> Result<bool, String> {
        use windows::Win32::System::Registry::HKEY_CURRENT_USER;
        let mut changed = false;
        for (key, name, value) in registration(exe) {
            if reg_string(HKEY_CURRENT_USER, &key, name).as_deref() != Some(value.as_str()) {
                set_reg_string(&key, name, &value)?;
                changed = true;
            }
        }
        if changed {
            unsafe {
                use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_ASSOCCHANGED, SHCNF_IDLIST};
                SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None);
            }
        }
        Ok(changed)
    }

    /// Brings an earlier "Make default" up to date with this build, such as file types it adds.
    /// Only when Windows already starts this very exe for web links, so a copy run from elsewhere
    /// (a test build) never takes the registration over.
    pub fn refresh_browser_registration(exe: &std::path::Path) -> Result<bool, String> {
        use windows::Win32::System::Registry::HKEY_CURRENT_USER;
        let command = format!(r"Software\Classes\{URL_PROGID}\shell\open\command");
        let registered = reg_string(HKEY_CURRENT_USER, &command, "").unwrap_or_default();
        if !registered.eq_ignore_ascii_case(&open_command(exe)) {
            return Ok(false);
        }
        write_registration(exe)
    }

    /// Friendly OS handler app name for a custom URL protocol, if Windows reports one.
    pub fn external_app_name(scheme: &str) -> Option<String> {
        use windows::Win32::UI::Shell::{ASSOCF_IS_PROTOCOL, ASSOCSTR_FRIENDLYAPPNAME};
        if crate::external_protocol::validate_external_scheme(scheme).is_err() {
            return None;
        }
        let raw = assoc_string(scheme, ASSOCF_IS_PROTOCOL, ASSOCSTR_FRIENDLYAPPNAME)?;
        crate::external_protocol::clean_app_name(&raw, scheme)
    }

    /// Opens a file, folder or URL with the app Windows has for it.
    pub(crate) fn shell_launch(target: &std::ffi::OsStr) -> Result<(), String> {
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let result = unsafe {
            ShellExecuteW(
                None,
                &HSTRING::from("open"),
                &HSTRING::from(target),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        // ShellExecuteW reports success as any value above 32.
        let code = result.0 as isize;
        if code > 32 {
            Ok(())
        } else {
            Err(format!("OS returned error code {code}"))
        }
    }

    /// Launches a validated external protocol URL via the registered OS handler.
    pub fn open_external(url: &str) -> Result<(), String> {
        let validated =
            crate::external_protocol::validate_external_url(url).map_err(|e| e.to_string())?;
        shell_launch(validated.url.as_str().as_ref())
    }

    pub fn make_default_browser(exe: &std::path::Path) -> Result<(), String> {
        write_registration(exe)?;
        shell_launch("ms-settings:defaultapps?registeredAppUser=Tachyon".as_ref())
            .map_err(|e| format!("could not open Windows' Default apps: {e}"))
    }

    fn reg_value(root: windows::Win32::System::Registry::HKEY, subkey: &str, name: &str) -> String {
        reg_string(root, subkey, name).unwrap_or_default()
    }

    /// A string or DWORD value as text, or `None` when it is missing.
    fn reg_string(
        root: windows::Win32::System::Registry::HKEY,
        subkey: &str,
        name: &str,
    ) -> Option<String> {
        use windows::Win32::System::Registry::{
            RegGetValueW, REG_DWORD, REG_VALUE_TYPE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
        };
        let mut buf = [0u16; 1024];
        let mut len = std::mem::size_of_val(&buf) as u32;
        let mut kind = REG_VALUE_TYPE::default();
        let err = unsafe {
            RegGetValueW(
                root,
                &HSTRING::from(subkey),
                &HSTRING::from(name),
                RRF_RT_REG_SZ | RRF_RT_REG_DWORD,
                Some(&mut kind),
                Some(buf.as_mut_ptr().cast()),
                Some(&mut len),
            )
        };
        if err.is_err() {
            None
        } else if kind == REG_DWORD {
            Some((buf[0] as u32 | (buf[1] as u32) << 16).to_string())
        } else {
            Some(String::from_utf16_lossy(
                &buf[..(len as usize / 2).saturating_sub(1).min(buf.len())],
            ))
        }
    }

    /// Whether Windows opens web links and web pages with Tachyon. Asks Windows itself: newer
    /// Windows 11 builds keep the choice in `UserChoiceLatest`, so the older `UserChoice` key can
    /// still name the previous browser.
    pub fn is_default_browser() -> bool {
        use windows::Win32::UI::Shell::{ASSOCF_IS_PROTOCOL, ASSOCF_NONE, ASSOCSTR_PROGID};
        assoc_string("https", ASSOCF_IS_PROTOCOL, ASSOCSTR_PROGID).as_deref() == Some(URL_PROGID)
            && assoc_string(".html", ASSOCF_NONE, ASSOCSTR_PROGID).as_deref() == Some(FILE_PROGID)
    }

    /// What Windows has registered for a link scheme or file extension.
    fn assoc_string(
        assoc: &str,
        flags: windows::Win32::UI::Shell::ASSOCF,
        wanted: windows::Win32::UI::Shell::ASSOCSTR,
    ) -> Option<String> {
        use windows::Win32::UI::Shell::AssocQueryStringW;
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        let hr = unsafe {
            AssocQueryStringW(
                flags,
                wanted,
                &HSTRING::from(assoc),
                PCWSTR::null(),
                Some(windows::core::PWSTR(buf.as_mut_ptr())),
                &mut len,
            )
        };
        // `len` counts the closing null.
        hr.is_ok().then(|| {
            String::from_utf16_lossy(&buf[..(len as usize).saturating_sub(1).min(buf.len())])
        })
    }

    const WINDOWS_VERSION: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";

    pub fn is_windows_11(build: u32) -> bool {
        build >= 22000
    }

    /// Windows' build number; see [`is_windows_11`].
    pub fn os_build() -> Option<u32> {
        use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
        reg_value(HKEY_LOCAL_MACHINE, WINDOWS_VERSION, "CurrentBuild")
            .parse()
            .ok()
    }

    pub fn os_version() -> String {
        use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
        let get = |name| reg_value(HKEY_LOCAL_MACHINE, WINDOWS_VERSION, name);
        let build = get("CurrentBuild");
        let mut product = get("ProductName");
        if build.parse::<u32>().is_ok_and(is_windows_11) {
            product = product.replacen("Windows 10", "Windows 11", 1);
        }
        format!(
            "{product} {}, build {build}.{}",
            get("DisplayVersion"),
            get("UBR")
        )
    }

    pub struct SingleInstance {
        _handle: HANDLE,
    }

    impl Drop for SingleInstance {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self._handle);
            }
        }
    }

    /// `Ok(None)` when another Tachyon runs on `root` and took `url_to_open`. One that is still starting
    /// gets a few seconds to make its window, and one that is closing a few seconds to go; one
    /// that does neither is an error rather than a wait without end.
    pub fn acquire_single_instance(
        root: &std::path::Path,
        url_to_open: Option<&str>,
    ) -> Result<Option<SingleInstance>, String> {
        const TRIES: u32 = 50;
        const STEP: std::time::Duration = std::time::Duration::from_millis(100);
        let instance = INSTANCE
            .get_or_init(|| instance_suffix(root, crate::paths::installed_data_root().as_deref()));
        let name = HSTRING::from(format!("Local\\Tachyon_SingleInstance{instance}"));
        for _ in 0..TRIES {
            unsafe {
                let handle = CreateMutexW(None, true, &name)
                    .map_err(|e| format!("cannot lock the browser instance: {e}"))?;
                if windows::Win32::Foundation::GetLastError() != ERROR_ALREADY_EXISTS {
                    return Ok(Some(SingleInstance { _handle: handle }));
                }
                let _ = CloseHandle(handle);
                if let Ok(hwnd) = FindWindowW(&singleton_class(), PCWSTR::null()) {
                    return send_to_existing(hwnd, url_to_open).map(|()| None);
                }
            }
            std::thread::sleep(STEP);
        }
        Err(format!(
            "the running Tachyon made no window within {} s",
            (STEP * TRIES).as_secs()
        ))
    }

    /// Hands `url` to the running Tachyon's window.
    fn send_to_existing(hwnd: HWND, url: Option<&str>) -> Result<(), String> {
        unsafe {
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let _ = AllowSetForegroundWindow(pid);
            let bytes = url.unwrap_or("").as_bytes();
            let cds = COPYDATASTRUCT {
                dwData: WM_COPYDATA_OPEN_URL,
                cbData: bytes.len() as u32,
                lpData: bytes.as_ptr() as *mut _,
            };
            let answered = SendMessageTimeoutW(
                hwnd,
                WM_COPYDATA,
                WPARAM(0),
                LPARAM(&cds as *const _ as isize),
                SMTO_ABORTIFHUNG,
                10_000,
                None,
            );
            if answered.0 == 0 {
                return Err(format!(
                    "the running Tachyon did not answer: {}",
                    windows::core::Error::from_thread()
                ));
            }
        }
        Ok(())
    }

    /// For a failure before or after any browser window exists, when nothing else can be seen.
    pub fn show_error(text: &str) {
        unsafe {
            MessageBoxW(
                None,
                &HSTRING::from(text),
                windows::core::w!("Tachyon"),
                MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
            );
        }
    }

    thread_local! {
        static MENUS_DARK: Cell<bool> = const { Cell::new(false) };
    }

    pub fn set_dark_menus(dark: bool) {
        use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
        if MENUS_DARK.replace(dark) == dark {
            return;
        }
        unsafe {
            let Ok(uxtheme) = LoadLibraryW(windows::core::w!("uxtheme.dll")) else {
                return;
            };
            let ordinal = |n: usize| {
                GetProcAddress(
                    uxtheme,
                    windows::core::PCSTR(std::ptr::without_provenance(n)),
                )
            };
            if let (Some(set_mode), Some(flush)) = (ordinal(135), ordinal(136)) {
                let set_mode: unsafe extern "system" fn(i32) -> i32 = std::mem::transmute(set_mode);
                let flush: unsafe extern "system" fn() = std::mem::transmute(flush);
                set_mode(if dark { 2 } else { 0 });
                flush();
            }
        }
    }

    pub fn ctrl_down() -> bool {
        unsafe { GetKeyState(VK_CONTROL.0 as i32) < 0 }
    }

    /// Remembers the last folder chosen in the Save As dialog for this process.
    static LAST_SAVE_DIR: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);

    /// Shows the native Windows Save As dialog (Common Item Dialog). Call from a worker thread
    /// so the browser UI thread keeps running.
    pub fn save_file_dialog(
        owner: isize,
        initial_dir: PathBuf,
        suggested_name: String,
    ) -> Option<PathBuf> {
        use std::os::windows::ffi::OsStrExt;
        use windows::core::{PCWSTR, PWSTR};
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
            COINIT_APARTMENTTHREADED,
        };
        use windows::Win32::UI::Shell::{
            FileSaveDialog, IFileSaveDialog, IShellItem, SHCreateItemFromParsingName,
            FOS_FORCEFILESYSTEM, FOS_NOCHANGEDIR, FOS_OVERWRITEPROMPT, SIGDN_FILESYSPATH,
        };
        use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, GA_ROOT};

        let folder = LAST_SAVE_DIR
            .lock()
            .ok()
            .and_then(|g| g.clone())
            .filter(|p| p.is_dir())
            .unwrap_or(initial_dir);

        unsafe {
            let uninit = CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok();
            let result = (|| -> Option<PathBuf> {
                let dialog: IFileSaveDialog =
                    CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?;
                let opts = dialog.GetOptions().ok()?;
                let _ = dialog
                    .SetOptions(opts | FOS_OVERWRITEPROMPT | FOS_FORCEFILESYSTEM | FOS_NOCHANGEDIR);
                let wide_dir: Vec<u16> = folder
                    .as_os_str()
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect();
                if let Ok(item) =
                    SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide_dir.as_ptr()), None)
                {
                    let _ = dialog.SetFolder(&item);
                }
                let wide_name: Vec<u16> = suggested_name
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                let _ = dialog.SetFileName(PCWSTR(wide_name.as_ptr()));
                let hwnd = (owner != 0).then(|| {
                    let raw = HWND(owner as *mut _);
                    let root = GetAncestor(raw, GA_ROOT);
                    if root.0.is_null() {
                        raw
                    } else {
                        root
                    }
                });
                dialog.Show(hwnd).ok()?;
                let item = dialog.GetResult().ok()?;
                let pwstr: PWSTR = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
                let mut len = 0usize;
                while *pwstr.0.add(len) != 0 {
                    len += 1;
                }
                let path = PathBuf::from(String::from_utf16_lossy(std::slice::from_raw_parts(
                    pwstr.0, len,
                )));
                CoTaskMemFree(Some(pwstr.0.cast()));
                if let Some(parent) = path.parent() {
                    if let Ok(mut last) = LAST_SAVE_DIR.lock() {
                        *last = Some(parent.to_path_buf());
                    }
                }
                Some(path)
            })();
            if uninit {
                CoUninitialize();
            }
            result
        }
    }

    pub fn open_csv_dialog(owner: NativeWindow) -> Option<PathBuf> {
        pick_file(owner, "CSV files (*.csv)\0*.csv\0All files (*.*)\0*.*\0\0")
    }

    /// Ctrl+O: any file, for the browser to open.
    pub fn open_file_dialog(owner: NativeWindow) -> Option<PathBuf> {
        pick_file(owner, "All files (*.*)\0*.*\0\0")
    }

    /// The system Open dialog; `filter` is its list of name and pattern pairs, each ended by \0.
    fn pick_file(owner: NativeWindow, filter: &str) -> Option<PathBuf> {
        use windows::Win32::UI::Controls::Dialogs::{
            GetOpenFileNameW, OFN_FILEMUSTEXIST, OFN_HIDEREADONLY, OPENFILENAMEW,
        };
        unsafe {
            let mut filter: Vec<u16> = filter.encode_utf16().collect();
            let mut buffer = [0u16; 1024];
            let mut ofn = OPENFILENAMEW {
                lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
                hwndOwner: owner.as_hwnd(),
                lpstrFilter: PCWSTR(filter.as_mut_ptr()),
                lpstrFile: windows::core::PWSTR(buffer.as_mut_ptr()),
                nMaxFile: buffer.len() as u32,
                Flags: OFN_FILEMUSTEXIST | OFN_HIDEREADONLY,
                ..Default::default()
            };
            if GetOpenFileNameW(&mut ofn).as_bool() {
                let len = buffer.iter().position(|&c| c == 0).unwrap_or(buffer.len());
                Some(PathBuf::from(String::from_utf16_lossy(&buffer[..len])))
            } else {
                None
            }
        }
    }

    pub fn copy_secret_to_clipboard(owner: NativeWindow, text: &str) -> bool {
        use windows::Win32::System::DataExchange::{
            CloseClipboard, EmptyClipboard, OpenClipboard, RegisterClipboardFormatW,
        };
        const CF_UNICODETEXT: u32 = 13;
        let mut wide: Vec<u16> = text.encode_utf16().collect();
        wide.push(0);
        unsafe {
            if OpenClipboard(Some(owner.as_hwnd())).is_err() {
                return false;
            }
            let exclude = RegisterClipboardFormatW(windows::core::w!(
                "ExcludeClipboardContentFromMonitorProcessing"
            ));
            let ok = EmptyClipboard().is_ok()
                && exclude != 0
                && set_clipboard_bytes(exclude, &[0u8; 4])
                && set_clipboard_bytes(
                    CF_UNICODETEXT,
                    std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * 2),
                );
            let _ = CloseClipboard();
            ok
        }
    }

    unsafe fn set_clipboard_bytes(format: u32, bytes: &[u8]) -> bool {
        use windows::Win32::Foundation::GlobalFree;
        use windows::Win32::System::DataExchange::SetClipboardData;
        use windows::Win32::System::Memory::{
            GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE,
        };
        let Ok(block) = GlobalAlloc(GMEM_MOVEABLE, bytes.len()) else {
            return false;
        };
        let dst = GlobalLock(block);
        if dst.is_null() {
            let _ = GlobalFree(Some(block));
            return false;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst.cast::<u8>(), bytes.len());
        let _ = GlobalUnlock(block);
        if SetClipboardData(format, Some(HANDLE(block.0))).is_err() {
            let _ = GlobalFree(Some(block));
            return false;
        }
        true
    }

    type OpenUrlCallback = Box<dyn Fn(String)>;

    thread_local! {
        static ON_OPEN_URL: RefCell<Option<OpenUrlCallback>> = const { RefCell::new(None) };
        static SINGLETON_HWND: RefCell<Option<HWND>> = const { RefCell::new(None) };
    }

    pub fn create_singleton_window(on_url: impl Fn(String) + 'static) {
        ON_OPEN_URL.with(|c| *c.borrow_mut() = Some(Box::new(on_url)));
        unsafe {
            use windows::Win32::System::LibraryLoader::GetModuleHandleW;
            use windows::Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, RegisterClassW, HMENU, WINDOW_EX_STYLE, WNDCLASSW, WS_POPUP,
            };
            let hinstance = GetModuleHandleW(PCWSTR::null())
                .map(|h| h.into())
                .unwrap_or_default();
            let name = singleton_class();
            let class = WNDCLASSW {
                lpfnWndProc: Some(singleton_proc),
                hInstance: hinstance,
                lpszClassName: PCWSTR(name.as_ptr()),
                ..Default::default()
            };
            RegisterClassW(&class);
            match CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                &name,
                PCWSTR::null(),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None::<HMENU>,
                Some(hinstance),
                None,
            ) {
                Ok(hwnd) => SINGLETON_HWND.with(|c| *c.borrow_mut() = Some(hwnd)),
                Err(e) => crate::logging::log!(
                    "cannot make the window that takes links from later launches: {e}"
                ),
            }
        }
    }

    unsafe extern "system" fn singleton_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> windows::Win32::Foundation::LRESULT {
        use windows::Win32::Foundation::LRESULT;
        use windows::Win32::UI::WindowsAndMessaging::DefWindowProcW;
        if msg == WM_COPYDATA {
            let cds = lparam.0 as *const COPYDATASTRUCT;
            if !cds.is_null() {
                let cds = unsafe { &*cds };
                if cds.dwData == WM_COPYDATA_OPEN_URL {
                    let bytes = if cds.lpData.is_null() || cds.cbData == 0 {
                        &[][..]
                    } else {
                        unsafe {
                            std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize)
                        }
                    };
                    if let Ok(url) = std::str::from_utf8(bytes) {
                        let url = url.to_string();
                        ON_OPEN_URL.with(|c| {
                            if let Some(cb) = c.borrow().as_ref() {
                                cb(url);
                            }
                        });
                    }
                }
                return LRESULT(1);
            }
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    pub fn destroy_singleton_window() {
        use windows::Win32::UI::WindowsAndMessaging::DestroyWindow;
        if let Some(hwnd) = SINGLETON_HWND.with(|c| c.borrow_mut().take()) {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
    }

    /// Ends the browser process without DLL detach. ExitProcess would run the main thread's TLS
    /// destructors under the loader lock, and releasing the UI's D3D12 device there can wait
    /// forever in DXCore (CM_Unregister_Notification), leaving tachyon.exe and the profile locked.
    pub fn end_process(code: u32) -> ! {
        use windows::Win32::System::Threading::{GetCurrentProcess, TerminateProcess};
        unsafe {
            let _ = TerminateProcess(GetCurrentProcess(), code);
        }
        // TerminateProcess does not return for the calling process.
        std::process::abort()
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

    pub fn dpapi_protect(_plain: &[u8]) -> Option<Vec<u8>> {
        None
    }

    pub fn dpapi_unprotect(_blob: &[u8]) -> Option<Vec<u8>> {
        None
    }

    pub fn end_process(code: u32) -> ! {
        std::process::exit(code as i32)
    }

    /// Roblox has no Linux player. On macOS nothing checks yet, so the answer is unknown.
    pub fn game_running() -> Option<bool> {
        cfg!(target_os = "linux").then_some(false)
    }

    pub fn system_memory() -> SystemMemory {
        #[cfg(target_os = "macos")]
        {
            unsafe extern "C" {
                fn tachyon_available_memory() -> u64;
                fn tachyon_total_memory() -> u64;
            }
            // The Cocoa shim reads the Mach host counters without retaining any ports.
            SystemMemory {
                free_bytes: unsafe { tachyon_available_memory() },
                total_bytes: unsafe { tachyon_total_memory() },
            }
        }
        #[cfg(target_os = "linux")]
        {
            let info = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
            let bytes = |name: &str| {
                info.lines()
                    .find_map(|line| {
                        line.strip_prefix(name)?
                            .split_whitespace()
                            .next()?
                            .parse::<u64>()
                            .ok()
                    })
                    .unwrap_or(0)
                    * 1024
            };
            SystemMemory {
                free_bytes: bytes("MemAvailable:"),
                total_bytes: bytes("MemTotal:"),
            }
        }
    }

    pub fn external_app_name(_scheme: &str) -> Option<String> {
        None
    }

    /// Starts `command` and waits for it off this thread, so it leaves no zombie behind and its
    /// failure is logged.
    pub(crate) fn spawn_reaped(command: &mut std::process::Command) -> io::Result<()> {
        use std::process::Stdio;
        let mut child = command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        let program = command.get_program().to_string_lossy().into_owned();
        std::thread::spawn(move || match child.wait() {
            Ok(status) if status.success() => {}
            Ok(status) => crate::logging::log!("{program} failed: {status}"),
            Err(e) => crate::logging::log!("cannot wait for {program}: {e}"),
        });
        Ok(())
    }

    /// Opens a file, folder or URL with the app the desktop has for it.
    pub(crate) fn shell_launch(target: &std::ffi::OsStr) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        let opener = "open";
        #[cfg(not(target_os = "macos"))]
        let opener = "xdg-open";
        spawn_reaped(std::process::Command::new(opener).arg(target))
            .map_err(|e| format!("could not launch {opener}: {e}"))
    }

    /// Launches a validated external protocol URL via the OS handler.
    pub fn open_external(url: &str) -> Result<(), String> {
        let validated =
            crate::external_protocol::validate_external_url(url).map_err(|e| e.to_string())?;
        shell_launch(validated.url.as_str().as_ref())
    }

    pub fn make_default_browser(_exe: &std::path::Path) -> Result<(), String> {
        Err("Set Tachyon as your default browser in your OS system settings.".into())
    }

    pub fn refresh_browser_registration(_exe: &std::path::Path) -> Result<bool, String> {
        Ok(false)
    }

    pub fn is_default_browser() -> bool {
        false
    }

    pub fn os_version() -> String {
        format!("{} {}", std::env::consts::OS, std::env::consts::ARCH)
    }

    use std::os::unix::{
        fs::{FileTypeExt, OpenOptionsExt, PermissionsExt},
        net::UnixDatagram,
    };
    use std::{fs, io, path::Path};

    /// The longest URL a later launch can hand to the running one, in bytes.
    const MAX_FORWARDED_URL: usize = 8192;

    pub struct SingleInstance {
        _lock: fs::File,
        socket: UnixDatagram,
        path: PathBuf,
    }

    impl SingleInstance {
        // Use the existing maintenance tick instead of adding a polling thread.
        pub fn forward_pending(&self, mut open: impl FnMut(String)) {
            // One spare byte: a datagram that fills the buffer was cut short.
            let mut buf = [0; MAX_FORWARDED_URL + 1];
            while let Ok(size) = self.socket.recv(&mut buf) {
                if size < buf.len() {
                    if let Ok(url) = std::str::from_utf8(&buf[..size]) {
                        open(url.to_owned());
                    }
                }
            }
        }
    }

    impl Drop for SingleInstance {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.path);
        }
    }

    // Chromium's own lock only exists after a web page is opened. Protect the
    // session, profile and agent endpoint even while only the native shell runs.
    /// `Ok(None)` when another Tachyon runs and took `url`.
    pub fn acquire_single_instance(
        root: &Path,
        url: Option<&str>,
    ) -> Result<Option<SingleInstance>, String> {
        fn acquire(root: &Path, url: Option<&str>) -> io::Result<Option<SingleInstance>> {
            let lock = fs::OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .mode(0o600)
                .custom_flags(libc::O_NOFOLLOW)
                .open(root.join("instance.lock"))?;
            let path = root.join("open.sock");
            match lock.try_lock() {
                Ok(()) => {}
                Err(fs::TryLockError::WouldBlock) => {
                    let bytes = url.unwrap_or("").as_bytes();
                    if bytes.len() > MAX_FORWARDED_URL {
                        return Err(io::Error::other("URL too long to forward"));
                    }
                    UnixDatagram::unbound()?.send_to(bytes, &path)?;
                    return Ok(None);
                }
                Err(fs::TryLockError::Error(e)) => return Err(e),
            }
            if fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_socket()) {
                fs::remove_file(&path)?;
            }
            let socket = UnixDatagram::bind(&path)?;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
            socket.set_nonblocking(true)?;
            Ok(Some(SingleInstance {
                _lock: lock,
                socket,
                path,
            }))
        }
        acquire(root, url).map_err(|e| e.to_string())
    }

    /// There is no message box here: the text goes to the terminal Tachyon was started from.
    pub fn show_error(text: &str) {
        eprintln!("{text}");
    }

    pub fn set_dark_menus(_dark: bool) {}

    pub fn ctrl_down() -> bool {
        unsafe extern "C" {
            fn tachyon_ctrl_down() -> bool;
        }
        // Read the same modifier a bookmark click uses on this platform.
        unsafe { tachyon_ctrl_down() }
    }

    pub fn open_csv_dialog(_owner: NativeWindow) -> Option<PathBuf> {
        None
    }

    pub fn open_file_dialog(_owner: NativeWindow) -> Option<PathBuf> {
        None
    }
    pub fn copy_secret_to_clipboard(_owner: NativeWindow, text: &str) -> bool {
        use std::io::Write;
        #[cfg(target_os = "macos")]
        let cmd: (&str, &[&str]) = ("pbcopy", &[]);
        #[cfg(not(target_os = "macos"))]
        let cmd = ("xclip", &["-selection", "clipboard"][..]);
        std::process::Command::new(cmd.0)
            .args(cmd.1)
            .stdin(std::process::Stdio::piped())
            .spawn()
            .and_then(|mut child| {
                if let Some(mut stdin) = child.stdin.take() {
                    stdin.write_all(text.as_bytes())?;
                }
                Ok(child.wait()?.success())
            })
            .unwrap_or(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn each_data_folder_has_its_own_instance_names() {
        let base = std::env::temp_dir().join(format!("tachyon-instance-{}", std::process::id()));
        let (installed, other) = (base.join("Installed"), base.join("Other"));
        std::fs::create_dir_all(&installed).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let suffix = |root: &std::path::Path| imp::instance_suffix(root, Some(&installed));
        assert_eq!(suffix(&installed), "");
        assert_eq!(suffix(&base.join("INSTALLED").join(".")), "");
        assert_eq!(suffix(&other).len(), 17);
        assert_eq!(suffix(&other), suffix(&base.join("other").join(".")));
        assert_ne!(suffix(&other), suffix(&base));
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn games_match_by_executable_name_only() {
        for name in [
            "RobloxPlayerBeta.exe",
            "robloxplayerlauncher.EXE",
            "ROBLOXPLAYER",
            "Windows10Universal.exe",
        ] {
            assert!(is_game_process(name), "{name}");
        }
        for name in [
            "explorer.exe",
            "RobloxCrashHandler.exe",
            "RobloxStudioBeta.exe",
            "RobloxPlayerBeta.exe.bak",
            "exe",
            "",
        ] {
            assert!(!is_game_process(name), "{name}");
        }
    }
}
