"""Tests for tools/fetch_cef.py and tools/cef-codecs.json."""

from __future__ import annotations

import hashlib
import io
import json
import os
from pathlib import Path
import stat
import sys
import tarfile
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parent))
import fetch_cef


def make_synthetic_cef_archive(
    archive_path: Path,
    top_name: str,
    platform_key: str,
) -> tuple[str, str]:
    """Create a minimal .tar.bz2 matching CEF's archive structure and return (sha256, sha1)."""
    os_name = platform_key.split("-", 1)[0]
    with tarfile.open(archive_path, "w:bz2") as tar:
        def add_file(rel: str, data: bytes, mode: int = 0o644) -> None:
            info = tarfile.TarInfo(f"{top_name}/{rel}")
            info.size = len(data)
            info.mode = mode
            tar.addfile(info, io.BytesIO(data))

        if os_name == "windows":
            add_file("Release/libcef.dll", b"fake-libcef-dll")
            add_file("Release/bootstrap.exe", b"fake-bootstrap")
            add_file("Resources/icudtl.dat", b"fake-icu")
            add_file("Resources/locales/en-US.pak", b"fake-locale")
        elif os_name == "linux":
            add_file("Release/libcef.so", b"fake-libcef-so", mode=0o755)
            add_file("Release/chrome-sandbox", b"fake-sandbox", mode=0o755)
            add_file("Resources/icudtl.dat", b"fake-icu")
            add_file("Resources/locales/en-US.pak", b"fake-locale")
        elif os_name == "macos":
            fw = "Release/Chromium Embedded Framework.framework"
            add_file(f"{fw}/Versions/A/Chromium Embedded Framework", b"fake-framework", mode=0o755)
            link = tarfile.TarInfo(f"{top_name}/{fw}/Versions/Current")
            link.type = tarfile.SYMTYPE
            link.linkname = "A"
            tar.addfile(link)
            top_link = tarfile.TarInfo(f"{top_name}/{fw}/Chromium Embedded Framework")
            top_link.type = tarfile.SYMTYPE
            top_link.linkname = "Versions/Current/Chromium Embedded Framework"
            tar.addfile(top_link)
        else:
            raise AssertionError(platform_key)

        add_file("CMakeLists.txt", b"cmake_minimum_required(VERSION 3.21)\n")
        add_file("cmake/cef_variables.cmake", b"# vars\n")
        add_file("include/cef_api_versions.h", b"#define CEF_API_VERSION_LAST CEF_API_VERSION_15800\n")
        add_file("libcef_dll/wrapper.cc", b"// wrapper\n")
        add_file("CREDITS.html", b"<html>credits</html>\n")

    raw = archive_path.read_bytes()
    return hashlib.sha256(raw).hexdigest(), hashlib.sha1(raw).hexdigest()


