#[cfg(unix)]
fn main() {
    std::process::exit(tachyon::launch());
}

#[cfg(windows)]
fn main() {
    eprintln!(
        "Windows requires CEF's sandbox bootstrap. Launch tachyon.exe from the packaged build."
    );
    std::process::exit(1);
}
