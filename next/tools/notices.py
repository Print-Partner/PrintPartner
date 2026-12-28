"""Collect the pinned dependency list and top-level notices for one target."""

import argparse
import json
from pathlib import Path
import re
import subprocess
import tomllib
from zipfile import ZipFile, ZipInfo, ZIP_DEFLATED


def inventory(target, out):
    source = Path(__file__).resolve().parents[1]
    metadata = json.loads(
        subprocess.check_output(
            [
                "cargo",
                "metadata",
                "--format-version",
                "1",
                "--locked",
                "--offline",
                "--filter-platform",
                target,
            ],
            cwd=source,
        )
    )
    lock = tomllib.loads((source / "Cargo.lock").read_text())
    digest = {
        (p["name"], p["version"], p["source"]): p["checksum"]
        for p in lock["package"]
        if "checksum" in p
    }
    rows = []
    with ZipFile(out / "Cargo-notices.zip", "x") as archive:
        for package in sorted(metadata["packages"], key=lambda p: (p["name"], p["version"])):
            if package["id"] == metadata["resolve"]["root"]:
                continue
            name, version = package["name"], package["version"]
            folder = Path(package["manifest_path"]).resolve().parent
            paths = {
                p
                for p in folder.iterdir()
                if re.match(r"(?i)^(licen[cs]e|copying|notice|copyright)(\W|$)", p.name)
            }
            if package["license_file"]:
                paths.add(folder / package["license_file"])
            included = []
            for path in sorted(paths):
                if (
                    not path.is_file()
                    or path.is_symlink()
                    or not path.resolve().is_relative_to(folder)
                ):
                    continue
                relative = path.resolve().relative_to(folder).as_posix()
                entry = ZipInfo(f"{name}-{version}/{relative}", date_time=(2026, 1, 1, 0, 0, 0))
                entry.external_attr = 0o100644 << 16
                entry.create_system = 3
                archive.writestr(entry, path.read_bytes(), compress_type=ZIP_DEFLATED)
                included.append(relative)
            rows.append(
                dict(
                    name=name,
                    version=version,
                    license=package.get("license"),
                    source=package["source"],
                    sha256=digest[name, version, package["source"]],
                    notices=included,
                )
            )
    (out / "cargo-inventory.json").write_text(
        json.dumps({"target": target, "dependencies": rows}, indent=2) + "\n"
    )
    lines = [
        "# Cargo dependency notices",
        "",
        f"The locked {target} dependency graph includes build and test dependencies. "
        "See [the inventory](cargo-inventory.json) for crate hashes and [the archive](Cargo-notices.zip) for available license files.",
        "",
        "| Package | Declared license | Included files |",
        "| --- | --- | --- |",
    ]
    for row in rows:
        name, version = row["name"], row["version"]
        path = f"https://crates.io/crates/{name}/{version}"
        lines.append(
            f"| [{name} {version}]({path}) | {row['license'] or 'See upstream'} | "
            f"{', '.join(row['notices']) or 'See upstream'} |"
        )
    (out / "Cargo-notices.md").write_text("\n".join(lines) + "\n")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target")
    parser.add_argument("output", type=Path)
    arguments = parser.parse_args()
    inventory(arguments.target, arguments.output)
