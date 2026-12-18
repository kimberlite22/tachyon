"""Turn a Tachyon crash dump into a readable stack on this PC.

    python tools/crash_stack.py [DUMP] [--threads] [--no-cef]

DUMP defaults to the newest tachyon.exe.*.dmp in %LOCALAPPDATA%\\CrashDumps, where Windows Error
Reporting writes them. Everything fetched is cached under %LOCALAPPDATA%\\TachyonDebug and reused:

- Microsoft's console debugger (cdb) and its engine, taken file by file out of the WinDbg package
  without installing it, each checked for Microsoft's signature;
- the crashed release's tachyon.pdb (published since releases carry tachyon-windows-x64-symbols.zip)
  and its own tachyon.dll, tachyon.exe and libcef.dll when the installed ones are another build;
- CEF's symbols (about 930 MB to fetch, 5.5 GB on disk), only when a CEF frame is on the stack,
  one CEF version at a time;
- Windows symbols from Microsoft's symbol server.

Agent tooling only: Tachyon itself never fetches any of this, and nothing is uploaded.
"""

import argparse
import datetime as dt
import hashlib
import io
import json
import os
import re
import shutil
import struct
import subprocess
import sys
import tarfile
import urllib.error
import urllib.request
import zipfile
from pathlib import Path

REPO = "kimberlite22/tachyon"
BUNDLE = "tachyon-windows-x64.zip"
SYMBOLS = "tachyon-windows-x64-symbols.zip"
WINDBG = "https://aka.ms/windbg/download"
CEF_INDEX = "https://cef-builds.spotifycdn.com/index.json"
CEF_FILES = "https://cef-builds.spotifycdn.com/"
MS_SYMBOLS = "https://msdl.microsoft.com/download/symbols"
AGENT = "tachyon-crash-stack"
DEBUGGER_FILES = [
    "cdb.exe",
    "dbgeng.dll",
    "dbghelp.dll",
    "dbgcore.dll",
    "dbgmodel.dll",
    "symsrv.dll",
    "srcsrv.dll",
    "msdia140.dll",
]
# CEF's own modules in the bundle: their images come from the release, their PDBs from CEF's
# archive. Microsoft's (d3dcompiler_47.dll and the like) come from Microsoft's symbol server.
CEF_MODULES = {
    "libcef.dll",
    "chrome_elf.dll",
    "dxcompiler.dll",
    "libegl.dll",
    "libglesv2.dll",
    "vk_swiftshader.dll",
    "vulkan-1.dll",
}
EXCEPTIONS = {
    0xC0000005: "access violation",
    0xC0000409: "fail-fast or stack buffer overrun",
    0x80000003: "breakpoint (a Chromium CHECK or Rust abort)",
    0xC000001D: "illegal instruction (a Chromium CHECK)",
    0xC00000FD: "stack overflow",
    0xC0000374: "heap corruption",
    0xE06D7363: "C++ exception",
}


def log(message):
    print(message, file=sys.stderr, flush=True)


# ---------------------------------------------------------------------------------------------
# Reading files: minidumps and PE headers


class Module:
    def __init__(self, name, base, size, stamp, version, pdb):
        self.path = name
        self.name = name.replace("/", "\\").rsplit("\\", 1)[-1].lower()
        self.base = base
        self.size = size
        self.stamp = stamp
        self.version = version
        self.pdb = pdb

    def identity(self):
        return (self.stamp, self.size)


class Dump:
    def __init__(self, data):
        if data[:4] != b"MDMP":
            raise ValueError("not a minidump")
        count, directory = struct.unpack_from("<II", data, 8)
        self.modules = []
        self.pid = None
        self.exception = None
        for i in range(count):
            kind, size, rva = struct.unpack_from("<III", data, directory + 12 * i)
            if kind == 4:
                self.modules = list(read_modules(data, rva))
            elif kind == 6:
                thread = struct.unpack_from("<I", data, rva)[0]
                code, _, _, address = struct.unpack_from("<IIQQ", data, rva + 8)
                self.exception = (thread, code, address)
            elif kind == 15 and size >= 12:
                flags, pid = struct.unpack_from("<II", data, rva + 4)
                if flags & 1:
                    self.pid = pid

    def module(self, name):
        return next((m for m in self.modules if m.name == name), None)

    def module_at(self, address):
        return next((m for m in self.modules if m.base <= address < m.base + m.size), None)


