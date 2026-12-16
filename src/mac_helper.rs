//! Minimal entry point for the macOS renderer, GPU, and utility app bundles.
//! This executable intentionally has no dependency on the Tachyon UI library.

#[cfg(target_os = "macos")]
fn main() -> std::process::ExitCode {
    let args = cef::args::Args::new();
    let mut sandbox = cef::sandbox::Sandbox::new();
    sandbox.initialize(args.as_main_args());

    let exe = std::env::current_exe().expect("Cannot locate the Tachyon helper");
    let loader = cef::library_loader::LibraryLoader::new(&exe, true);
    if !loader.load() {
        return std::process::ExitCode::FAILURE;
    }
    let _ = cef::api_hash(cef::sys::CEF_API_VERSION_LAST, 0);
    let status = cef::execute_process(Some(args.as_main_args()), None, std::ptr::null_mut());
    std::process::ExitCode::from(u8::try_from(status).unwrap_or(1))
}

#[cfg(not(target_os = "macos"))]
fn main() -> std::process::ExitCode {
    eprintln!("This helper runs inside the macOS app bundle.");
    std::process::ExitCode::FAILURE
}
