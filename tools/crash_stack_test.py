"""Offline checks for crash_stack.py: dumps, PE headers, ZIPs read by range, logs and stacks."""

import datetime as dt
import io
import json
import ssl
import struct
import tempfile
import unittest
import unittest.mock
import urllib.error
import zipfile
from pathlib import Path

import crash_stack as cs


def pe_header(stamp, size):
    header = bytearray(4096)
    header[:2] = b"MZ"
    struct.pack_into("<I", header, 0x3C, 0x80)
    header[0x80:0x84] = b"PE\0\0"
    struct.pack_into("<I", header, 0x80 + 8, stamp)
    struct.pack_into("<I", header, 0x80 + 24 + 56, size)
    return bytes(header)


def minidump(modules, pid, exception):
    """A minidump with a module list, misc info and an exception stream."""
    body = bytearray()
    base = 32 + 3 * 12

    def put(data):
        at = base + len(body)
        body.extend(data)
        return at

    names = [put(struct.pack("<I", len(n) * 2) + n.encode("utf-16-le")) for n, *_ in modules]
    cvs = [put(b"RSDS" + bytes(range(1, 17)) + struct.pack("<I", 1) + pdb.encode() + b"\0") for *_, pdb in modules]
    module_list = struct.pack("<I", len(modules))
    for (name, start, size, stamp, version, pdb), name_rva, cv_rva in zip(modules, names, cvs):
        a, b, c, d = map(int, version.split("."))
        fixed = struct.pack("<13I", 0xFEEF04BD, 0, a << 16 | b, c << 16 | d, *[0] * 9)
        cv = struct.pack("<II", 24 + len(pdb) + 1, cv_rva)
        module_list += struct.pack("<QIIII", start, size, 0, stamp, name_rva) + fixed + cv + bytes(24)
    modules_rva = put(module_list)
    thread, code, address = exception
    exc = struct.pack("<IIIIQQII", thread, 0, code, 0, 0, address, 0, 0) + bytes(15 * 8 + 8)
    exception_rva = put(exc)
    misc_rva = put(struct.pack("<IIII", 24, 1, pid, 0) + bytes(8))
    header = b"MDMP" + struct.pack("<IIIIIQ", 0xA793, 3, 32, 0, 0, 0)
    directory = struct.pack(
        "<9I",
        4, len(module_list), modules_rva,
        6, len(exc), exception_rva,
        15, 24, misc_rva,
    )
    return header + directory + bytes(body)


class Served:
    """An in-memory file served by byte range, as the web serves release assets."""

    def __init__(self, data):
        self.data, self.requests = data, 0

    def fetch(self, url, start, end):
        self.requests += 1
        data, size = self.data, len(self.data)

        class Response(io.BytesIO):
            headers = {"Content-Range": f"bytes {start}-{end}/{size}"}

            def geturl(self):
                return url

        return Response(data[start : None if end is None else end + 1])


class DumpTest(unittest.TestCase):
    def test_reads_modules_process_and_exception(self):
        data = minidump(
            [
                ("C:\\Tachyon\\bin\\tachyon.exe", 0x7FF700000000, 0x410000, 0x6B0E06C1, "158.0.7.0", "bootstrap.exe.pdb"),
                ("C:\\Tachyon\\bin\\libcef.dll", 0x7FFEDF6C0000, 0x12000000, 0x6B0E06C1, "158.0.7.0", "libcef.dll.pdb"),
            ],
            35380,
            (0x38EC, 0xC0000005, 0x7FFEDF6C0000 + 0x442C70),
        )
        dump = cs.Dump(data)
        self.assertEqual(dump.pid, 35380)
        libcef = dump.module("libcef.dll")
        self.assertEqual(libcef.version, "158.0.7.0")
        self.assertEqual(libcef.pdb, "libcef.dll.pdb")
        self.assertEqual(libcef.guid, bytes(range(1, 17)))
        self.assertEqual(libcef.age, 1)
        self.assertEqual(libcef.identity(), (0x6B0E06C1, 0x12000000))
        self.assertEqual(
            cs.describe(dump),
            "Exception c0000005 (access violation) at libcef.dll+0x442c70 on thread 0x38ec",
        )

    def test_rejects_other_files(self):
        with self.assertRaises(ValueError):
            cs.Dump(b"PK\3\4" + bytes(64))


class PeTest(unittest.TestCase):
    def test_reads_link_time_and_image_size(self):
        self.assertEqual(cs.pe_identity(pe_header(0x12345678, 0x1A2B000)), (0x12345678, 0x1A2B000))
        self.assertIsNone(cs.pe_identity(bytes(4096)))


