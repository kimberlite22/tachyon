"""Fetch and unpack a SHA-256-verified CEF minimal build with proprietary codecs.

Populates CEF_PATH in the exact layout that cef-dll-sys (download-cef) expects so Cargo links
and packages the codec-enabled build instead of downloading Spotify's codec-free archive.
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import shutil
import sys
import tarfile
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_MANIFEST = Path(__file__).resolve().with_name("cef-codecs.json")
SHA256_MARKER = ".tachyon-cef-sha256"
REQUIRED_MEMBERS = ("CMakeLists.txt", "cmake", "include", "libcef_dll", "CREDITS.html")
RETRY_STATUSES = {429, 500, 502, 503, 504}


def detect_platform(sys_platform: str | None = None, machine: str | None = None) -> str:
    plat = (sys_platform or sys.platform).lower()
    if plat == "win32":
        os_name = "windows"
    elif plat == "darwin":
        os_name = "macos"
    elif plat.startswith("linux"):
        os_name = "linux"
    else:
        raise RuntimeError(f"Unsupported OS for CEF fetch: {plat}")

    raw_arch = (machine or platform.machine()).lower()
    if raw_arch in ("amd64", "x86_64"):
        arch = "x86_64"
    elif raw_arch in ("arm64", "aarch64"):
        arch = "aarch64"
    else:
        raise RuntimeError(f"Unsupported architecture for CEF fetch: {raw_arch}")

    return f"{os_name}-{arch}"


def locked_cef_version(lock_path: Path) -> str:
    """Return the CEF runtime version pinned by cef-dll-sys in Cargo.lock (e.g. 158.0.7)."""
    in_pkg = False
    for raw in lock_path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if line == "[[package]]":
            in_pkg = False
        elif line == 'name = "cef-dll-sys"':
            in_pkg = True
        elif in_pkg and line.startswith('version = "') and line.endswith('"'):
            full = line[len('version = "') : -1]
            return full.split("+", 1)[1] if "+" in full else full
    raise RuntimeError(f"Could not find cef-dll-sys version in {lock_path}")


def load_manifest(manifest_path: Path, lock_path: Path | None = None) -> dict:
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    cef_version = manifest["cef_version"]
    version = manifest["version"]
    if not version.startswith(f"{cef_version}+"):
        raise RuntimeError(
            f"Manifest version {version!r} does not start with cef_version {cef_version!r}"
        )
    if lock_path is not None:
        locked = locked_cef_version(lock_path)
        if locked != cef_version:
            raise RuntimeError(
                f"Cargo.lock pins cef-dll-sys CEF {locked}, but {manifest_path.name} pins "
                f"{cef_version}. Update {manifest_path.name} to match Cargo.lock."
            )
    return manifest


def sentinel_path(dest: Path, platform_key: str) -> Path:
    os_name = platform_key.split("-", 1)[0]
    if os_name == "windows":
        return dest / "libcef.dll"
    if os_name == "linux":
        return dest / "libcef.so"
    if os_name == "macos":
        return dest / "Chromium Embedded Framework.framework"
    raise RuntimeError(f"Unsupported platform key: {platform_key}")


def is_cached(dest: Path, platform_key: str, entry: dict) -> bool:
    marker = dest / SHA256_MARKER
    archive_json = dest / "archive.json"
    if not (marker.is_file() and archive_json.is_file() and sentinel_path(dest, platform_key).exists()):
        return False
    if marker.read_text(encoding="utf-8").strip().lower() != entry["sha256"].lower():
        return False
    try:
        meta = json.loads(archive_json.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return False
    return meta.get("type") == "minimal" and meta.get("name") == entry["archive"]


def download_archive(url: str, dest_file: Path, expected_sha256: str, attempts: int = 3) -> str:
    """Download `url` to `dest_file`, verify SHA-256, and return its SHA-1 hex digest."""
    last_error: Exception | None = None
    for attempt in range(1, attempts + 1):
        sha256 = hashlib.sha256()
        sha1 = hashlib.sha1()
        try:
            req = urllib.request.Request(url, headers={"User-Agent": "tachyon-fetch-cef"})
            with urllib.request.urlopen(req, timeout=120) as resp, dest_file.open("wb") as out:
                while True:
                    chunk = resp.read(1 << 20)
                    if not chunk:
                        break
                    out.write(chunk)
                    sha256.update(chunk)
                    sha1.update(chunk)
            actual = sha256.hexdigest().lower()
            if actual != expected_sha256.lower():
                dest_file.unlink(missing_ok=True)
                raise RuntimeError(
                    f"SHA-256 mismatch for {dest_file.name}: expected {expected_sha256}, got {actual}"
                )
            return sha1.hexdigest().lower()
        except urllib.error.HTTPError as err:
            dest_file.unlink(missing_ok=True)
            if err.code not in RETRY_STATUSES or attempt == attempts:
                raise
            last_error = err
        except (urllib.error.URLError, TimeoutError, OSError) as err:
            dest_file.unlink(missing_ok=True)
            if attempt == attempts:
                raise
            last_error = err
        wait = 5 * attempt
        print(f"Download attempt {attempt} failed ({last_error}); retrying in {wait}s...", flush=True)
        time.sleep(wait)
    raise RuntimeError(f"Failed to download {url}: {last_error}")


def _safe_extract_tar(archive_path: Path, target_dir: Path) -> None:
    root = target_dir.resolve()
    with tarfile.open(archive_path, mode="r:bz2") as tar:
        for member in tar.getmembers():
            member_path = (root / member.name).resolve()
            if member_path != root and root not in member_path.parents:
                raise RuntimeError(f"Archive member escapes target directory: {member.name}")
            if member.issym():
                link_target = (member_path.parent / member.linkname).resolve()
                if link_target != root and root not in link_target.parents:
                    raise RuntimeError(
                        f"Archive symlink escapes target directory: {member.name} -> {member.linkname}"
                    )
            elif member.islnk():
                link_target = (root / member.linkname).resolve()
                if link_target != root and root not in link_target.parents:
                    raise RuntimeError(
                        f"Archive hardlink escapes target directory: {member.name} -> {member.linkname}"
                    )
        if hasattr(tarfile, "tar_filter"):
            tar.extractall(path=root, filter="tar")
        else:
            tar.extractall(path=root)


def unpack_to_cef_dir(
    archive_path: Path,
    dest: Path,
    platform_key: str,
    entry: dict,
    sha1_hex: str,
) -> None:
    """Unpack a CEF minimal .tar.bz2 into `dest` matching download-cef's directory layout."""
    os_name = platform_key.split("-", 1)[0]
    parent = dest.parent
    parent.mkdir(parents=True, exist_ok=True)
    extract_dir = Path(tempfile.mkdtemp(prefix=".cef-extract-", dir=parent))
    staging_dir = Path(tempfile.mkdtemp(prefix=".cef-stage-", dir=parent))
    old_dir: Path | None = None
    try:
        # Remove the empty staging dir so moving Release/ into it is a single rename.
        staging_dir.rmdir()
        _safe_extract_tar(archive_path, extract_dir)

        expected_top = extract_dir / entry["archive"].removesuffix(".tar.bz2")
        if expected_top.is_dir():
            top = expected_top
        else:
            children = [p for p in extract_dir.iterdir() if p.is_dir()]
            if len(children) != 1:
                raise RuntimeError(f"Expected one top-level folder in {archive_path.name}, found {len(children)}")
            top = children[0]

        release_dir = top / "Release"
        if not release_dir.is_dir():
            raise RuntimeError(f"Missing Release directory in {archive_path.name}")
        shutil.move(str(release_dir), str(staging_dir))

        if os_name != "macos":
            resources = top / "Resources"
            if not resources.is_dir():
                raise RuntimeError(f"Missing Resources directory in {archive_path.name}")
            for child in resources.iterdir():
                shutil.move(str(child), str(staging_dir / child.name))

        for name in REQUIRED_MEMBERS:
            src = top / name
            if not src.exists():
                raise RuntimeError(f"Missing {name} in {archive_path.name}")
            shutil.move(str(src), str(staging_dir / name))

        archive_meta = {"type": "minimal", "name": entry["archive"], "sha1": sha1_hex}
        (staging_dir / "archive.json").write_text(
            json.dumps(archive_meta, indent=2) + "\n", encoding="utf-8"
        )
        (staging_dir / SHA256_MARKER).write_text(entry["sha256"].lower() + "\n", encoding="utf-8")

        if dest.exists():
            old_dir = parent / f".cef-old-{os.getpid()}-{time.time_ns()}"
            dest.rename(old_dir)
        staging_dir.rename(dest)
    except Exception:
        if old_dir is not None and old_dir.exists() and not dest.exists():
            old_dir.rename(dest)
        raise
    finally:
        if old_dir is not None and old_dir.exists():
            shutil.rmtree(old_dir, ignore_errors=True)
        if staging_dir.exists():
            shutil.rmtree(staging_dir, ignore_errors=True)
        shutil.rmtree(extract_dir, ignore_errors=True)


