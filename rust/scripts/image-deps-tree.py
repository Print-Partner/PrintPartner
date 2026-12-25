#!/usr/bin/env python3
"""Copy manifests and create empty Cargo targets in a new Docker build directory."""

from pathlib import Path
import shutil
import sys
import tomllib


def stub(crate, path, contents=""):
    relative = Path(path)
    if relative.is_absolute() or ".." in relative.parts:
        raise ValueError(f"Target outside the crate: {relative}")
    output = crate / relative
    output.parent.mkdir(parents=True, exist_ok=True)
    output.write_text(contents)


def dependency_tree(source, output):
    output.mkdir()
    for name in ("Cargo.toml", "Cargo.lock"):
        shutil.copyfile(source / name, output / name)
    if (source / ".cargo").is_dir():
        shutil.copytree(source / ".cargo", output / ".cargo")

    for manifest in source.glob("crates/*/Cargo.toml"):
        crate = manifest.parent
        target = output / crate.relative_to(source)
        target.mkdir(parents=True)
        shutil.copyfile(manifest, target / "Cargo.toml")
        with manifest.open("rb") as file:
            package = tomllib.load(file)

        library = package.get("lib", {}).get("path", "src/lib.rs")
        if (crate / library).is_file():
            stub(target, library)
        build = package["package"].get("build", "build.rs")
        binaries = [crate / "src/main.rs", *crate.glob("src/bin/*.rs"), *crate.glob("src/bin/*/main.rs")]
        if build:
            binaries.append(crate / (build if isinstance(build, str) else "build.rs"))
        for binary in binaries:
            if binary.is_file():
                stub(target, binary.relative_to(crate), "fn main() {}\n")
        # Cargo validates declared targets even when we only build pp-server.
        for kind, folder in (("test", "tests"), ("bench", "benches"), ("example", "examples"), ("bin", "src/bin")):
            for entry in package.get(kind, []):
                path = entry.get("path", f"{folder}/{entry['name']}.rs")
                if kind == "bin" and "path" not in entry and not (crate / path).is_file():
                    continue
                stub(target, path, "fn main() {}\n" if kind == "bin" else "")


if __name__ == "__main__":
    dependency_tree(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve())