def read_string(data, rva):
    length = struct.unpack_from("<I", data, rva)[0]
    return data[rva + 4 : rva + 4 + length].decode("utf-16-le", "replace")


def read_modules(data, rva):
    count = struct.unpack_from("<I", data, rva)[0]
    for i in range(count):
        at = rva + 4 + 108 * i
        base, size, _, stamp, name_rva = struct.unpack_from("<QIIII", data, at)
        ms, ls = struct.unpack_from("<II", data, at + 24 + 8)
        version = f"{ms >> 16}.{ms & 0xFFFF}.{ls >> 16}.{ls & 0xFFFF}"
        cv_size, cv_rva = struct.unpack_from("<II", data, at + 24 + 52)
        pdb = None
        if cv_size >= 24 and data[cv_rva : cv_rva + 4] == b"RSDS":
            pdb = data[cv_rva + 24 : cv_rva + cv_size].split(b"\0", 1)[0].decode("utf-8", "replace")
        yield Module(read_string(data, name_rva), base, size, stamp, version, pdb)


def pe_identity(header):
    """(TimeDateStamp, SizeOfImage) of a PE image, from its first few KB."""
    if header[:2] != b"MZ":
        return None
    pe = struct.unpack_from("<I", header, 0x3C)[0]
    if header[pe : pe + 4] != b"PE\0\0":
        return None
    stamp = struct.unpack_from("<I", header, pe + 8)[0]
    size = struct.unpack_from("<I", header, pe + 24 + 56)[0]
    return (stamp, size)


def file_identity(path):
    try:
        with open(path, "rb") as f:
            return pe_identity(f.read(4096))
    except OSError:
        return None


# ---------------------------------------------------------------------------------------------
# Reading files out of ZIPs on the web, a range at a time


def http(url, headers=None):
    request = urllib.request.Request(url, headers={"User-Agent": AGENT, **(headers or {})})
    return urllib.request.urlopen(request, timeout=60)


class RangeFile(io.RawIOBase):
    """A seekable view of a URL. Sequential reads share one streamed response."""

    def __init__(self, url, fetch=None):
        self.fetch = fetch or self._fetch
        self.origin = url
        self.url, self.size = self._resolve()
        self.pos = 0
        self.stream, self.stream_pos = None, None

    def _resolve(self):
        # GitHub redirects to a signed URL that expires after a few minutes.
        with self.fetch(self.origin, 0, 0) as r:
            return r.geturl(), int(r.headers["Content-Range"].rsplit("/", 1)[1])

    def _open(self, start):
        try:
            return self.fetch(self.url, start, None)
        except urllib.error.HTTPError as e:
            if e.code not in (401, 403, 410) or self.url == self.origin:
                raise
            self.url = self._resolve()[0]
            return self.fetch(self.url, start, None)

    @staticmethod
    def _fetch(url, start, end):
        r = http(url, {"Range": f"bytes={start}-{'' if end is None else end}"})
        if r.status != 206:
            r.close()
            raise OSError(f"{url} does not serve byte ranges")
        return r

    def readable(self):
        return True

    def seekable(self):
        return True

    def tell(self):
        return self.pos

    def seek(self, offset, whence=0):
        self.pos = [offset, self.pos + offset, self.size + offset][whence]
        return self.pos

    def readinto(self, buffer):
        n = min(len(buffer), self.size - self.pos)
        if n <= 0:
            return 0
        if self.stream is None or self.stream_pos != self.pos:
            if self.stream is not None:
                self.stream.close()
            self.stream, self.stream_pos = self._open(self.pos), self.pos
        data = self.stream.read(n)
        if not data:
            raise OSError("connection closed early")
        buffer[: len(data)] = data
        self.pos += len(data)
        self.stream_pos = self.pos
        return len(data)

    def close(self):
        if self.stream is not None:
            self.stream.close()
            self.stream = None
        super().close()