class RemoteZipTest(unittest.TestCase):
    def test_extracts_from_a_stored_zip64_package_inside_a_bundle(self):
        package = io.BytesIO()
        with zipfile.ZipFile(package, "w", zipfile.ZIP_DEFLATED) as z:
            with z.open("amd64/cdb.exe", "w", force_zip64=True) as f:
                f.write(pe_header(7, 0x5000) + bytes(1 << 20))
            z.writestr("amd64/winext/ext.dll", b"x" * 1000)
        bundle = io.BytesIO()
        with zipfile.ZipFile(bundle, "w", zipfile.ZIP_STORED) as z:
            z.writestr("windbg_win-arm64.msix", b"a" * 5000)
            z.writestr("windbg_win-x64.msix", package.getvalue())
        served = Served(bundle.getvalue())
        outer = cs.open_zip(cs.RangeFile("https://example.invalid/windbg.msixbundle", served.fetch))
        inner = cs.open_zip(cs.stored_member(outer, "windbg_win-x64.msix"))
        self.assertEqual(cs.member_identity(inner, "amd64/cdb.exe"), (7, 0x5000))
        with tempfile.TemporaryDirectory() as tmp:
            dest = Path(tmp) / "cdb.exe"
            cs.extract(inner, "amd64/cdb.exe", dest)
            self.assertEqual(cs.file_identity(dest), (7, 0x5000))
            self.assertEqual(dest.stat().st_size, 4096 + (1 << 20))
        # Sequential reads share a response instead of one request per buffer.
        self.assertLess(served.requests, 30)

    def test_close_does_not_fail_when_resolve_errors(self):
        def failing_fetch(url, start, end):
            raise urllib.error.URLError("expired cert")

        with self.assertRaises(urllib.error.URLError):
            cs.RangeFile("https://example.invalid/asset.zip", failing_fetch)


