fn main() {
    // Compile the Slint UI on every host so the markup is validated in CI and locally, even though
    // the Rust UI code only builds on Windows (it needs WebView2).
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("Slint UI build failed");

    // GitHub's builds add their run number, so every build of main is newer than the last
    // ("0.1.0.57") and the updater can tell them apart. Builds made anywhere else stay "0.1.0".
    println!("cargo:rerun-if-env-changed=TACHYON_BUILD");
    let mut version = std::env::var("CARGO_PKG_VERSION").expect("cargo sets the version");
    if let Some(build) = std::env::var("TACHYON_BUILD")
        .ok()
        .filter(|b| !b.is_empty() && b.bytes().all(|c| c.is_ascii_digit()))
    {
        version = format!("{version}.{build}");
    }
    println!("cargo:rustc-env=TACHYON_VERSION={version}");

    // The icon, version info and DPI/UTF-8 manifest are a Windows-only resource.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=assets/tachyon.rc");
        println!("cargo:rerun-if-changed=assets/app.manifest");
        println!("cargo:rerun-if-changed=assets/icon.ico");
        embed_resource::compile("assets/tachyon.rc", embed_resource::NONE)
            .manifest_optional()
            .expect("embedding Windows resources failed");
    }
}
