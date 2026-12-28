"""Build native payloads and activate separately signed, versioned installations.

No signing keys, network access or user databases are needed for packaging.
The installed trust record is created only after the first successful check.
"""

import argparse
from contextlib import contextmanager, nullcontext
import http.client
import queue
import signal
import threading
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


def runtime_env():
    return {k: v for k, v in os.environ.items() if not k.startswith("PP_NEXT_")}


def identity(path):
    output = subprocess.check_output(
        [str(path.resolve()), "--identity"], timeout=10, env=runtime_env()
    )
    return json.loads(output)


def version(meta, *, installed=False, native=True):
    check((meta["name"], meta["identifier"]) == (NAME, ID), "Wrong application")
    target = (meta["platform"], meta["architecture"])
    if native:
        check(target == (SYSTEM, ARCH), "Wrong platform")
    check(
        target[0] in {"linux", "macos", "windows"} and target[1] in {"x86_64", "aarch64"},
        "Invalid target",
    )
    check("version" in meta and isinstance(meta["version"], str), "Missing signed version")
    check(
        re.fullmatch(r"(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)", meta["version"]),
        "Invalid version",
    )
    tag = "desktop-v" + meta["version"]
    if (
        installed
        and meta["tag"] == "v0.2.0-dev"
        and meta["version"] == "0.2.0"
        and meta["channel"] == "development"
    ):
        tag = "v0.2.0"
    track = meta["channel"]
    check(track in CHANNELS, "Unknown release channel")
    serial = 0
    if track == "beta":
        match = re.fullmatch(re.escape(tag) + r"-beta\.([1-9]\d*)", meta["tag"])
        check(match, "Beta tag mismatch")
        serial = int(match[1])
    else:
        check(
            meta["tag"] == tag + ("-dev" if track == "development" else ""), "Release tag mismatch"
        )
    check(
        type(meta["reads_from"]) is int
        and type(meta["schema"]) is int
        and 0 < meta["reads_from"] <= meta["schema"],
        "Invalid schema range",
    )
    return (*map(int, meta["version"].split(".")), serial)


def payload(binary, meta):
    files = {executable(): binary.read_bytes()}
    if SYSTEM == "macos":
        files["Print Partner.app/Contents/Info.plist"] = plistlib.dumps(
            {
                "CFBundleDisplayName": NAME,
                "CFBundleName": NAME,
                "CFBundleIdentifier": ID,
                "CFBundleExecutable": NAME,
                "CFBundlePackageType": "APPL",
                "CFBundleShortVersionString": meta["version"],
                "CFBundleVersion": meta["version"],
                "NSLocalNetworkUsageDescription": "Access your chosen printers or share this workshop.",
                "NSBonjourServices": [
                    "_http._tcp",
                    "_https._tcp",
                    "_moonraker._tcp",
                    "_prusalink._tcp",
                ],
            }
        )
    elif SYSTEM == "linux":
        files["Open-PrintPartner.sh"] = b"""#!/bin/sh
set -eu
umask 077
base=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd -P)
exec "$base/printpartner-next" --desktop "$@"
"""
    else:
        files["Open-PrintPartner.cmd"] = (
            b'@echo off\r\n"%~dp0printpartner-next.exe" --desktop %*\r\n'
        )
    return files


def build(binary, destination, commit):
    check(re.fullmatch("[0-9a-f]{40}", commit), "Specify the full source commit")
    bundle = SYSTEM == "macos" and binary.is_dir()
    program = binary / "Contents/MacOS" / NAME if bundle else binary
    meta = identity(program)
    version(meta)
    if bundle:
        check(binary.name == NAME + ".app", "Unexpected application bundle")
        verify_bundle(binary)
        files = {}
        for path in binary.rglob("*"):
            check(not path.is_symlink(), "Unsupported symlink in application")
            if path.is_file():
                files[path.relative_to(binary.parent).as_posix()] = path.read_bytes()
        check(allowed_files(files) and MAC_SIGNATURE in files, "Unexpected signed bundle contents")
    else:
        files = payload(program, meta)
    manifest = {
        "product": meta,
        "commit": commit,
        "files": {name: sha(data) for name, data in files.items()},
    }
    files["release.json"] = dump(manifest)
    with ZipFile(destination, "x", compression=ZIP_DEFLATED) as package:
        for name, data in sorted(files.items()):
            entry = ZipInfo(name, date_time=(2026, 1, 1, 0, 0, 0))
            entry.create_system = 3
            entry.external_attr = (
                0o100644 if name.endswith((".plist", ".json")) else 0o100755
            ) << 16
            package.writestr(entry, data, compress_type=ZIP_DEFLATED, compresslevel=9)
    return manifest


