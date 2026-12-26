"""Assemble the native Linux or macOS CEF bundle from the locked Cargo build."""
import os
from pathlib import Path
import plistlib
import shutil
import subprocess
import sys
import tempfile
import tomllib

release = Path("target/release")
dist = Path("dist")
dist.mkdir(exist_ok=True)
version = tomllib.loads(Path("Cargo.toml").read_text())["package"]["version"]


def notices(runtime, directory):
    shutil.copy("LICENSE", directory)
    shutil.copy("assets/CEF-LICENSE.txt", directory)
    shutil.copy("assets/fonts/OFL-Inter.txt", directory)
    subprocess.run([sys.executable, "tools/rust_licenses.py", str(Path(directory) / "RUST-LICENSES.txt")],
                   check=True)
    shutil.copy(runtime / "CREDITS.html", directory)


def mac_icon(resources):
    with tempfile.TemporaryDirectory() as work:
        icons = Path(work) / "Tachyon.iconset"
        icons.mkdir()
        for size in (16, 32, 128, 256, 512):
            for scale in (1, 2):
                pixels = size * scale
                if pixels > 512:
                    continue
                suffix = "@2x" if scale == 2 else ""
                png = icons / f"icon_{size}x{size}{suffix}.png"
                subprocess.run(["sips", "-Z", str(pixels), "assets/icon-512.png", "--out", png],
                               check=True, stdout=subprocess.DEVNULL)
        subprocess.run(["iconutil", "-c", "icns", icons, "-o", resources / "Tachyon.icns"], check=True)


def app_bundle(parent, name, suffix=""):
    contents = parent / (name + ".app") / "Contents"
    (contents / "MacOS").mkdir(parents=True)
    (contents / "Resources").mkdir()
    binary = "tachyon-helper" if suffix else "tachyon"
    shutil.copy2(release / binary, contents / "MacOS" / name)
    info = {
        "CFBundleName": name,
        "CFBundleDisplayName": name,
        "CFBundleInfoDictionaryVersion": "6.0",
        "LSMinimumSystemVersion": "12.0",
        "LSEnvironment": {"MallocNanoZone": "0"},
        "LSFileQuarantineEnabled": True,
        "NSSupportsAutomaticGraphicsSwitching": True,
        "CFBundleExecutable": name,
        "CFBundleIdentifier": "tachyon" + suffix,
        "CFBundlePackageType": "APPL",
        "CFBundleVersion": version,
        "NSHighResolutionCapable": True,
    }
    info["CFBundleShortVersionString"] = info["CFBundleVersion"]
    if suffix:
        info["LSUIElement"] = True
    else:
        info["NSMicrophoneUsageDescription"] = "Let sites you allow use your microphone."
        info["CFBundleIconFile"] = "Tachyon.icns"
        mac_icon(contents / "Resources")
    with (contents / "Info.plist").open("wb") as file:
        plistlib.dump(info, file)
    return contents


if sys.platform == "darwin":
    root = app_bundle(dist, "Tachyon")
    (framework,) = Path(os.environ["CEF_PATH"]).glob("*/*/Chromium Embedded Framework.framework")
    # Keep English resources consistent with the CEF locale on Windows and Linux.
    def unused_locales(_directory, entries):
        return [name for name in entries if name.endswith(".lproj")
                and name not in ("en.lproj", "en_US.lproj", "Base.lproj")]

    shutil.copytree(framework, root / "Frameworks" / framework.name,
                    symlinks=True, ignore=unused_locales)
    notices(framework.parent, root / "Resources")
    for role in ["", "Renderer", "GPU", "Plugin", "Alerts"]:
        name = "Tachyon Helper" + (f" ({role})" if role else "")
        app_bundle(root / "Frameworks", name, ".helper" + role)
    subprocess.run(["codesign", "--force", "--deep", "--sign", "-", str(root.parent)], check=True)
    subprocess.run(["codesign", "--verify", "--deep", "--strict", str(root.parent)], check=True)
elif sys.platform == "linux":
    (library,) = Path(os.environ["CEF_PATH"]).glob("*/*/libcef.so")
    runtime = library.parent
    app = dist / "opt/tachyon"
    app.mkdir(parents=True)
    notices(runtime, app)
    shutil.copy2(release / "tachyon", app)
    for name in [
        "chrome-sandbox", "libcef.so", "libvk_swiftshader.so", "libvulkan.so.1",
        "v8_context_snapshot.bin", "vk_swiftshader_icd.json", "chrome_100_percent.pak",
        "chrome_200_percent.pak", "resources.pak", "icudtl.dat"
    ]:
        shutil.copy2(runtime / name, app)
    (app / "locales").mkdir()
    shutil.copy2(runtime / "locales/en-US.pak", app / "locales")
    # CEF's Linux archive includes over a GiB of debugging data in libcef.so.
    # Only strip the staged copies. Cargo links against the original files.
    subprocess.run(["strip", "--strip-unneeded", *sorted(app.glob("*.so*"))], check=True)
    # dpkg-deb --root-owner-group installs this helper in a root-owned directory.
    (app / "chrome-sandbox").chmod(0o4755)
    (dist / "usr/bin").mkdir(parents=True)
    (dist / "usr/bin/tachyon").symlink_to("../../opt/tachyon/tachyon")
    desktop = dist / "usr/share/applications"
    icons = dist / "usr/share/icons/hicolor/512x512/apps"
    for folder in (desktop, icons, dist / "DEBIAN"):
        folder.mkdir(parents=True)
    shutil.copy("assets/tachyon.desktop", desktop)
    shutil.copy("assets/icon-512.png", icons / "tachyon.png")
    size_kib = sum((p.stat().st_size + 1023) // 1024 for p in dist.rglob("*")
                   if not p.is_symlink() and p.is_file())
    (dist / "DEBIAN/control").write_text(f"""Package: tachyon
Version: {version}
Section: web
Priority: optional
Architecture: amd64
Maintainer: Tachyon
Installed-Size: {size_kib}
Depends: libc6 (>= 2.39), libstdc++6, libgtk-3-0t64, libasound2t64, libcups2t64, libnss3, libgbm1, libxkbcommon-x11-0, libx11-xcb1, libxcomposite1, libxdamage1, libxfixes3, libxrandr2, libxss1, libxtst6, libdrm2, xdg-utils
Description: Tachyon
""")
else:
    raise SystemExit("Expected Linux or macOS")
