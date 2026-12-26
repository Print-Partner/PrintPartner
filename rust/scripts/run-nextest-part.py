"""Choose Cargo targets before nextest builds the Linux test binaries."""

import argparse
import json
import os
import re
import subprocess
import sys
from typing import NamedTuple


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


class Selection(NamedTuple):
    targets: list[str]
    build_examples: bool = False


def selection(part):
    if part == "1/1":
        return Selection(["--partition", "hash:1/1"])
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
        return Selection(["--partition", f"hash:{part}"])
    names, has_examples = plan
    index = int(part[0])
    if index <= 2:
        return Selection(["--lib", "--bins", "--partition", f"hash:{index}/2"],
                         index == 1 and has_examples)
    return Selection([arg for name in names[index - 3::4] for arg in ("--test", name)])


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--install-web", action="store_true")
    part = os.environ["NEXTEST_PARTITION"]
    if parser.parse_args().install_web:
        # The pp-storage library tests run historical Node clients against SQLite.
        # A full-workspace fallback can put those tests on any part.
        npm = ["npm", "--prefix", "web", "ci"]
        if part == "check" or "--test" in selection(part).targets:
            npm.extend(["--workspace", "@print-partner/ui"])
        os.execvp("npm", npm)

    selected = selection(part)
    if selected.build_examples:
        # Explicit test selectors omit the example build that cargo test normally performs.
        result = subprocess.run(["cargo", "build", *MANIFEST, "--workspace", "--examples",
                                 "--profile", "test"])
        if result.returncode:
            sys.exit(result.returncode)
    args = ["cargo", "nextest", "run", *MANIFEST, "--workspace", "--no-fail-fast",
            "--no-tests=warn", "-E", os.environ["NEXTEST_FILTER"]]
    os.execvp("cargo", args + selected.targets)
