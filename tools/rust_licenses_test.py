"""Offline tests for tools/rust_licenses.py: which libraries are listed and how texts are grouped."""
import tempfile
import unittest
from pathlib import Path

import rust_licenses

APACHE = "Apache License\nVersion 2.0, January 2004\n"

# What `cargo tree --prefix none --format {p}` prints: the root with its path, repeats marked.
TREE = """tachyon v0.1.0 (C:\\Dev\\tachyon)
a v1.0.0
b v1.0.0
b v1.0.0 (*)
bare v1.0.0
"""


class ShippedLicenses(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        root = Path(self.dir.name)
        packages = []
        for name, files in {
            "tachyon": {"LICENSE": "GPL"},
            "a": {"LICENSE-APACHE": APACHE, "LICENSE-MIT": "Copyright (c) A\n"},
            "b": {"LICENSE-APACHE": APACHE, "README.md": "not a license"},
            "build-only": {"LICENSE": "build tool license"},
            "bare": {},
        }.items():
            folder = root / name
            folder.mkdir()
            (folder / "Cargo.toml").write_text("")
            for file, text in files.items():
                (folder / file).write_text(text)
            packages.append({"id": name, "name": name, "version": "1.0.0" if name != "tachyon" else "0.1.0",
                             "license": "MIT OR Apache-2.0", "repository": f"https://x/{name}",
                             "manifest_path": str(folder / "Cargo.toml")})
        self.metadata = {"packages": packages, "resolve": {"root": "tachyon"}}

    def tearDown(self):
        self.dir.cleanup()

    def test_only_linked_libraries_are_listed(self):
        pairs = rust_licenses.tree_packages(TREE)
        self.assertEqual(pairs, {("tachyon", "0.1.0"), ("a", "1.0.0"), ("b", "1.0.0"), ("bare", "1.0.0")})
        names = [p["name"] for p in rust_licenses.shipped(self.metadata, pairs)]
        self.assertEqual(names, ["a", "b", "bare"])

    def test_a_shared_text_is_written_once_and_a_missing_file_is_named(self):
        packages = rust_licenses.shipped(self.metadata, rust_licenses.tree_packages(TREE))
        text = rust_licenses.render(packages)
        self.assertEqual(text.count("Apache License"), 1)
        self.assertIn("a 1.0.0 (MIT OR Apache-2.0)\nb 1.0.0 (MIT OR Apache-2.0)\n", text)
        self.assertIn("Copyright (c) A", text)
        self.assertNotIn("not a license", text)
        self.assertNotIn("build tool license", text)
        self.assertNotIn("GPL", text)
        self.assertIn("bare 1.0.0 (MIT OR Apache-2.0): https://x/bare", text)


if __name__ == "__main__":
    unittest.main()
