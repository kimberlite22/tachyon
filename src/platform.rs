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
pub use imp::{os_build, pc_allowed, set_pc_allowed};

pub use imp::{
    acquire_single_instance, copy_secret_to_clipboard, ctrl_down, dpapi_unprotect, end_process,
    is_default_browser, make_default_browser, open_csv_dialog, os_version,
    refresh_browser_registration, set_dark_menus, show_error, system_memory,
};

#[cfg(windows)]
pub use imp::{create_singleton_window, destroy_singleton_window};

pub use imp::open_file_dialog;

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
    use windows::Win32::Security::Cryptography::{CryptUnprotectData, CRYPT_INTEGER_BLOB};
    use windows::Win32::System::DataExchange::COPYDATASTRUCT;
    use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    use windows::Win32::System::Threading::CreateMutexW;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL};
    use windows::Win32::UI::WindowsAndMessaging::{
        AllowSetForegroundWindow, FindWindowW, GetWindowThreadProcessId, MessageBoxW,
        SendMessageTimeoutW, MB_ICONERROR, MB_OK, MB_SETFOREGROUND, SMTO_ABORTIFHUNG, WM_COPYDATA,
    };

    /// A hidden window class/title used to find a running instance. Also the WM_COPYDATA tag.
    const DEFAULT_MUTEX_NAME: &str = "Local\\Tachyon_SingleInstance";
    const DEFAULT_SINGLETON_CLASS: &str = "Tachyon_Singleton";
    const WM_COPYDATA_OPEN_URL: usize = 0x4C42; // 'LB'

    pub(super) fn instance_names(root: &std::path::Path) -> (String, String) {
        let default_root = std::env::var_os("LOCALAPPDATA")
            .filter(|v| !v.is_empty())
            .map(|local| std::path::PathBuf::from(local).join("Tachyon"));
        let normalize = |p: &std::path::Path| -> String {
            let resolved = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
            let raw = resolved.to_string_lossy();
            raw.strip_prefix(r"\\?\")
                .unwrap_or(&raw)
                .trim_end_matches(['\\', '/'])
                .to_ascii_lowercase()
        };
        let norm_root = normalize(root);
        if default_root.as_deref().map(normalize).as_deref() == Some(norm_root.as_str()) {
            return (
                DEFAULT_MUTEX_NAME.to_owned(),
                DEFAULT_SINGLETON_CLASS.to_owned(),
            );
        }
        use sha2::{Digest, Sha256};
        let digest = format!("{:x}", Sha256::digest(norm_root.as_bytes()));
        let suffix = &digest[..16];
        (
            format!("{DEFAULT_MUTEX_NAME}_{suffix}"),
            format!("{DEFAULT_SINGLETON_CLASS}_{suffix}"),
        )
    }

    pub fn dpapi_unprotect(blob: &[u8]) -> Option<Vec<u8>> {
        unsafe {
            let input = CRYPT_INTEGER_BLOB {
                cbData: blob.len() as u32,
                pbData: blob.as_ptr() as *mut u8,
            };
            let mut output = CRYPT_INTEGER_BLOB::default();
            CryptUnprotectData(&input, None, None, None, None, 0, &mut output).ok()?;
            if output.pbData.is_null() {
                return None;
            }
            let data = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
            let _ = windows::Win32::Foundation::LocalFree(Some(
                windows::Win32::Foundation::HLOCAL(output.pbData as *mut _),
            ));
            Some(data)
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

    fn set_reg_string(subkey: &str, name: &str, value: &str) -> Result<(), String> {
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

    pub fn pc_allowed(mode: &str) -> bool {
        use windows::Win32::System::Registry::HKEY_CURRENT_USER;
        matches!(mode, "observe" | "guide" | "steer")
            && reg_value(HKEY_CURRENT_USER, PC_PERMISSIONS, mode) == "Always"
    }

    pub fn set_pc_allowed(mode: &str, enabled: bool) -> Result<(), String> {
        use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION};
        if !matches!(mode, "observe" | "guide" | "steer") {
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

    pub fn make_default_browser(exe: &std::path::Path) -> Result<(), String> {
        write_registration(exe)?;
        unsafe {
            use windows::Win32::UI::Shell::ShellExecuteW;
            use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
            ShellExecuteW(
                None,
                &HSTRING::from("open"),
                &HSTRING::from("ms-settings:defaultapps?registeredAppUser=Tachyon"),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            );
        }
        Ok(())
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
        use windows::Win32::UI::Shell::{ASSOCF_IS_PROTOCOL, ASSOCF_NONE};
        assoc_progid("https", ASSOCF_IS_PROTOCOL).as_deref() == Some(URL_PROGID)
            && assoc_progid(".html", ASSOCF_NONE).as_deref() == Some(FILE_PROGID)
    }

    /// The ProgID Windows uses for a link scheme or file extension.
    fn assoc_progid(assoc: &str, flags: windows::Win32::UI::Shell::ASSOCF) -> Option<String> {
        use windows::Win32::UI::Shell::{AssocQueryStringW, ASSOCSTR_PROGID};
        let mut buf = [0u16; 256];
        let mut len = buf.len() as u32;
        let hr = unsafe {
            AssocQueryStringW(
                flags,
                ASSOCSTR_PROGID,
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

    /// Windows' build number: 22000 and up is Windows 11.
    pub fn os_build() -> Option<u32> {
        use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
        let key = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
        reg_value(HKEY_LOCAL_MACHINE, key, "CurrentBuild")
            .parse()
            .ok()
    }

    pub fn os_version() -> String {
        use windows::Win32::System::Registry::HKEY_LOCAL_MACHINE;
        let key = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
        let get = |name| reg_value(HKEY_LOCAL_MACHINE, key, name);
        let build = get("CurrentBuild");
        let mut product = get("ProductName");
        if build.parse::<u32>().is_ok_and(|b| b >= 22000) {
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

    /// `Ok(None)` when another Tachyon runs and took `url_to_open`. One that is still starting
    /// gets a few seconds to make its window, and one that is closing a few seconds to go; one
    /// that does neither is an error rather than a wait without end.
    pub fn acquire_single_instance(
        root: &std::path::Path,
        url_to_open: Option<&str>,
    ) -> Result<Option<SingleInstance>, String> {
        const TRIES: u32 = 50;
        const STEP: std::time::Duration = std::time::Duration::from_millis(100);
        let (mutex_name, class_name) = instance_names(root);
        let name = HSTRING::from(mutex_name);
        let singleton_class = HSTRING::from(class_name);
        for _ in 0..TRIES {
            unsafe {
                let handle = CreateMutexW(None, true, &name)
                    .map_err(|e| format!("cannot lock the browser instance: {e}"))?;
                if windows::Win32::Foundation::GetLastError() != ERROR_ALREADY_EXISTS {
                    return Ok(Some(SingleInstance { _handle: handle }));
                }
                let _ = CloseHandle(handle);
                if let Some(hwnd) = FindWindowW(&singleton_class, PCWSTR::null())
                    .ok()
                    .filter(|h| !h.0.is_null())
                {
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

    pub fn create_singleton_window(root: &std::path::Path, on_url: impl Fn(String) + 'static) {
        ON_OPEN_URL.with(|c| *c.borrow_mut() = Some(Box::new(on_url)));
        let (_, class_name) = instance_names(root);
        let singleton_class = HSTRING::from(class_name);
        unsafe {
            use windows::Win32::System::LibraryLoader::GetModuleHandleW;
            use windows::Win32::UI::WindowsAndMessaging::{
                CreateWindowExW, RegisterClassW, HMENU, WINDOW_EX_STYLE, WNDCLASSW, WS_POPUP,
            };
            let hinstance = GetModuleHandleW(PCWSTR::null())
                .map(|h| h.into())
                .unwrap_or_default();
            let class = WNDCLASSW {
                lpfnWndProc: Some(singleton_proc),
                hInstance: hinstance,
                lpszClassName: PCWSTR(singleton_class.as_ptr()),
                ..Default::default()
            };
            RegisterClassW(&class);
            if let Ok(hwnd) = CreateWindowExW(
                WINDOW_EX_STYLE::default(),
                &singleton_class,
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
                SINGLETON_HWND.with(|c| *c.borrow_mut() = Some(hwnd));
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

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn registration_offers_web_links_and_web_files() {
            let exe = std::path::Path::new(r"C:\Users\A B\AppData\Local\Tachyon\bin\tachyon.exe");
            let values = registration(exe);
            let get = |key: &str, name: &str| {
                values
                    .iter()
                    .find(|(k, n, _)| k == key && *n == name)
                    .map(|(_, _, v)| v.as_str())
            };
            let caps = r"Software\Clients\StartMenuInternet\Tachyon\Capabilities";
            for scheme in ["http", "https"] {
                let key = format!(r"{caps}\URLAssociations");
                assert_eq!(get(&key, scheme), Some("TachyonURL"));
            }
            for ext in [".htm", ".html", ".pdf", ".svg"] {
                let key = format!(r"{caps}\FileAssociations");
                assert_eq!(get(&key, ext), Some("TachyonHTML"));
                let open_with = format!(r"Software\Classes\{ext}\OpenWithProgids");
                assert_eq!(get(&open_with, "TachyonHTML"), Some(""));
            }
            let command = r#""C:\Users\A B\AppData\Local\Tachyon\bin\tachyon.exe" "%1""#;
            for progid in ["TachyonURL", "TachyonHTML"] {
                let key = format!(r"Software\Classes\{progid}\shell\open\command");
                assert_eq!(get(&key, ""), Some(command));
            }
            assert_eq!(
                get(r"Software\Classes\TachyonURL", "URL Protocol"),
                Some("")
            );
            assert_eq!(
                get(r"Software\RegisteredApplications", "Tachyon"),
                Some(caps)
            );
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::*;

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

    pub struct SingleInstance {
        _lock: fs::File,
        socket: UnixDatagram,
        path: PathBuf,
    }

    impl SingleInstance {
        // Use the existing maintenance tick instead of adding a polling thread.
        pub fn forward_pending(&self, mut open: impl FnMut(String)) {
            let mut buf = [0; 8193];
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
                    if bytes.len() > 8192 {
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

    #[cfg(windows)]
    #[test]
    fn custom_data_dirs_get_distinct_single_instance_names() {
        let a = std::path::Path::new(r"C:\Temp\tachyon-profile-a");
        let b = std::path::Path::new(r"C:\Temp\tachyon-profile-b");
        let (mutex_a, class_a) = imp::instance_names(a);
        let (mutex_b, class_b) = imp::instance_names(b);
        assert_ne!(mutex_a, mutex_b);
        assert_ne!(class_a, class_b);
        assert_eq!(
            imp::instance_names(std::path::Path::new(r"c:\temp\tachyon-profile-a\")),
            (mutex_a.clone(), class_a.clone())
        );
        assert!(mutex_a.starts_with("Local\\Tachyon_SingleInstance_"));
        assert!(class_a.starts_with("Tachyon_Singleton_"));
        if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
            let default = std::path::PathBuf::from(local).join("Tachyon");
            assert_eq!(
                imp::instance_names(&default),
                (
                    "Local\\Tachyon_SingleInstance".to_owned(),
                    "Tachyon_Singleton".to_owned()
                )
            );
        }
    }
}