class Window(io.RawIOBase):
    """Part of a seekable file, as a file of its own: a stored ZIP inside a ZIP."""

    def __init__(self, parent, start, size):
        self.parent, self.start, self.size, self.pos = parent, start, size, 0

    def readable(self):
        return True

    def seekable(self):
        return True

    def tell(self):
        return self.pos

    def seek(self, offset, whence=0):
        self.pos = [offset, self.pos + offset, self.size + offset][whence]
        return self.pos

    def readinto(self, buffer):
        n = min(len(buffer), self.size - self.pos)
        if n <= 0:
            return 0
        self.parent.seek(self.start + self.pos)
        data = self.parent.read(n)
        buffer[: len(data)] = data
        self.pos += len(data)
        return len(data)


def open_zip(raw):
    return zipfile.ZipFile(io.BufferedReader(raw, 1 << 16))


def stored_member(archive, name):
    """A member stored uncompressed in `archive`, as a seekable file."""
    info = archive.getinfo(name)
    if info.compress_type != zipfile.ZIP_STORED:
        raise ValueError(f"{name} is compressed")
    raw = archive.fp
    raw.seek(info.header_offset)
    header = raw.read(30)
    name_len, extra_len = struct.unpack_from("<HH", header, 26)
    return Window(raw, info.header_offset + 30 + name_len + extra_len, info.file_size)


def extract(archive, name, dest):
    tmp = dest.with_name(dest.name + ".part")
    with archive.open(name) as src, open(tmp, "wb") as out:
        shutil.copyfileobj(src, out, 1 << 20)
    os.replace(tmp, dest)


def member_identity(archive, name):
    with archive.open(name) as src:
        return pe_identity(src.read(4096))


# ---------------------------------------------------------------------------------------------
# What crashed: Tachyon's version and release


def version_from_log(logs, pid, before):
    """The version Tachyon logged when it started as `pid`, last before `before`."""
    found = None
    for path in logs:
        try:
            lines = path.read_text(encoding="utf-8", errors="replace").splitlines()
        except OSError:
            continue
        version = None
        for line in lines:
            m = re.match(r"\[(\d{4}-\d\d-\d\d \d\d:\d\d:\d\d)[.\d]*\].*\bTachyon (\S+) starting", line)
            if m:
                version = (m.group(1), m.group(2))
                continue
            m = re.match(r"\[(\d{4}-\d\d-\d\d \d\d:\d\d:\d\d)[.\d]*\].*\bpid (\d+),", line)
            if m and version and int(m.group(2)) == pid:
                at = dt.datetime.strptime(m.group(1), "%Y-%m-%d %H:%M:%S")
                if at <= before and (found is None or at > found[0]):
                    found = (at, version[1])
    return found[1] if found else None


def release_url(tag, asset):
    return f"https://github.com/{REPO}/releases/download/{tag}/{asset}"


def releases_after(stamp):
    """Releases published within a day after `stamp`, oldest first."""
    linked = dt.datetime.fromtimestamp(stamp, dt.timezone.utc)
    found = []
    for page in range(1, 11):
        with http(f"https://api.github.com/repos/{REPO}/releases?per_page=100&page={page}") as r:
            batch = json.load(r)
        for release in batch:
            created = dt.datetime.fromisoformat(release["created_at"].replace("Z", "+00:00"))
            if linked <= created <= linked + dt.timedelta(days=1):
                found.append((created, release["tag_name"]))
        if not batch or min(
            dt.datetime.fromisoformat(r["created_at"].replace("Z", "+00:00")) for r in batch
        ) < linked:
            break
    return [tag for _, tag in sorted(found)]


