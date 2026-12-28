"""Prepare or explicitly install a signed desktop channel. Never query Docker releases."""

import argparse
import http.client
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from zipfile import BadZipFile, ZipFile

from release import ARCH, SYSTEM, MAX, activate, check, dump, sha, verify_signature, version

PAGES = "https://print-partner.github.io/PrintPartner/updates/desktop/"
RELEASES = "https://github.com/Print-Partner/PrintPartner/releases/download/"
CHANNELS = ("stable", "beta")
INDEX_LIMIT = 1024 * 1024


def shape(track, entries):
    check(track in CHANNELS and 1 <= len(entries) <= 6, "Invalid release channel")
    index = {"channel": track, "requireSignedVersion": True, "targets": {}}
    for entry in entries:
        manifest = entry["release"]
        meta = manifest["product"]
        version(meta, native=False)
        check(meta["channel"] == track, "Wrong release channel")
        for name, value in [
            ("version", meta["version"]),
            ("tag", meta["tag"]),
            ("commit", manifest["commit"]),
            ("schema", meta["schema"]),
            ("reads_from", meta["reads_from"]),
        ]:
            check(index.setdefault(name, value) == value, "Mixed desktop releases")
        check(re.fullmatch("[a-f0-9]{40}", manifest["commit"]), "Invalid commit")
        check(
            type(entry["size"]) is int
            and 0 < entry["size"] <= MAX
            and re.fullmatch("[a-f0-9]{64}", entry["sha256"]),
            "Invalid artifact",
        )
        check(re.fullmatch("[a-f0-9]{128}", entry["signature"]), "Invalid artifact signature")
        target = meta["platform"] + "-" + meta["architecture"]
        check(target not in index["targets"], "Duplicate release target")
        index["targets"][target] = entry
    return index


def filename(index, target):
    return f"PrintPartner-{index['tag']}-{target}.zip"


def make_index(track, pairs, trust):
    entries = []
    for path, sig in pairs:
        check(path.stat().st_size <= MAX, "Package is too large")
        with ZipFile(path) as z:
            check(z.getinfo("release.json").file_size <= 65536, "Manifest is too large")
            raw = z.read("release.json")
            verify_signature(raw, sig, trust)
            manifest = json.loads(raw)
            check(raw == dump(manifest), "Noncanonical release metadata")
        entries.append(
            {
                "release": manifest,
                "signature": sig.read_bytes().hex(),
                "size": path.stat().st_size,
                "sha256": sha(path.read_bytes()),
            }
        )
    index = shape(track, entries)
    for (path, _), target in zip(pairs, index["targets"], strict=True):
        check(path.name == filename(index, target), "Unexpected artifact name")
    return dump(index)


def fetch(address, limit):
    if isinstance(address, Path):
        with address.open("rb") as f:
            data = f.read(limit + 1)
    else:
        # An absolute deadline also bounds a peer that sends one byte at a time.
        data = subprocess.check_output(
            [
                "curl",
                "--disable",
                "--fail",
                "--silent",
                "--show-error",
                "--location",
                "--max-redirs",
                "4",
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "--max-filesize",
                str(limit),
                "--max-time",
                "120",
                address,
            ],
            timeout=125,
        )
    check(0 < len(data) <= limit, "Download outside expected bounds")
    return data


def install(track, trust, root, data, mirror=None):
    check(track in CHANNELS, "Unknown release channel")
    name = track + ".json"
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp)
        sig = work / "signature"
        raw = fetch(mirror / name if mirror else PAGES + name, INDEX_LIMIT)
        sig.write_bytes(fetch(mirror / (name + ".sig") if mirror else PAGES + name + ".sig", 64))
        verify_signature(raw, sig, trust)
        index = json.loads(raw)
        check(
            isinstance(index, dict)
            and index.get("requireSignedVersion") is True
            and isinstance(index.get("targets"), dict),
            "Missing signed version policy",
        )
        check(
            raw == dump(shape(track, list(index["targets"].values()))),
            "Inconsistent signed version or target",
        )
        target = SYSTEM + "-" + ARCH
        check(target in index["targets"], "No signed artifact for this platform")
        entry = index["targets"][target]
        manifest = entry["release"]
        sig.write_bytes(bytes.fromhex(entry["signature"]))
        verify_signature(dump(manifest), sig, trust)
        if (root / "current.json").exists():
            saved = json.loads((root / "current.json").read_bytes())
            old = saved["release"]["product"]
            check(
                saved["publisher"] == sha(trust.read_bytes()) and old["channel"] == track,
                "Publisher or channel changed",
            )
            check(
                version(manifest["product"]) > version(old, installed=True),
                "Update must advance the installed version",
            )
        name = filename(index, target)
        url = mirror / name if mirror else RELEASES + index["tag"] + "/" + name
        body = fetch(url, entry["size"])
        check(
            len(body) == entry["size"] and sha(body) == entry["sha256"],
            "Incomplete or changed artifact",
        )
        package = work / name
        package.write_bytes(body)
        return activate(package, sig, trust, track, root, data, expected=manifest)


def main():
    cli = argparse.ArgumentParser(description=__doc__)
    cli.add_argument("channel", choices=CHANNELS)
    cli.add_argument("--trust", type=Path, required=True)
    action = cli.add_subparsers(dest="action", required=True)
    index = action.add_parser("index")
    index.add_argument(
        "--pair",
        nargs=2,
        metavar=("PACKAGE", "SIGNATURE"),
        action="append",
        required=True,
        type=Path,
    )
    update = action.add_parser("install")
    update.add_argument("--root", type=Path, required=True)
    update.add_argument("--data", type=Path)
    update.add_argument(
        "--mirror", type=Path, help="Use a local directory containing signed indexes and packages"
    )
    args = cli.parse_args()
    if args.action == "index":
        sys.stdout.buffer.write(make_index(args.channel, args.pair, args.trust))
    else:
        print(install(args.channel, args.trust, args.root, args.data, args.mirror))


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
        sys.exit(f"Channel operation stopped. {error}")