class FetchCefTest(unittest.TestCase):
    def test_manifest_matches_cargo_lock_and_pins_all_platforms(self) -> None:
        manifest = fetch_cef.load_manifest(fetch_cef.DEFAULT_MANIFEST, fetch_cef.REPO_ROOT / "Cargo.lock")
        self.assertEqual(manifest["cef_version"], fetch_cef.locked_cef_version(fetch_cef.REPO_ROOT / "Cargo.lock"))
        self.assertTrue(manifest["version"].startswith(manifest["cef_version"] + "+"))
        for key in (
            "windows-x86_64",
            "windows-aarch64",
            "linux-x86_64",
            "linux-aarch64",
            "macos-aarch64",
            "macos-x86_64",
        ):
            entry = manifest["platforms"][key]
            self.assertIn(manifest["version"], entry["archive"])
            self.assertTrue(entry["archive"].endswith("_minimal.tar.bz2"))
            self.assertEqual(len(entry["sha256"]), 64)
            int(entry["sha256"], 16)

    def test_detect_platform_maps_host_values(self) -> None:
        self.assertEqual(fetch_cef.detect_platform("win32", "AMD64"), "windows-x86_64")
        self.assertEqual(fetch_cef.detect_platform("win32", "ARM64"), "windows-aarch64")
        self.assertEqual(fetch_cef.detect_platform("linux", "x86_64"), "linux-x86_64")
        self.assertEqual(fetch_cef.detect_platform("darwin", "arm64"), "macos-aarch64")

    def test_unpack_caches_and_replaces_stale_spotify_cache(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            archive_name = "cef_binary_158.0.7+g8900448+chromium-158.0.8127.108_windows64_minimal.tar.bz2"
            src_archive = root / archive_name
            sha256, sha1 = make_synthetic_cef_archive(
                src_archive, archive_name.removesuffix(".tar.bz2"), "windows-x86_64"
            )
            manifest_path = root / "cef-codecs.json"
            manifest_path.write_text(
                json.dumps(
                    {
                        "source": "https://example.invalid",
                        "version": "158.0.7+g8900448+chromium-158.0.8127.108",
                        "cef_version": "158.0.7",
                        "base_url": "https://example.invalid/releases",
                        "platforms": {
                            "windows-x86_64": {
                                "cef_dir": "cef_windows_x86_64",
                                "archive": archive_name,
                                "sha256": sha256,
                            }
                        },
                    }
                ),
                encoding="utf-8",
            )

            cef_cache = root / "cef-cache"
            # Seed a pre-existing Spotify-style cache without our SHA-256 marker.
            stale = cef_cache / "158.0.7" / "cef_windows_x86_64"
            stale.mkdir(parents=True)
            (stale / "libcef.dll").write_bytes(b"spotify-no-codecs")
            (stale / "archive.json").write_text(
                json.dumps({"type": "minimal", "name": archive_name, "sha1": "0" * 40}),
                encoding="utf-8",
            )

            calls = 0

            def fake_download(_url: str, dest_file: Path, expected: str) -> str:
                nonlocal calls
                calls += 1
                self.assertEqual(expected, sha256)
                dest_file.write_bytes(src_archive.read_bytes())
                return sha1

            dest = fetch_cef.prepare_cef(
                cef_cache,
                manifest_path=manifest_path,
                lock_path=None,
                platform_key="windows-x86_64",
                downloader=fake_download,
            )
            self.assertEqual(calls, 1)
            self.assertEqual(dest, stale)
            self.assertEqual((dest / "libcef.dll").read_bytes(), b"fake-libcef-dll")
            self.assertTrue((dest / "bootstrap.exe").is_file())
            self.assertTrue((dest / "icudtl.dat").is_file())
            self.assertTrue((dest / "locales" / "en-US.pak").is_file())
            self.assertTrue((dest / "CMakeLists.txt").is_file())
            self.assertTrue((dest / "include" / "cef_api_versions.h").is_file())
            self.assertTrue((dest / "CREDITS.html").is_file())
            meta = json.loads((dest / "archive.json").read_text(encoding="utf-8"))
            self.assertEqual(meta, {"type": "minimal", "name": archive_name, "sha1": sha1})

            # A second call must reuse the verified cache without downloading again.
            dest2 = fetch_cef.prepare_cef(
                cef_cache,
                manifest_path=manifest_path,
                lock_path=None,
                platform_key="windows-x86_64",
                downloader=fake_download,
            )
            self.assertEqual(dest2, dest)
            self.assertEqual(calls, 1)

    def test_linux_and_macos_layouts(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            linux_name = "cef_binary_158.0.7+g8900448+chromium-158.0.8127.108_linux64_minimal.tar.bz2"
            linux_archive = root / linux_name
            l_sha256, l_sha1 = make_synthetic_cef_archive(
                linux_archive, linux_name.removesuffix(".tar.bz2"), "linux-x86_64"
            )
            l_dest = root / "out" / "158.0.7" / "cef_linux_x86_64"
            fetch_cef.unpack_to_cef_dir(
                linux_archive,
                l_dest,
                "linux-x86_64",
                {"archive": linux_name, "sha256": l_sha256},
                l_sha1,
            )
            self.assertTrue((l_dest / "libcef.so").is_file())
            self.assertTrue((l_dest / "locales" / "en-US.pak").is_file())
            if os.name != "nt":
                self.assertTrue((l_dest / "chrome-sandbox").stat().st_mode & stat.S_IXUSR)

            mac_name = "cef_binary_158.0.7+g8900448+chromium-158.0.8127.108_macosarm64_minimal.tar.bz2"
            mac_archive = root / mac_name
            m_sha256, m_sha1 = make_synthetic_cef_archive(
                mac_archive, mac_name.removesuffix(".tar.bz2"), "macos-aarch64"
            )
            m_dest = root / "out" / "158.0.7" / "cef_macos_aarch64"
            if os.name != "nt":
                fetch_cef.unpack_to_cef_dir(
                    mac_archive,
                    m_dest,
                    "macos-aarch64",
                    {"archive": mac_name, "sha256": m_sha256},
                    m_sha1,
                )
                fw = m_dest / "Chromium Embedded Framework.framework"
                self.assertTrue((fw / "Versions" / "Current").is_symlink())
                self.assertEqual((fw / "Chromium Embedded Framework").read_bytes(), b"fake-framework")
                self.assertTrue((m_dest / "CREDITS.html").is_file())

    def test_version_mismatch_against_cargo_lock_fails(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            fake_lock = root / "Cargo.lock"
            fake_lock.write_text('[[package]]\nname = "cef-dll-sys"\nversion = "159.0.0+159.0.1"\n', encoding="utf-8")
            with self.assertRaisesRegex(RuntimeError, "159.0.1"):
                fetch_cef.load_manifest(fetch_cef.DEFAULT_MANIFEST, lock_path=fake_lock)

    def test_rejects_archive_path_traversal(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            bad_tar = root / "bad.tar.bz2"
            with tarfile.open(bad_tar, "w:bz2") as tar:
                info = tarfile.TarInfo("../escape.txt")
                info.size = 3
                tar.addfile(info, io.BytesIO(b"bad"))
            with self.assertRaisesRegex(RuntimeError, "escapes"):
                fetch_cef._safe_extract_tar(bad_tar, root / "extract")


if __name__ == "__main__":
    unittest.main()
