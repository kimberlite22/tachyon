"""Tests for extracting Linux and macOS icons from assets/icon.ico."""
import importlib.util
from pathlib import Path
import struct
import tempfile
import unittest

REPO_ROOT = Path(__file__).resolve().parent.parent
SPEC = importlib.util.spec_from_file_location("package_desktop", REPO_ROOT / "tools/package-desktop.py")
package_desktop = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(package_desktop)


def png_size(data):
    assert data.startswith(b"\x89PNG\r\n\x1a\n")
    return struct.unpack(">II", data[16:24])


class DesktopIconPackaging(unittest.TestCase):
    def test_ico_contains_all_mac_and_linux_sizes(self):
        frames = package_desktop.ico_pngs(REPO_ROOT / "assets/icon.ico")
        needed = {pixels for _, pixels in package_desktop.MAC_ICONSET} | set(package_desktop.LINUX_ICON_SIZES)
        self.assertTrue(needed.issubset(frames))
        for pixels in needed:
            self.assertEqual(png_size(frames[pixels]), (pixels, pixels))

    def test_writes_mac_iconset_and_linux_hicolor_icons(self):
        frames = package_desktop.ico_pngs(REPO_ROOT / "assets/icon.ico")
        with tempfile.TemporaryDirectory() as work:
            root = Path(work)
            iconset = root / "Tachyon.iconset"
            iconset.mkdir()
            package_desktop.write_mac_iconset(iconset, frames)
            for name, pixels in package_desktop.MAC_ICONSET:
                self.assertEqual(png_size((iconset / name).read_bytes()), (pixels, pixels))

            linux = root / "linux"
            package_desktop.write_linux_icons(linux, frames)
            for pixels in package_desktop.LINUX_ICON_SIZES:
                path = linux / f"usr/share/icons/hicolor/{pixels}x{pixels}/apps/tachyon.png"
                self.assertEqual(png_size(path.read_bytes()), (pixels, pixels))

    def test_resolve_version_prefers_ci_stamp_and_build_number(self):
        from unittest import mock

        with mock.patch.object(package_desktop, "_cargo_version", return_value="0.2.3"):
            self.assertEqual(package_desktop.resolve_version({}), "0.2.3")
            self.assertEqual(package_desktop.resolve_version({"TACHYON_BUILD": "42"}), "0.2.3.42")
            self.assertEqual(
                package_desktop.resolve_version({"TACHYON_VERSION": "0.2.3.99", "TACHYON_BUILD": "42"}),
                "0.2.3.99",
            )


if __name__ == "__main__":
    unittest.main()