class Release:
    def __init__(self, tag, cache):
        self.tag = tag
        self.dir = cache / "releases" / tag
        self._bundle = None

    def bundle(self):
        if self._bundle is None:
            self._bundle = open_zip(RangeFile(release_url(self.tag, BUNDLE)))
        return self._bundle

    def matches(self, module):
        if file_identity(self.dir / module.name) == module.identity():
            return True
        try:
            return member_identity(self.bundle(), module.name) == module.identity()
        except (KeyError, OSError, urllib.error.URLError):
            return False

    def image(self, module):
        """The release's own copy of `module`, fetched once."""
        path = self.dir / module.name
        if file_identity(path) != module.identity():
            log(f"Fetching {module.name} from {self.tag}...")
            self.dir.mkdir(parents=True, exist_ok=True)
            extract(self.bundle(), module.name, path)
        return path

    def pdb(self):
        """tachyon.pdb, or None for releases from before symbols were published."""
        path = self.dir / "tachyon.pdb"
        if path.is_file():
            return path
        try:
            with http(release_url(self.tag, SYMBOLS)) as r:
                data = r.read()
        except urllib.error.HTTPError as e:
            if e.code == 404:
                return None
            raise
        self.dir.mkdir(parents=True, exist_ok=True)
        extract(zipfile.ZipFile(io.BytesIO(data)), "tachyon.pdb", path)
        return path


def find_release(dump, dump_path, cache, data_dir):
    dll = dump.module("tachyon.dll")
    if dll is None:
        return None, None
    named = re.search(r"\.(\d+)\.dmp$", dump_path.name)
    pid = dump.pid or (int(named.group(1)) if named else None)
    before = dt.datetime.fromtimestamp(dump_path.stat().st_mtime)
    version = version_from_log([data_dir / "old.log", data_dir / "tachyon.log"], pid, before)
    tried = set()
    if version:
        release = Release(f"v{version}", cache)
        tried.add(release.tag)
        if release.matches(dll):
            return version, release
    for tag in releases_after(dll.stamp):
        if tag not in tried:
            release = Release(tag, cache)
            if release.matches(dll):
                return tag.lstrip("v"), release
    return version, None


# ---------------------------------------------------------------------------------------------
# Fetching the debugger and CEF's symbols


def signatures_ok(paths):
    quoted = ",".join("'" + str(p).replace("'", "''") + "'" for p in paths)
    script = (
        f"Get-AuthenticodeSignature -LiteralPath {quoted} | ForEach-Object "
        "{ \"$($_.Status)|$($_.SignerCertificate.Subject)\" }"
    )
    out = subprocess.run(
        ["powershell", "-NoProfile", "-Command", script], capture_output=True, text=True
    ).stdout.splitlines()
    return len(out) == len(paths) and all(
        line.startswith("Valid|") and "O=Microsoft Corporation" in line for line in out
    )


def debugger(cache):
    """cdb.exe, from the cache or taken out of Microsoft's WinDbg package."""
    root = cache / "debugger"
    ready = sorted(root.glob("*/complete"), key=lambda p: p.stat().st_mtime)
    if ready:
        return ready[-1].parent / "cdb.exe"
    with http(WINDBG) as r:
        manifest = r.read().decode("utf-8-sig")
    m = re.search(r'<MainBundle[^>]*Version="([^"]+)"[^>]*Uri="([^"]+)"', manifest) or re.search(
        r'<MainBundle[^>]*Uri="([^"]+)"[^>]*Version="([^"]+)"', manifest
    )
    if not m:
        raise RuntimeError("cannot read the WinDbg package manifest")
    version, url = (m.group(1), m.group(2)) if "://" in m.group(2) else (m.group(2), m.group(1))
    log(f"Fetching cdb {version} from Microsoft's WinDbg package (about 8 MB)...")
    dest = root / version
    dest.mkdir(parents=True, exist_ok=True)
    bundle = open_zip(RangeFile(url))
    package = open_zip(stored_member(bundle, "windbg_win-x64.msix"))
    paths = []
    for name in DEBUGGER_FILES:
        path = dest / name
        extract(package, f"amd64/{name}", path)
        paths.append(path)
    if not signatures_ok(paths):
        shutil.rmtree(dest, ignore_errors=True)
        raise RuntimeError("the debugger files are not signed by Microsoft")
    (dest / "complete").write_text(version)
    return dest / "cdb.exe"


class Progress(io.RawIOBase):
    """Hashes and reports a download as tarfile reads it."""

    def __init__(self, stream, size):
        self.stream, self.size, self.done, self.shown = stream, size, 0, -1
        self.sha1 = hashlib.sha1()

    def readable(self):
        return True

    def readinto(self, buffer):
        data = self.stream.read(len(buffer))
        buffer[: len(data)] = data
        self.sha1.update(data)
        self.done += len(data)
        tenth = self.done * 10 // max(self.size, 1)
        if tenth != self.shown:
            self.shown = tenth
            log(f"  {self.done >> 20} of {self.size >> 20} MB")
        return len(data)


