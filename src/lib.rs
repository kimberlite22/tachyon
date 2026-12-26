mod adblock;
mod app;
mod autofill;
mod config;
mod crash;
mod crx;
mod devtools;
mod external_protocol;
mod favicon;
mod horizon;
mod import;
mod logging;
mod mcp;
mod memory;
mod net;
mod notifications;
mod paths;
mod platform;
mod plugins;
mod shortcuts;
mod storage;
mod tabs;
mod theme;
mod update;
mod url_input;
mod webview;
mod win;

// CEF's Windows bootstrap loads this entry point for the browser and each child.
// The sandbox context stays owned by the bootstrap throughout this call.
#[cfg(windows)]
#[no_mangle]
extern "C" fn RunWinMain(
    instance: cef::sys::HINSTANCE,
    _command_line: *const u8,
    _show: i32,
    sandbox: *mut u8,
) -> i32 {
    if sandbox.is_null() {
        return 1;
    }
    run(cef::args::Args::from(cef::MainArgs { instance }), sandbox)
}

#[cfg(unix)]
pub fn launch() -> i32 {
    run(cef::args::Args::new(), std::ptr::null_mut())
}

fn run(args: cef::args::Args, sandbox: *mut u8) -> i32 {
    if let Some(code) = webview::early_init(args, sandbox) {
        return code;
    }
    app::run();
    // The session is saved and the engine shut down. Ending here skips the loader-lock
    // teardown in which a lost D3D12 device can hang tachyon.exe for good.
    platform::end_process(0)
}