def prepare_cef(
    cef_path: Path,
    manifest_path: Path = DEFAULT_MANIFEST,
    lock_path: Path | None = REPO_ROOT / "Cargo.lock",
    platform_key: str | None = None,
    downloader=download_archive,
) -> Path:
    manifest = load_manifest(manifest_path, lock_path=lock_path)
    plat = platform_key or detect_platform()
    platforms = manifest["platforms"]
    if plat not in platforms:
        raise RuntimeError(f"Platform {plat!r} is not listed in {manifest_path.name}")
    entry = platforms[plat]
    version_dir = cef_path / manifest["cef_version"]
    dest = version_dir / entry["cef_dir"]

    if is_cached(dest, plat, entry):
        print(f"Using cached CEF with proprietary codecs: {dest}", flush=True)
        return dest

    version_dir.mkdir(parents=True, exist_ok=True)
    url = f"{manifest['base_url'].rstrip('/')}/{urllib.parse.quote(entry['archive'])}"
    print(f"Downloading CEF {manifest['version']} ({plat}) with proprietary codecs...", flush=True)
    fd, tmp_name = tempfile.mkstemp(prefix=".cef-archive-", suffix=".tar.bz2", dir=version_dir)
    os.close(fd)
    archive_file = Path(tmp_name)
    try:
        sha1_hex = downloader(url, archive_file, entry["sha256"])
        print(f"Verified SHA-256 ({entry['sha256'][:12]}...); unpacking into {dest}", flush=True)
        unpack_to_cef_dir(archive_file, dest, plat, entry, sha1_hex)
    finally:
        archive_file.unlink(missing_ok=True)

    print(f"Prepared CEF with proprietary codecs at {dest}", flush=True)
    return dest


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--cef-path",
        default=os.environ.get("CEF_PATH", ""),
        help="Destination CEF_PATH directory (defaults to CEF_PATH env var)",
    )
    parser.add_argument(
        "--platform",
        default=None,
        help="Target platform key (defaults to current host, e.g. windows-x86_64)",
    )
    parser.add_argument(
        "--manifest",
        type=Path,
        default=DEFAULT_MANIFEST,
        help="Path to cef-codecs.json manifest",
    )
    args = parser.parse_args(argv)
    if not args.cef_path:
        parser.error("Set CEF_PATH or pass --cef-path")
    prepare_cef(Path(args.cef_path), manifest_path=args.manifest, platform_key=args.platform)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
