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
        if build and not isinstance(build, str):
            build = "build.rs"
        if build and (crate / build).is_file():
            stub(target, build, "fn main() {}\n")
        if (crate / "src/main.rs").is_file():
            stub(target, "src/main.rs", "fn main() {}\n")

        # Cargo also validates explicitly declared targets outside the server build.
        for kind, folder in (("test", "tests"), ("bench", "benches"), ("example", "examples"), ("bin", "src/bin")):
            for entry in package.get(kind, []):
                path = entry.get("path")
                if path is None:
                    name = entry["name"]
                    path = f"{folder}/{name}.rs"
                    if (crate / folder / name / "main.rs").is_file():
                        path = f"{folder}/{name}/main.rs"
                    elif kind == "bin" and name == package["package"]["name"] and (crate / "src/main.rs").is_file():
                        path = "src/main.rs"
                stub(target, path, "fn main() {}\n" if kind == "bin" else "")


if __name__ == "__main__":
    dependency_tree(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve())
