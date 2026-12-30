"""Assemble the native Linux or macOS CEF bundle from the locked Cargo build."""
import os
from pathlib import Path
import plistlib
import shutil
import struct
import subprocess
import sys
import tempfile

MAC_ICONSET = (
    ("icon_16x16.png", 16),
    ("icon_16x16@2x.png", 32),
    ("icon_32x32.png", 32),
    ("icon_32x32@2x.png", 64),
    ("icon_128x128.png", 128),
    ("icon_128x128@2x.png", 256),
    ("icon_256x256.png", 256),
)
LINUX_ICON_SIZES = (16, 24, 32, 48, 64, 96, 128, 256)
PNG_HEADER = b"\x89PNG\r\n\x1a\n"


def ico_pngs(path="assets/icon.ico"):
    """Read embedded square PNG frames from an ICO file, keyed by pixel size."""
    data = Path(path).read_bytes()
    if len(data) < 6:
        raise ValueError(f"{path} is too small to be an ICO file")
    reserved, kind, count = struct.unpack_from("<HHH", data, 0)
    if reserved != 0 or kind != 1 or count == 0 or len(data) < 6 + count * 16:
        raise ValueError(f"{path} is not a valid ICO file")
    frames = {}
    for index in range(count):
        width, height, _, _, _, _, size, offset = struct.unpack_from(
            "<BBBBHHII", data, 6 + index * 16
        )
        width = width or 256
        height = height or 256
        chunk = data[offset : offset + size]
        if len(chunk) == size and width == height and chunk.startswith(PNG_HEADER):
            frames[width] = chunk
    if not frames:
        raise ValueError(f"{path} contains no PNG frames")
    return frames


def write_mac_iconset(icons, frames):
    for name, pixels in MAC_ICONSET:
        (icons / name).write_bytes(frames[pixels])


def write_linux_icons(root, frames):
    for pixels in LINUX_ICON_SIZES:
        folder = root / f"usr/share/icons/hicolor/{pixels}x{pixels}/apps"
        folder.mkdir(parents=True, exist_ok=True)
        (folder / "tachyon.png").write_bytes(frames[pixels])


def notices(runtime, directory):
    shutil.copy("LICENSE", directory)
    shutil.copy("assets/CEF-LICENSE.txt", directory)
    shutil.copy("assets/fonts/OFL-Inter.txt", directory)
    subprocess.run([sys.executable, "tools/rust_licenses.py", str(Path(directory) / "RUST-LICENSES.txt")],
                   check=True)
    shutil.copy(runtime / "CREDITS.html", directory)


def mac_icon(resources):
    frames = ico_pngs()
    with tempfile.TemporaryDirectory() as work:
        icons = Path(work) / "Tachyon.iconset"
        icons.mkdir()
        write_mac_iconset(icons, frames)
        subprocess.run(["iconutil", "-c", "icns", icons, "-o", resources / "Tachyon.icns"], check=True)


def app_bundle(release, version, parent, name, suffix=""):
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


def _cargo_version(cargo_toml):
    try:
        import tomllib

        return tomllib.loads(Path(cargo_toml).read_text(encoding="utf-8"))["package"]["version"]
    except ImportError:
        import json

        manifest = Path(cargo_toml).resolve()
        metadata = subprocess.check_output(
            ["cargo", "metadata", "--offline", "--no-deps", "--format-version", "1"],
            cwd=manifest.parent,
        )
        return next(
            p["version"]
            for p in json.loads(metadata)["packages"]
            if Path(p["manifest_path"]).resolve() == manifest
        )


def resolve_version(env=None, cargo_toml="Cargo.toml"):
    """Return the CI-stamped version when present, otherwise the Cargo.toml version."""
    source = os.environ if env is None else env
    stamped = (source.get("TACHYON_VERSION") or "").strip()
    if stamped:
        return stamped
    base = _cargo_version(cargo_toml)
    build = (source.get("TACHYON_BUILD") or "").strip()
    if build and build.isascii() and build.isdigit():
        return f"{base}.{build}"
    return base


def main():
    release = Path("target/release")
    dist = Path("dist")
    dist.mkdir(exist_ok=True)
    version = resolve_version()

    if sys.platform == "darwin":
        root = app_bundle(release, version, dist, "Tachyon")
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
            app_bundle(release, version, root / "Frameworks", name, ".helper" + role)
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
        for folder in (desktop, dist / "DEBIAN"):
            folder.mkdir(parents=True)
        shutil.copy("assets/tachyon.desktop", desktop)
        write_linux_icons(dist, ico_pngs())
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


if __name__ == "__main__":
    main()