def cef_folder(cache, version):
    """Where CEF's PDBs for libcef `version` ("158.0.7.0") live."""
    return cache / "cef" / ".".join(version.split(".")[:3])


def cef_symbols(cache, version):
    """The folder holding CEF's PDBs for libcef `version`, fetched once."""
    dest = cef_folder(cache, version)
    root, key = dest.parent, dest.name
    if (dest / "complete").is_file():
        return dest
    with http(CEF_INDEX) as r:
        index = json.load(r)
    build = next(
        (b for b in index["windows64"]["versions"] if b["cef_version"].startswith(key + "+")), None
    )
    file = build and next((f for f in build["files"] if f["type"] == "release_symbols"), None)
    if not file:
        raise RuntimeError(f"CEF {key} has no published Windows symbols")
    # One CEF version at a time: each is 5.5 GB.
    if root.is_dir():
        for old in root.iterdir():
            shutil.rmtree(old, ignore_errors=True)
    dest.mkdir(parents=True)
    log(f"Fetching CEF {build['cef_version']} symbols ({file['size'] >> 20} MB, once per CEF version)...")
    url = CEF_FILES + urllib.request.quote(file["name"])
    with http(url) as r:
        stream = Progress(r, file["size"])
        with tarfile.open(fileobj=io.BufferedReader(stream, 1 << 20), mode="r|bz2") as tar:
            for member in tar:
                name = member.name.rsplit("/", 1)[-1]
                if member.isfile() and name.lower().endswith(".pdb"):
                    log(f"  unpacking {name}")
                    src = tar.extractfile(member)
                    with open(dest / (name + ".part"), "wb") as out:
                        shutil.copyfileobj(src, out, 1 << 20)
                    os.replace(dest / (name + ".part"), dest / name)
        while stream.read(1 << 20):
            pass
    if stream.sha1.hexdigest() != file["sha1"]:
        shutil.rmtree(dest, ignore_errors=True)
        raise RuntimeError("CEF symbols failed their SHA-1 check")
    (dest / "complete").write_text(build["cef_version"])
    return dest


# ---------------------------------------------------------------------------------------------
# Running the debugger

BEGIN, END = "TACHYON-STACK-BEGIN", "TACHYON-STACK-END"


def stack_modules(text):
    """The modules named on the frames of `kn` output."""
    found = set()
    for line in text.splitlines():
        m = re.match(r"\s*[0-9a-f]{2,}\s+[0-9a-f`]{8,}\s+[0-9a-f`]{8,}\s+(\S+)", line)
        if m:
            found.add(re.split(r"[!+]", m.group(1), 1)[0].lower())
    return found


def shorten(line):
    """Collapses template arguments, which can run to thousands of characters, to <...>."""
    out, depth = [], 0
    for ch in line:
        if ch == "<":
            if depth == 0:
                out.append("<...")
            depth += 1
        elif ch == ">" and depth:
            depth -= 1
            if depth == 0:
                out.append(">")
        elif depth == 0:
            out.append(ch)
    return line if depth else "".join(out)


def run_cdb(cdb, dump, symbols, images, threads):
    stack = "~*kn 60" if threads else ".ecxr; kn 100"
    commands = f'.printf "{BEGIN}\\n"; {stack}; .printf "{END}\\n"; q'
    env = {k: v for k, v in os.environ.items() if not k.upper().startswith("_NT_")}
    result = subprocess.run(
        [str(cdb), "-z", str(dump), "-y", ";".join(symbols), "-i", ";".join(images), "-lines", "-c", commands],
        capture_output=True,
        text=True,
        errors="replace",
        env=env,
        timeout=30 * 60,
    )
    # cdb also echoes the command line, so the markers count only as lines of their own.
    m = re.search(rf"^{BEGIN}\r?\n(.*?)^{END}\r?$", result.stdout, re.M | re.S)
    if not m:
        raise RuntimeError(f"cdb failed:\n{result.stdout[-3000:]}{result.stderr[-2000:]}")
    return m.group(1).rstrip()