def verify_signature(raw, signature, trust):
    check(trust.is_file() and trust.stat().st_size < 16384, "Missing publisher public key")
    check(signature.is_file() and signature.stat().st_size == 64, "Missing Ed25519 signature")
    with tempfile.TemporaryDirectory() as work:
        data = Path(work) / "release.json"
        data.write_bytes(raw)
        result = subprocess.run(
            [
                "openssl",
                "pkeyutl",
                "-verify",
                "-rawin",
                "-pubin",
                "-inkey",
                str(trust),
                "-sigfile",
                str(signature),
                "-in",
                str(data),
            ],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=10,
            check=False,
        )
        check(result.returncode == 0, "Publisher signature rejected")


def extra_file():
    return {
        "linux": "Open-PrintPartner.sh",
        "windows": "Open-PrintPartner.cmd",
        "macos": "Print Partner.app/Contents/Info.plist",
    }[SYSTEM]


MAC_SIGNATURE = "Print Partner.app/Contents/_CodeSignature/CodeResources"


def allowed_files(files):
    required = {executable(), extra_file()}
    if SYSTEM == "macos" and MAC_SIGNATURE in files:
        required.add(MAC_SIGNATURE)
        ticket = "Print Partner.app/Contents/CodeResources"
        if ticket in files:
            required.add(ticket)
    return set(files) == required


def verify_bundle(bundle):
    subprocess.run(["codesign", "--verify", "--deep", "--strict", bundle], timeout=60, check=True)
    subprocess.run(["spctl", "--assess", "--type", "execute", bundle], timeout=60, check=True)


def read_package(source, signature, trust, channel):
    check(source.stat().st_size <= MAX, "Package is too large")
    with ZipFile(source) as package:
        members = package.infolist()
        check(
            1 < len(members) <= 10 and sum(m.file_size for m in members) <= MAX,
            "Unexpected package size",
        )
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
        check(
            allowed_files(expected) and set(package.namelist()) == expected | {"release.json"},
            "Wrong package contents",
        )
        files = {name: package.read(name) for name in expected}
        check(
            {name: sha(body) for name, body in files.items()} == manifest["files"],
            "Payload checksum mismatch",
        )
        return manifest, files


def sync_directory(path):
    if os.name == "posix":
        fd = os.open(path, os.O_RDONLY)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)


