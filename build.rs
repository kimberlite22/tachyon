fn main() {
    // Compile the same Slint shell on every desktop platform.
    let config = slint_build::CompilerConfiguration::new().with_style("fluent".into());
    slint_build::compile_with_config("ui/app.slint", config).expect("Slint UI build failed");

    // GitHub's builds add their run number, so every build of main is newer than the last
    // ("0.1.0.57") and the updater can tell them apart. Builds made anywhere else stay "0.1.0".
    println!("cargo:rerun-if-env-changed=TACHYON_BUILD");
    let mut version = std::env::var("CARGO_PKG_VERSION").expect("cargo sets the version");
    let build = std::env::var("TACHYON_BUILD")
        .ok()
        .filter(|b| !b.is_empty() && b.bytes().all(|c| c.is_ascii_digit()));
    if let Some(build) = &build {
        version = format!("{version}.{build}");
    }
    println!("cargo:rustc-env=TACHYON_VERSION={version}");
    // GitHub's release builds also name their commit, so an agent can tell whether a merged fix
    // runs. Gate on TACHYON_BUILD so CI test dispatches (where every snapshot commit changes
    // GITHUB_SHA) reuse the cached crate and Slint build instead of recompiling from scratch.
    if build.is_some() {
        println!("cargo:rerun-if-env-changed=GITHUB_SHA");
        if let Some(commit) = std::env::var("GITHUB_SHA")
            .ok()
            .filter(|s| s.len() == 40 && s.bytes().all(|c| c.is_ascii_hexdigit()))
        {
            println!("cargo:rustc-env=TACHYON_COMMIT={commit}");
        }
    }
    println!("cargo:rerun-if-changed=Cargo.lock");
    let cef_version = cef_version_from_lock().unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=TACHYON_CEF_VERSION={cef_version}");

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!("cargo:rerun-if-changed=src/cocoa.m");
        cc::Build::new()
            .file("src/cocoa.m")
            .flag("-fobjc-arc")
            .compile("tachyon_cocoa");
    }

    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux") {
        println!("cargo:rustc-link-arg-bin=tachyon=-Wl,-rpath,$ORIGIN");
        println!("cargo:rerun-if-changed=src/gtk.c");
        let gtk = pkg_config::Config::new()
            .atleast_version("3.22")
            .probe("gtk+-3.0")
            .expect("Tachyon requires GTK 3 headers");
        cc::Build::new()
            .file("src/gtk.c")
            .includes(gtk.include_paths)
            .compile("tachyon_gtk");
    }

    // The icon, version info and DPI/UTF-8 manifest are a Windows-only resource.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let out_dir =
            std::path::PathBuf::from(std::env::var("OUT_DIR").expect("cargo sets OUT_DIR"));
        let mut parts: Vec<u16> = version
            .split('.')
            .filter_map(|p| p.parse::<u16>().ok())
            .collect();
        parts.resize(4, 0);
        let version_num = parts
            .iter()
            .map(u16::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let version_str = format!("{}.{}.{}.{}", parts[0], parts[1], parts[2], parts[3]);
        std::fs::write(
            out_dir.join("tachyon_version.h"),
            format!("#define VERSION_NUM {version_num}\n#define VERSION_STR \"{version_str}\"\n"),
        )
        .expect("writing Windows version header failed");
        println!("cargo:rerun-if-changed=assets/tachyon.rc");
        println!("cargo:rerun-if-changed=assets/app.manifest");
        println!("cargo:rerun-if-changed=assets/icon.ico");
        embed_resource::compile_for_cdylib("assets/tachyon.rc", embed_resource::NONE)
            .manifest_optional()
            .expect("embedding Windows resources failed");
    }
}

fn cef_version_from_lock() -> Option<String> {
    let lock = std::fs::read_to_string("Cargo.lock").ok()?;
    let mut in_cef = false;
    for line in lock.lines().map(str::trim) {
        if line == "[[package]]" {
            in_cef = false;
        } else if line == r#"name = "cef""# {
            in_cef = true;
        } else if in_cef {
            if let Some(rest) = line.strip_prefix("version = \"") {
                return rest.strip_suffix('"').map(str::to_owned);
            }
        }
    }
    None
}