def describe(dump):
    if not dump.exception:
        return "No exception record (not a crash dump?)"
    thread, code, address = dump.exception
    name = EXCEPTIONS.get(code, "exception")
    module = dump.module_at(address)
    where = f"{module.name}+{address - module.base:#x}" if module else f"{address:#x}"
    return f"Exception {code:08x} ({name}) at {where} on thread {thread:#x}"


def main(argv=None):
    parser = argparse.ArgumentParser(description="Readable stack from a Tachyon crash dump.")
    parser.add_argument("dump", nargs="?", help="default: the newest Tachyon dump")
    parser.add_argument("--threads", action="store_true", help="every thread, for hangs")
    parser.add_argument("--no-cef", action="store_true", help="skip CEF's 930 MB of symbols")
    parser.add_argument("--full-names", action="store_true", help="keep template arguments")
    parser.add_argument("--clean", action="store_true", help="delete everything this tool cached")
    args = parser.parse_args(argv)
    if os.name != "nt":
        sys.exit("crash_stack.py reads Windows dumps with Windows' debugger")
    local = Path(os.environ["LOCALAPPDATA"])
    cache = local / "TachyonDebug"
    if args.clean:
        shutil.rmtree(cache, ignore_errors=True)
        print(f"Deleted {cache}")
        return
    data_dir = local / "Tachyon"
    if args.dump:
        dump_path = Path(args.dump)
    else:
        dumps = sorted((local / "CrashDumps").glob("tachyon.exe.*.dmp"), key=lambda p: p.stat().st_mtime)
        if not dumps:
            sys.exit("No Tachyon dump in %LOCALAPPDATA%\\CrashDumps")
        dump_path = dumps[-1]
    dump = Dump(dump_path.read_bytes())
    when = dt.datetime.fromtimestamp(dump_path.stat().st_mtime).strftime("%Y-%m-%d %H:%M:%S")
    print(f"Dump: {dump_path} ({when}, process {dump.pid})")
    print(describe(dump))

    version, release = find_release(dump, dump_path, cache, data_dir)
    images = []
    symbols = []
    installed = data_dir / "bin"
    for name in ("tachyon.dll", "tachyon.exe"):
        module = dump.module(name)
        if module and file_identity(installed / name) == module.identity():
            images.append(str(installed))
        elif module and release:
            images.append(str(release.image(module).parent))
    pdb = release.pdb() if release else None
    if pdb:
        symbols.append(str(pdb.parent))
    status = (
        "with symbols" if pdb else "no symbols published for it" if release else "no matching release"
    )
    print(f"Tachyon {version or 'unknown version'} ({release.tag if release else 'no release'}, {status})")

    libcef = dump.module("libcef.dll")
    # Already fetched, CEF's symbols cost nothing and name the bootstrap's frames too.
    if libcef and (cef_folder(cache, libcef.version) / "complete").is_file():
        symbols.append(str(cef_folder(cache, libcef.version)))
    store = cache / "symbols"
    server = f"srv*{store}*{MS_SYMBOLS}"
    windows = os.path.join(os.environ.get("SystemRoot", r"C:\Windows"), "System32")
    cdb = debugger(cache)
    paths = lambda: (symbols + [server], list(dict.fromkeys(images)) + [windows, server])
    text = run_cdb(cdb, dump_path, *paths(), args.threads)
    cef = stack_modules(text) & {m.split(".")[0] for m in CEF_MODULES}
    if cef and not args.no_cef:
        before = paths()
        for module in (dump.module(n) for n in CEF_MODULES):
            if not module or module.name.split(".")[0] not in cef:
                continue
            if file_identity(installed / module.name) == module.identity():
                images.append(str(installed))
            elif release:
                images.append(str(release.image(module).parent))
        if libcef and str(cef_folder(cache, libcef.version)) not in symbols:
            symbols.append(str(cef_symbols(cache, libcef.version)))
        if paths() != before:
            text = run_cdb(cdb, dump_path, *paths(), args.threads)
    print()
    print(text if args.full_names else "\n".join(map(shorten, text.splitlines())))


if __name__ == "__main__":
    main()