@contextmanager
def installer_lock(root):
    lock = root / ".update.lock"
    check(not lock.is_symlink(), "Invalid installation directory")
    with lock.open("a+b") as fd:
        if os.name == "nt":
            import msvcrt

            fd.seek(0)
            msvcrt.locking(fd.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl

            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield


@contextmanager
def start(binary, args, timeout):
    with subprocess.Popen(
        [binary, *args], stdin=subprocess.PIPE, stdout=subprocess.PIPE, env=runtime_env()
    ) as child:
        reply = queue.Queue()

        def read():
            reply.put(child.stdout.readline(4096))

        worker = threading.Thread(target=read, daemon=True)
        worker.start()
        try:
            try:
                line = reply.get(timeout=timeout)
            except queue.Empty as e:
                raise ValueError("Candidate did not respond") from e
            check(line and child.poll() is None, "Candidate stopped before it was ready")
            yield child, line
        finally:
            if child.poll() is None:
                child.stdin.close()
                if args[0] != "--prepare-update":
                    child.send_signal(signal.SIGTERM if os.name == "nt" else signal.SIGINT)
                try:
                    child.wait(timeout=6)
                except subprocess.TimeoutExpired:
                    child.kill()
                    child.wait()
                    raise
            worker.join(timeout=1)


def healthy(binary, meta, scratch):
    # Never boot a second server against an installed or restored workshop.
    with start(binary, ["--data", scratch / "health", "--listen", "127.0.0.1:0"], 15) as (
        child,
        line,
    ):
        address = re.fullmatch(rb"Print Partner http://127\.0\.0\.1:(\d+)\r?\n", line)
        check(address, "Unexpected readiness result")
        client = http.client.HTTPConnection("127.0.0.1", int(address[1]), timeout=5)
        try:
            for path, expected in [("/health", b"Print Partner ready"), ("/health/version", meta)]:
                client.request("GET", path)
                reply = client.getresponse()
                data = reply.read(4096)
                check(
                    reply.status == 200
                    and (data if isinstance(expected, bytes) else json.loads(data)) == expected,
                    "Candidate health check failed",
                )
            check(child.poll() is None, "Candidate exited during readiness check")
        finally:
            client.close()
    check(os.name == "nt" or child.returncode == 0, "Candidate did not shut down cleanly")


@contextmanager
def prepare(binary, workshop, root, meta):
    folder = root / "recovery"
    check(not folder.is_symlink(), "Invalid recovery directory")
    folder.mkdir(mode=0o700, exist_ok=True)
    backup = folder / (os.urandom(12).hex() + ".ppnext")
    with start(binary, ["--prepare-update", backup, "--data", workshop], 600) as (guard, line):
        report = json.loads(line)
        with backup.open("rb") as stream:
            digest = hashlib.file_digest(stream, "sha256").hexdigest()
        check(
            report["backup"] == digest and report["schema"] == meta["schema"],
            "Backup rehearsal failed",
        )
        print("Verified recovery archive", backup, file=sys.stderr)
        yield guard


def check_files(directory, manifest):
    check(directory.is_dir() and not directory.is_symlink(), "Missing version directory")
    for name, digest in manifest["files"].items():
        item = directory / name
        check(
            item.is_file()
            and item.resolve() == item.absolute()
            and sha(item.read_bytes()) == digest,
            "Installed binary changed",
        )


def activate(source, signature, trust, channel, root, data=None, *, expected=None):
    manifest, files = read_package(source, signature, trust, channel)
    if expected is not None:
        check(manifest == expected, "Signed channel and package disagree")
    product = manifest["product"]
    digest = sha(dump(manifest))
    key = sha(trust.read_bytes())
    root = root.resolve()
    if data is not None:
        data = data.resolve(strict=True)
        check(
            not root.is_relative_to(data) and not data.is_relative_to(root),
            "Workshop and installation must be separate directories",
        )
    selector = root / "current.json"
    root.mkdir(mode=0o700, parents=True, exist_ok=True)
    with installer_lock(root), tempfile.TemporaryDirectory(dir=root, prefix=".stage-") as scratch:
        stage = Path(scratch)
        check(not selector.is_symlink(), "Invalid active version")
        if selector.exists():
            saved = json.loads(selector.read_bytes())
            old = saved["release"]["product"]
            check(
                saved["publisher"] == key and old["channel"] == channel,
                "Publisher or channel changed",
            )
            check(
                version(product) > version(old, installed=True),
                "Update must advance the installed version",
            )
            check(
                product["reads_from"] <= old["schema"] <= product["schema"],
                "Incompatible workshop schema",
            )
            current(root)
            check(data is not None, "Supply the stopped workshop with --data before updating")
        else:
            check(
                all(
                    p.name in {".update.lock", "recovery"}
                    or p.name.startswith(".stage-")
                    or re.fullmatch("[a-f0-9]{64}", p.name)
                    for p in root.iterdir()
                ),
                "Choose a separate installation directory",
            )
        target = root / digest
        if not target.exists():
            fresh = stage / "payload"
            fresh.mkdir()
            for name, body in files.items():
                out = fresh / name
                out.parent.mkdir(parents=True, exist_ok=True)
                with out.open("xb") as stream:
                    stream.write(body)
                    out.chmod(0o700)
                    stream.flush()
                    os.fsync(stream.fileno())
                sync_directory(out.parent)
            fresh.rename(target)
            sync_directory(root)
        check_files(target, manifest)
        program = target / executable()
        if MAC_SIGNATURE in manifest["files"]:
            verify_bundle(target / (NAME + ".app"))
        check(identity(program) == product, "Runtime identity mismatch")
        with prepare(program, data, root, product) if data is not None else nullcontext() as guard:
            healthy(program, product, stage)
            with (stage / "next").open("xb") as stream:
                stream.write(dump({"release": manifest, "publisher": key}))
                stream.flush()
                os.fsync(stream.fileno())
            check(guard is None or guard.poll() is None, "Lost the workshop lock")
            os.replace(stage / "next", selector)
            sync_directory(root)
    return program


def current(root):
    root = root.resolve()
    manifest = json.loads((root / "current.json").read_bytes())["release"]
    version(manifest["product"], installed=True)
    check(allowed_files(manifest["files"]), "Invalid installed payload")
    directory = root / sha(dump(manifest))
    check_files(directory, manifest)
    if MAC_SIGNATURE in manifest["files"]:
        verify_bundle(directory / (NAME + ".app"))
    return directory / executable()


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
            tool.add_argument("--data", type=Path)
    launch = sub.add_parser("launch")
    launch.add_argument("root", type=Path)
    launch.add_argument("args", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if args.command == "build":
        sys.stdout.buffer.write(dump(build(args.binary, args.package, args.commit)))
    elif args.command == "launch":
        binary = current(args.root)
        os.execv(binary, [str(binary), "--desktop", *args.args])
    else:
        inputs = (args.package, args.signature, args.trust, args.channel)
        if args.command == "verify":
            print(read_package(*inputs)[0]["product"]["tag"])
        else:
            print(activate(*inputs, args.root, args.data))


if __name__ == "__main__":
    try:
        main()
    except (
        BadZipFile,
        http.client.HTTPException,
        OSError,
        KeyError,
        ValueError,
        TypeError,
        subprocess.SubprocessError,
    ) as error:
        sys.exit(f"Package operation stopped. {error}")
