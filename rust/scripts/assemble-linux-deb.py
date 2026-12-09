#!/usr/bin/env python3
"""Check that the Linux .deb ships exactly the staged desktop runtime.

tauri build --bundles deb (tauri-cli 2.12.1) copies bundle.resources but skips
symlinks. The stage that stage-desktop.py writes holds only static files and
release.json, with no Node runtime or node_modules links, so the .deb needs no
repair. This helper unpacks the .deb and refuses it unless its desktop-runtime
tree equals the stage's, file by file, with the modes Tauri writes. A link in
the stage is refused too, since the .deb would drop it.
"""
import argparse
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

RUNTIME = "desktop-runtime/"


def runtime_entries(stage):
    """The stage paths bundle-config.json maps into desktop-runtime, by top-level name."""
    resources = json.loads((stage / "bundle-config.json").read_text())["bundle"]["resources"]
    names = []
    for source, destination in resources.items():
        name = destination.removeprefix(RUNTIME)
        if destination == name or "/" in name or Path(source).resolve() != stage / name:
            raise SystemExit(f"unexpected Linux resource mapping {source} -> {destination}")
        names.append(name)
    if not names:
        raise SystemExit("bundle-config.json maps no runtime resources")
    return sorted(names)


def bundled_mode(path):
    """The mode Tauri's deb bundler writes: tar-rs Deterministic headers."""
    if path.is_dir():
        return 0o755
    return 0o755 if path.stat().st_mode & 0o100 else 0o644


def inventory(root, names, mode=lambda path: path.stat().st_mode & 0o7777):
    entries = {}
    for name in names:
        top = root / name
        if not os.path.lexists(top):
            continue
        walk = sorted(top.rglob("*")) if top.is_dir() and not top.is_symlink() else []
        for path in [top, *walk]:
            relative = path.relative_to(root).as_posix()
            if path.is_symlink():
                entries[relative] = ("link", os.readlink(path))
            elif path.is_dir():
                entries[relative] = ("dir", mode(path))
            elif path.is_file():
                digest = hashlib.sha256(path.read_bytes()).hexdigest()
                entries[relative] = ("file", digest, mode(path))
            else:
                entries[relative] = ("other", None)
    return entries


def differences(stage, packaged):
    """Refuse a packaged runtime that differs from the stage, or a stage holding a link."""
    problems = {
        "links": sorted(name for name, entry in stage.items() if entry[0] == "link"),
        "extra": sorted(set(packaged) - set(stage)),
        "changed": sorted(name for name in set(stage) & set(packaged) if stage[name] != packaged[name]),
        "missing": sorted(set(stage) - set(packaged)),
    }
    if any(problems.values()):
        raise SystemExit(json.dumps({"error": "the .deb runtime differs from the stage",
                                     **{key: value[:20] for key, value in problems.items()}}))


def runtime_of(root):
    runtimes = sorted((root / "usr/lib").glob("*/desktop-runtime"))
    if len(runtimes) != 1:
        raise SystemExit(f"expected one usr/lib/*/desktop-runtime, found {len(runtimes)}")
    return runtimes[0]


def assemble(stage, deb):
    names = runtime_entries(stage)
    expected = inventory(stage, names, bundled_mode)
    with tempfile.TemporaryDirectory(prefix=".deb-check-", dir=deb.parent) as temporary:
        work = Path(temporary) / "package"
        subprocess.run(["dpkg-deb", "-x", str(deb), str(work)], check=True)
        differences(expected, inventory(runtime_of(work), names))
    return {"deb": str(deb), "sha256": hashlib.sha256(deb.read_bytes()).hexdigest(),
            "runtime_entries": len(expected)}


def main(argv):
    if argv == ["--self-test"]:
        import unittest

        suite = unittest.defaultTestLoader.discover(
            str(Path(__file__).resolve().parent), pattern="test_assemble_linux_deb.py")
        return 0 if unittest.TextTestRunner(verbosity=2).run(suite).wasSuccessful() else 1
    parser = argparse.ArgumentParser(description=__doc__,
                                     formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--stage", type=Path, required=True, help="stage-desktop.py output")
    parser.add_argument("--deb", type=Path, required=True, help="the .deb tauri built")
    args = parser.parse_args(argv)
    print(json.dumps(assemble(args.stage.resolve(strict=True), args.deb.resolve(strict=True)), sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
