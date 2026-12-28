"""Build native payloads and activate separately signed, versioned installations.

No signing keys, network access or user databases are needed for packaging.
The installed trust record is created only after the first successful check.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import platform
import plistlib
import re
import subprocess
import sys
import tempfile
from zipfile import BadZipFile, ZIP_DEFLATED, ZipFile, ZipInfo

NAME = "Print Partner"
ID = "com.poitee.printpartner"
SYSTEM = {"Darwin": "macos", "Linux": "linux", "Windows": "windows"}[platform.system()]
ARCH = {"AMD64": "x86_64", "arm64": "aarch64"}.get(platform.machine(), platform.machine())
CHANNELS = ("development", "beta", "stable")
MAX = 256 * 1024 * 1024


def check(ok, problem):
    if not ok:
        raise ValueError(problem)


def dump(obj):
    return (json.dumps(obj, sort_keys=True, separators=(",", ":")) + "\n").encode()


def sha(data):
    return hashlib.sha256(data).hexdigest()


def executable():
    if SYSTEM == "macos":
        return "Print Partner.app/Contents/MacOS/Print Partner"
    return "printpartner-next.exe" if SYSTEM == "windows" else "printpartner-next"


def identity(path):
    output = subprocess.check_output([str(path.resolve()), "--identity"], timeout=10)
    return json.loads(output)


def version(meta):
    check((meta["name"], meta["identifier"]) == (NAME, ID), "Wrong application")
    check((meta["platform"], meta["architecture"]) == (SYSTEM, ARCH), "Wrong platform")
    check(re.fullmatch(r"(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)", meta["version"]), "Invalid version")
    tag = "v" + meta["version"]
    track = meta["channel"]
    check(track in CHANNELS, "Unknown release channel")
    serial = 0
    if track == "beta":
        match = re.fullmatch(re.escape(tag) + r"-beta\.([1-9]\d*)", meta["tag"])
        check(match, "Beta tag mismatch")
        serial = int(match[1])
    else:
        check(meta["tag"] == tag + ("-dev" if track == "development" else ""), "Release tag mismatch")
    check(0 < meta["reads_from"] <= meta["schema"], "Invalid schema range")
    return (*map(int, meta["version"].split(".")), serial)


def payload(binary, meta):
    files = {executable(): binary.read_bytes()}
    if SYSTEM == "macos":
        files["Print Partner.app/Contents/Info.plist"] = plistlib.dumps({
            "CFBundleDisplayName": NAME, "CFBundleName": NAME, "CFBundleIdentifier": ID,
            "CFBundleExecutable": NAME, "CFBundlePackageType": "APPL",
            "CFBundleShortVersionString": meta["version"], "CFBundleVersion": meta["version"],
            "NSLocalNetworkUsageDescription": "Access your chosen printers or share this workshop.",
            "NSBonjourServices": ["_http._tcp", "_https._tcp", "_moonraker._tcp", "_prusalink._tcp"],
        })
    elif SYSTEM == "linux":
        files["Open-PrintPartner.sh"] = b'''#!/bin/sh
set -eu
umask 077
base=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
exec "$base/printpartner-next" --desktop "$@"
'''
    else:
        files["Open-PrintPartner.cmd"] = b'@echo off\r\n"%~dp0printpartner-next.exe" --desktop %*\r\n'
    return files


def build(binary, destination, commit):
    check(re.fullmatch("[0-9a-f]{40}", commit), "Specify the full source commit")
    meta = identity(binary)
    version(meta)
    files = payload(binary, meta)
    manifest = {"product": meta, "commit": commit, "files": {name: sha(data) for name, data in files.items()}}
    files["release.json"] = dump(manifest)
    with ZipFile(destination, "x", compression=ZIP_DEFLATED) as package:
        for name, data in sorted(files.items()):
            entry = ZipInfo(name, date_time=(2026, 1, 1, 0, 0, 0))
            entry.create_system = 3
            entry.external_attr = (0o100644 if name.endswith((".plist", ".json")) else 0o100755) << 16
            package.writestr(entry, data, compress_type=ZIP_DEFLATED, compresslevel=9)
    return manifest


def verify_signature(raw, signature, trust):
    check(trust.is_file() and trust.stat().st_size < 16384, "Missing publisher public key")
    check(signature.is_file() and signature.stat().st_size == 64, "Missing Ed25519 signature")
    with tempfile.TemporaryDirectory() as work:
        data = Path(work) / "release.json"
        data.write_bytes(raw)
        result = subprocess.run(["openssl", "pkeyutl", "-verify", "-rawin", "-pubin", "-inkey", str(trust),
                                 "-sigfile", str(signature), "-in", str(data)], stdout=subprocess.DEVNULL,
                                stderr=subprocess.DEVNULL, timeout=10, check=False)
        check(result.returncode == 0, "Publisher signature rejected")


def read_package(source, signature, trust, channel):
    check(source.stat().st_size <= MAX, "Package is too large")
    with ZipFile(source) as package:
        members = package.infolist()
        check(1 < len(members) <= 10 and sum(m.file_size for m in members) <= MAX, "Unexpected package size")
        check(len(set(package.namelist())) == len(members), "Duplicate package entry")
        check(package.getinfo("release.json").file_size <= 65536, "Manifest is too large")
        raw = package.read("release.json")
        verify_signature(raw, signature, trust)
        manifest = json.loads(raw)
        check(raw == dump(manifest), "Noncanonical release metadata")
        meta = manifest["product"]
        version(meta)
        check(meta["channel"] == channel, "Wrong release channel")
        check(re.fullmatch("[0-9a-f]{40}", manifest["commit"]), "Invalid source revision")
        expected = set(manifest["files"])
        extra = {"linux": "Open-PrintPartner.sh", "windows": "Open-PrintPartner.cmd",
                 "macos": "Print Partner.app/Contents/Info.plist"}[SYSTEM]
        check(expected == {executable(), extra} and set(package.namelist()) == expected | {"release.json"},
              "Wrong package contents")
        files = {name: package.read(name) for name in expected}
        check({name: sha(body) for name, body in files.items()} == manifest["files"], "Payload checksum mismatch")
        return manifest, files


def activate(source, signature, trust, channel, root):
    # A single atomically replaced selector is the publication point. The old
    # directory remains usable until the new binary opens its first workshop.
    manifest, files = read_package(source, signature, trust, channel)
    product = manifest["product"]
    digest = sha(dump(manifest))
    key = sha(trust.read_bytes())
    selector = root / "current.json"
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    if selector.exists():
        saved = json.loads(selector.read_bytes())
        old = saved["release"]["product"]
        check(saved["publisher"] == key and old["channel"] == channel, "Publisher or channel changed")
        check(version(product) > version(old), "Update must advance the installed version")
        check(product["reads_from"] <= old["schema"] <= product["schema"], "Incompatible workshop schema")
    else:
        check(all(p.name.startswith(".stage-") or re.fullmatch("[a-f0-9]{64}", p.name)
                  for p in root.iterdir()), "Choose a separate installation directory")
    target = root / digest
    with tempfile.TemporaryDirectory(dir=root, prefix=".stage-") as scratch:
        stage = Path(scratch)
        fresh = stage / "payload"
        fresh.mkdir()
        for name, body in files.items():
            out = fresh / name
            out.parent.mkdir(parents=True, exist_ok=True)
            with out.open("xb") as stream:
                stream.write(body)
                stream.flush()
                os.fsync(stream.fileno())
            out.chmod(0o700)
        check(identity(fresh / executable()) == product, "Runtime identity mismatch")
        if target.exists():
            check(not target.is_symlink() and all((target / n).resolve().is_relative_to(target.resolve())
                  and (target / n).read_bytes() == b for n, b in files.items()), "Interrupted install differs")
        else:
            fresh.rename(target)
        with (stage / "next").open("xb") as stream:
            stream.write(dump({"release": manifest, "publisher": key}))
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(stage / "next", selector)
        if os.name == "posix":
            fd = os.open(root, os.O_RDONLY)
            try:
                os.fsync(fd)
            finally:
                os.close(fd)
    return target / executable()


def current(root):
    manifest = json.loads((root / "current.json").read_bytes())["release"]
    version(manifest["product"])
    binary = root / sha(dump(manifest)) / executable()
    check(sha(binary.read_bytes()) == manifest["files"][executable()], "Installed binary changed")
    return binary


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    make = sub.add_parser("build")
    make.add_argument("binary", type=Path)
    make.add_argument("package", type=Path)
    make.add_argument("--commit", required=True)
    for mode in ("verify", "activate"):
        tool = sub.add_parser(mode)
        tool.add_argument("package", type=Path)
        tool.add_argument("--signature", type=Path, required=True)
        tool.add_argument("--trust", type=Path, required=True)
        tool.add_argument("--channel", choices=CHANNELS, required=True)
        if mode == "activate":
            tool.add_argument("--root", type=Path, required=True)
    launch = sub.add_parser("launch")
    launch.add_argument("root", type=Path)
    launch.add_argument("args", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if args.command == "build":
        print(dump(build(args.binary, args.package, args.commit)).decode().strip())
    elif args.command == "launch":
        binary = current(args.root)
        os.execv(binary, [str(binary), "--desktop", *args.args])
    else:
        inputs = (args.package, args.signature, args.trust, args.channel)
        if args.command == "verify":
            print(read_package(*inputs)[0]["product"]["tag"])
        else:
            print(activate(*inputs, args.root))


if __name__ == "__main__":
    try:
        main()
    except (BadZipFile, OSError, KeyError, ValueError, TypeError, subprocess.SubprocessError) as error:
        sys.exit(f"Package operation stopped. {error}")
