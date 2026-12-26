"""Write the licenses of the Rust libraries built into Tachyon to one text file.

Usage: python tools/rust_licenses.py OUT [--target TRIPLE] [--offline]

Only libraries the shipped binary links are listed: normal dependencies for the target platform,
not build scripts, tests or procedural macros. Each library's own license files are copied in; a text several
libraries share word for word is written once, with all of their names.
"""
import argparse
import hashlib
import json
import subprocess
import sys
from pathlib import Path

LICENSE_NAMES = ("license", "licence", "copying", "notice", "unlicense", "copyright")


def host_target():
    info = subprocess.run(["rustc", "-vV"], capture_output=True, text=True, encoding="utf-8", check=True).stdout
    return next(line.split(":", 1)[1].strip() for line in info.splitlines() if line.startswith("host:"))


def tree_packages(text):
    """The (name, version) pairs in `cargo tree --prefix none --format {p}` output."""
    pairs = set()
    for line in text.splitlines():
        parts = line.split()
        if len(parts) >= 2 and parts[1].startswith("v"):
            pairs.add((parts[0], parts[1][1:]))
    return pairs


def shipped(metadata, pairs):
    """The packages in `pairs` without the root, by name. cargo tree picks them: unlike cargo
    metadata it leaves out features that only tests and build scripts turn on."""
    root = metadata["resolve"]["root"]
    found = [p for p in metadata["packages"] if (p["name"], p["version"]) in pairs and p["id"] != root]
    return sorted(found, key=lambda p: (p["name"], p["version"]))


def license_files(package):
    folder = Path(package["manifest_path"]).parent
    named = package.get("license_file")
    files = [folder / named] if named else []
    files += sorted(f for f in folder.iterdir()
                    if f.is_file() and f.name.lower().startswith(LICENSE_NAMES) and f not in files)
    return [f for f in files if f.is_file()]


def render(packages):
    texts = {}  # digest -> (text, [package labels])
    missing = []
    for package in packages:
        label = f"{package['name']} {package['version']} ({package.get('license') or 'no license field'})"
        files = license_files(package)
        if not files:
            missing.append(f"{label}: {package.get('repository') or 'no repository listed'}")
        for f in files:
            text = f.read_text(encoding="utf-8", errors="replace").strip()
            digest = hashlib.sha256(text.encode()).hexdigest()
            texts.setdefault(digest, (text, []))[1].append(label)
    out = [
        "Licenses of the Rust libraries built into Tachyon",
        f"{len(packages)} libraries. Chromium's are in CREDITS.html, CEF's in CEF-LICENSE.txt.",
        "",
    ]
    for text, labels in sorted(texts.values(), key=lambda t: t[1][0]):
        out += ["=" * 80, *labels, "-" * 80, text, ""]
    if missing:
        out += ["=" * 80, "Libraries that ship no license file; their license is named above each:",
                *missing, ""]
    return "\n".join(out)


def main(argv=None):
    parser = argparse.ArgumentParser()
    parser.add_argument("out")
    parser.add_argument("--target", default=None)
    parser.add_argument("--offline", action="store_true")
    args = parser.parse_args(argv)
    target = args.target or host_target()
    offline = ["--offline"] * args.offline

    def cargo(*command):
        return subprocess.run(["cargo", *command, "--locked", *offline], capture_output=True,
                              text=True, encoding="utf-8", check=True).stdout

    # Normal dependencies only: build scripts, tests and procedural macros run in the compiler.
    linked = cargo("tree", "--target", target, "-e", "normal,no-proc-macro", "--prefix", "none",
                   "--format", "{p}")
    metadata = json.loads(cargo("metadata", "--format-version", "1", "--filter-platform", target))
    packages = shipped(metadata, tree_packages(linked))
    text = render(packages) + "\nChromium CRLSet\n" + Path("assets/CRLSet-LICENSE.txt").read_text(encoding="utf-8")
    Path(args.out).write_text(text, encoding="utf-8", newline="\n")
    print(f"{len(packages)} Rust libraries, {len(text.encode()) / 1024:.0f} KB of license text -> {args.out}")


if __name__ == "__main__":
    sys.exit(main())
