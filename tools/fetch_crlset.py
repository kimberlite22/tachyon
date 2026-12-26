"""Refresh the revocation data in release builds. The browser never fetches it."""
import hashlib
import io
import json
from pathlib import Path
import struct
import subprocess
import tempfile
import time
import urllib.request
import zipfile

# Chromium's chrome/browser/component_updater/crl_set_component_installer.cc
SIGNER = bytes.fromhex("75daf8cb77684033654c97e5c51bcd817b1eeb112ce1a4338cf5725eedb84397")
COMPONENT = "".join(chr(ord("a") + int(n, 16)) for n in SIGNER[:16].hex())
CHROMIUM = json.loads(Path("tools/cef-codecs.json").read_text())["version"].split("chromium-")[1]
URL = ("https://clients2.google.com/service/update2/crx?response=redirect"
       f"&acceptformat=crx3&prodversion={CHROMIUM}&x=id%3D{COMPONENT}%26uc")


def fields(data):
    """The length-delimited protobuf fields of Chromium's crx3.proto."""
    pos = 0

    def varint():
        nonlocal pos
        value = shift = 0
        while True:
            byte = data[pos]
            pos += 1
            value |= (byte & 127) << shift
            if byte < 128:
                return value
            shift += 7

    while pos < len(data):
        tag = varint()
        if tag & 7 != 2:
            raise ValueError("Unexpected CRX field type")
        size = varint()
        if size > len(data) - pos:
            raise ValueError("Incomplete CRX header")
        yield tag >> 3, data[pos:pos + size]
        pos += size


def verified_zip(data):
    magic, version, length = struct.unpack_from("<4sII", data)
    if magic != b"Cr24" or version != 3:
        raise ValueError("Expected CRX3")
    header = list(fields(data[12:12 + length]))
    payload = data[12 + length:]
    signed = dict(header)[10000]
    if dict(fields(signed))[1] != SIGNER[:16]:
        raise ValueError("Wrong component ID")
    for tag, proof in header:
        if tag not in (2, 3):
            continue
        parts = dict(fields(proof))
        if hashlib.sha256(parts[1]).digest() != SIGNER:
            continue
        with tempfile.TemporaryDirectory() as work:
            key = Path(work, "key.der")
            signature = Path(work, "signature")
            key.write_bytes(parts[1])
            signature.write_bytes(parts[2])
            subprocess.run(
                ["openssl", "dgst", "-sha256", "-keyform", "DER", "-verify", str(key),
                 "-signature", str(signature)],
                input=b"CRX3 SignedData\x00" + struct.pack("<I", len(signed)) + signed + payload,
                check=True)
        return zipfile.ZipFile(io.BytesIO(payload))
    raise ValueError("Missing CRLSet signature")


def refresh(directory):
    with urllib.request.urlopen(URL) as response, verified_zip(response.read()) as archive:
        data = archive.read("crl-set")
        license_text = archive.read("LICENSE")
    length, = struct.unpack_from("<H", data)
    header = json.loads(data[2:2 + length])
    if (header["ContentType"] != "CRLSet" or header["DeltaFrom"] != 0
            or header["NotAfter"] <= time.time()):
        raise ValueError("Expected a current full CRLSet")
    print(f"CRLSet {header['Sequence']}, {len(data)} bytes")
    (directory / "crl-set").write_bytes(data)
    (directory / "CRLSet-LICENSE.txt").write_bytes(license_text)


if __name__ == "__main__":
    refresh(Path("assets"))
