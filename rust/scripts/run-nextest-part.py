"""Choose Cargo targets before nextest builds the Linux test binaries."""

import json
import os
import re
import subprocess
import sys


MANIFEST = ["--manifest-path", "rust/Cargo.toml", "--locked"]


def target_plan(packages):
    """Return sorted integration names and whether to build examples, or None for full hashing."""
    names = set()
    kinds = set()
    has_examples = False
    if not isinstance(packages, list) or not packages:
        raise ValueError("Cargo returned no workspace packages")
    for package in packages:
        if not isinstance(package["targets"], list) or not package["targets"]:
            raise ValueError("Cargo returned a package without targets")
        for target in package["targets"]:
            enabled = target["test"]
            if not isinstance(enabled, bool):
                raise ValueError("Cargo target has no boolean test flag")
            if len(target["kind"]) != 1:
                return None
            kind = target["kind"][0]
            if kind in ("lib", "bin") and enabled:
                kinds.add(kind)
            elif kind == "test" and enabled:
                name = target["name"]
                # Cargo interprets patterns and skips feature-gated tests by default.
                if not re.fullmatch(r"\w[\w-]*", name) or target.get("required-features"):
                    return None
                names.add(name)
            elif kind == "example" and not enabled:
                has_examples = True
            elif kind in ("custom-build", "bench") and not enabled:
                continue
            else:
                return None
    if kinds != {"lib", "bin"} or len(names) < 4:
        return None
    # --workspace --test NAME selects every matching package. Assign each name once.
    return sorted(names), has_examples


def selection(part):
    if part == "1/1":
        return ["--partition", "hash:1/1"]
    if not re.fullmatch("[1-6]/6", part):
        print(f"Invalid Linux test part: {part!r}", file=sys.stderr)
        sys.exit(2)
    result = subprocess.run(
        ["cargo", "metadata", *MANIFEST, "--format-version=1", "--no-deps"],
        stdout=subprocess.PIPE,
    )
    if result.returncode:
        sys.exit(result.returncode)
    plan = target_plan(json.loads(result.stdout)["packages"])
    if plan is None:
        print(f"Unsupported Cargo target layout, using full workspace hash partition {part}",
              file=sys.stderr)
        return ["--partition", f"hash:{part}"]
    names, has_examples = plan
    index = int(part[0])
    if index == 1 and has_examples:
        # Explicit test selectors omit the example build that cargo test normally performs.
        result = subprocess.run(["cargo", "build", *MANIFEST, "--workspace", "--examples",
                                 "--profile", "test"])
        if result.returncode:
            sys.exit(result.returncode)
    if index <= 2:
        return ["--lib", "--bins", "--partition", f"hash:{index}/2"]
    return [arg for name in names[index - 3::4] for arg in ("--test", name)]


if __name__ == "__main__":
    args = ["cargo", "nextest", "run", *MANIFEST, "--workspace", "--no-fail-fast",
            "--no-tests=warn", "-E", os.environ["NEXTEST_FILTER"]]
    os.execvp("cargo", args + selection(os.environ["NEXTEST_PARTITION"]))