class ResiliencyTest(unittest.TestCase):
    def test_http_falls_back_to_certifi_on_ssl_verify_error(self):
        old_ctx = cs._CERTIFI_CONTEXT
        cs._CERTIFI_CONTEXT = None
        calls = []

        def fake_opener(request, timeout=60, context=None):
            calls.append(context)
            if context is None:
                raise urllib.error.URLError(ssl.SSLCertVerificationError("certificate has expired"))
            return io.BytesIO(b"ok")

        try:
            with unittest.mock.patch.object(cs, "_certifi_context", return_value="fake-ctx"):
                resp = cs.http("https://example.invalid/data", opener=fake_opener)
                self.assertEqual(resp.read(), b"ok")
            self.assertEqual(calls, [None, "fake-ctx"])
        finally:
            cs._CERTIFI_CONTEXT = old_ctx

    def test_debugger_reuses_installed_windows_kits_cdb(self):
        with tempfile.TemporaryDirectory() as tmp:
            cdb = Path(tmp) / "cdb.exe"
            cdb.write_bytes(b"")
            found = cs.debugger(Path(tmp) / "empty-cache", installed=[cdb])
            self.assertEqual(found, cdb)

    def test_skips_spotify_symbols_for_anomalyco_cef_build(self):
        with tempfile.TemporaryDirectory() as tmp:
            codecs = Path(tmp) / "cef-codecs.json"
            codecs.write_text(
                json.dumps({"source": "https://github.com/anomalyco/cef-builds", "cef_version": "158.0.7"}),
                encoding="utf-8",
            )
            reason = cs.cef_symbol_mismatch_reason("158.0.7.0", codecs_path=codecs)
            self.assertIsNotNone(reason)
            self.assertIn("anomalyco/cef-builds", reason)
            self.assertIn("--force-cef-symbols", reason)
            self.assertIsNone(cs.cef_symbol_mismatch_reason("157.0.1.0", codecs_path=codecs))

            codecs.write_text(
                json.dumps({"source": "https://cef-builds.spotifycdn.com", "cef_version": "158.0.7"}),
                encoding="utf-8",
            )
            self.assertIsNone(cs.cef_symbol_mismatch_reason("158.0.7.0", codecs_path=codecs))

    def test_cached_cef_matches_checks_pdb_guid_and_age(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            (folder / "complete").write_text("158.0.7", encoding="utf-8")
            guid = bytes(range(1, 17))
            # Minimal MSF 7.00 PDB with 2 streams (stream 1 = PDB Info Stream).
            block = 512
            blocks = [bytearray(block) for _ in range(4)]
            magic = b"Microsoft C/C++ MSF 7.00\r\n\x1aDS\0\0\0"
            blocks[0][:32] = magic
            # stream dir is 20 bytes in block 2, block map is in block 1
            struct.pack_into("<IIIIII", blocks[0], 32, block, 0, 4, 20, 0, 1)
            struct.pack_into("<I", blocks[1], 0, 2)
            # dir: num_streams=2, sizes=[0, 28], stream 1 block=[3]
            struct.pack_into("<IIIII", blocks[2], 0, 2, 0, 28, 3, 0)
            struct.pack_into("<III", blocks[3], 0, 20000404, 0, 7)
            blocks[3][12:28] = guid
            (folder / "libcef.dll.pdb").write_bytes(b"".join(blocks))

            same = cs.Module("libcef.dll", 0, 1, 1, "158.0.7.0", "libcef.dll.pdb", guid=guid, age=7)
            wrong_age = cs.Module("libcef.dll", 0, 1, 1, "158.0.7.0", "libcef.dll.pdb", guid=guid, age=8)
            wrong_guid = cs.Module("libcef.dll", 0, 1, 1, "158.0.7.0", "libcef.dll.pdb", guid=bytes(16), age=7)
            self.assertTrue(cs.cached_cef_matches(folder, same))
            self.assertFalse(cs.cached_cef_matches(folder, wrong_age))
            self.assertFalse(cs.cached_cef_matches(folder, wrong_guid))


class LogTest(unittest.TestCase):
    def test_finds_the_version_that_ran_as_the_process(self):
        lines = [
            "[2026-12-17 10:00:00.001] INFO  app.rs:360 Tachyon 0.1.0.280 starting; data dir X",
            "[2026-12-17 10:00:00.002] INFO  app.rs:365 pid 35380, exe X, Windows 11",
            "[2026-12-18 00:37:40.340] INFO  app.rs:360 Tachyon 0.1.0.288 starting; data dir X",
            "[2026-12-18 00:37:40.340] INFO  app.rs:365 pid 35380, exe X, Windows 11",
            "[2026-12-18 01:48:20.267] INFO  app.rs:360 Tachyon 0.1.0.289 starting; data dir X",
            "[2026-12-18 01:48:20.268] INFO  app.rs:365 pid 34200, exe X, Windows 11",
        ]
        with tempfile.TemporaryDirectory() as tmp:
            log = Path(tmp) / "tachyon.log"
            log.write_text("\n".join(lines), encoding="utf-8")
            crash = dt.datetime(2026, 12, 18, 1, 48, 11)
            self.assertEqual(cs.version_from_log([Path(tmp) / "old.log", log], 35380, crash), "0.1.0.288")
            self.assertEqual(cs.version_from_log([log], 35380, dt.datetime(2026, 12, 17, 12)), "0.1.0.280")
            self.assertIsNone(cs.version_from_log([log], 34200, crash))


class StackTest(unittest.TestCase):
    def test_names_the_modules_on_the_frames(self):
        text = """libcef!cef_time_from_basetime+0x378d0:
00007ffe`dfb02c70 8b4108          mov     eax,dword ptr [rcx+8] ds:00000000`00000008=????????
 # Child-SP          RetAddr               Call Site
00 00000083`bc7792d8 00007ffe`e8927a33     libcef!cef_time_from_basetime+0x378d0
2b 00000083`bc77b5f0 00007fff`2785604f     tachyon!tachyon::app::App::handle+0x58 [src\\app.rs @ 2684]
39 00000083`bc77edd0 00007ff7`6cfa1e92     tachyon_exe+0x1e31a
3c 00000083`bc77fe20 00000000`00000000     ntdll!RtlUserThreadStart+0x2c"""
        self.assertEqual(cs.stack_modules(text), {"libcef", "tachyon", "tachyon_exe", "ntdll"})

    def test_shortens_template_arguments_only(self):
        frame = (
            "10 00000083`bc7799c0 00007ffe`e70ee5c9     libcef!base::internal::Invoker<base::internal::"
            "FunctorTraits<void (A::*&&)(B<C>)>,D>::RunOnce+0x77 [Y:\\src\\bind_internal.h @ 982]"
        )
        self.assertEqual(
            cs.shorten(frame),
            "10 00000083`bc7799c0 00007ffe`e70ee5c9     libcef!base::internal::Invoker<...>::RunOnce+0x77"
            " [Y:\\src\\bind_internal.h @ 982]",
        )
        self.assertEqual(cs.shorten("libcef!a::operator<+0x1"), "libcef!a::operator<+0x1")
        self.assertEqual(cs.shorten("tachyon!x->y+0x2"), "tachyon!x->y+0x2")


if __name__ == "__main__":
    unittest.main()
