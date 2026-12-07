#!/usr/bin/env python3
"""Fail when tracked Git paths collide on case-insensitive filesystems.

It checks every path in the Git index for:
- case- and Unicode-normalization-insensitive file collisions,
- case-insensitive directory casing mismatches and file-vs-directory collisions, and
- sibling JS/TS script files whose stems differ only by case (such as
  sourceFiles.ts vs SourceFiles.tsx).

Usage:
python3 scripts/check-case-collisions.py
"""

from collections import defaultdict
from pathlib import Path, PurePosixPath
import subprocess
import sys
import unicodedata

ROOT = Path(__file__).resolve().parents[1]
SCRIPT_EXTENSIONS = frozenset({".ts", ".tsx", ".mts", ".cts", ".js", ".jsx", ".mjs", ".cjs"})
DECLARATION_SUFFIXES = (".d.ts", ".d.mts", ".d.cts")


def git(root, *args):
    return subprocess.run(["git", *args], cwd=root, capture_output=True, check=True).stdout


def normalize_segment(segment):
    return unicodedata.normalize("NFC", segment).casefold()


def script_stem(name):
    lowered = name.casefold()
    if lowered.endswith(DECLARATION_SUFFIXES):
        return None
    suffix = PurePosixPath(name).suffix.casefold()
    if suffix not in SCRIPT_EXTENSIONS:
        return None
    return PurePosixPath(name).stem


def tracked_paths(root):
    records = git(root, "ls-files", "-z").split(b"\0")
    return sorted({record.decode("utf-8", "surrogateescape") for record in records if record})


def _collect_groups(paths):
    file_groups = defaultdict(list)
    dir_groups = defaultdict(lambda: defaultdict(list))
    script_groups = defaultdict(list)
    for path in sorted(set(paths)):
        parts = path.split("/")
        norm_parts = tuple(normalize_segment(part) for part in parts)
        file_groups[norm_parts].append(path)
        for index in range(1, len(parts)):
            actual_dir = "/".join(parts[:index])
            dir_groups[norm_parts[:index]][actual_dir].append(path)
        stem = script_stem(parts[-1])
        if stem is not None:
            script_groups[(norm_parts[:-1], normalize_segment(stem))].append((stem, path))
    return file_groups, dir_groups, script_groups


def find_collisions(paths):
    file_groups, dir_groups, script_groups = _collect_groups(paths)
    found = []
    for key in sorted(file_groups):
        group = sorted(file_groups[key])
        if len(group) > 1:
            found.append(f"case-insensitive path collision: {' vs '.join(group)}")
    for key in sorted(dir_groups):
        variants = dir_groups[key]
        if key in file_groups:
            examples = sorted(group[0] for group in variants.values())
            items = sorted(file_groups[key] + examples)
            found.append(f"case-insensitive file/directory collision: {' vs '.join(items)}")
        segment_spellings = {actual.rsplit("/", 1)[-1] for actual in variants}
        if len(segment_spellings) > 1:
            examples = sorted(group[0] for group in variants.values())
            dirs = " vs ".join(sorted(variants))
            found.append(f"case-insensitive directory collision ({dirs}): {' vs '.join(examples)}")
    for key in sorted(script_groups):
        entries = script_groups[key]
        stems = {stem for stem, _ in entries}
        extensions = {PurePosixPath(path).suffix.casefold() for _, path in entries}
        if len(stems) > 1 and len(extensions) > 1:
            items = sorted(path for _, path in entries)
            found.append(f"case-insensitive script stem collision: {' vs '.join(items)}")
    return found


def collisions(root):
    return find_collisions(tracked_paths(root))


def main(root=ROOT):
    paths = tracked_paths(root)
    found = find_collisions(paths)
    for message in found:
        print(message, file=sys.stderr)
    if found:
        print(
            "Rename colliding paths so no tracked paths collide on case-insensitive filesystems.",
            file=sys.stderr,
        )
        return 1
    print(f"Case-collision check: {len(paths)} tracked paths have no case-insensitive collisions.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
