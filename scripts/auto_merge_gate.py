#!/usr/bin/env python3
"""Decide whether auto-merge.yml may enable GitHub auto-merge on a PR.

The workflow runs this file from a checkout of the base commit, so a PR cannot change the rules
that judge it. It reads the PR description and file count from the event and the changed files
from `gh api --paginate --slurp`. A manual hold in the description leaves the merge to Chad.
Otherwise, a PR may auto-merge only when every changed path,
including the old path of a rename, is a lane or sensitive path in scripts/merge-classes.json and
matches no .github/CODEOWNERS entry. Any read or parse failure, or a file list shorter than the
event's count, refuses: the workflow then leaves the PR for Chad.

Exit 0: enable. Exit 3: owner review required. Exit 2: the PR could not be classified.
"""

import argparse
import json
import os
import sys
from pathlib import Path

if __package__ in (None, ""):
    sys.path.insert(0, str(Path(__file__).resolve().parent.parent))

from scripts import merge_class as mc  # noqa: E402

ENABLE, OWNER, UNKNOWN = 0, 3, 2


class GateError(Exception):
    """The changed files or the rules could not be read; the gate refuses."""


def codeowners_patterns(text):
    """Regexes for the CODEOWNERS entries, in GitHub's path semantics.

    A pattern with a leading or inner slash is anchored at the repository root; one without matches
    at any depth. A trailing slash matches the directory's contents; otherwise the pattern matches
    the path itself or anything under it."""
    regexes = []
    for line in text.splitlines():
        line = line.strip()
        if not line or line.startswith("#"):
            continue
        # The raw entry: merge_class.codeowners_entries strips the leading slash that anchors it.
        entry = line.split()[0]
        anchored = entry.startswith("/") or "/" in entry.rstrip("/")
        pattern = entry.strip("/")
        if not pattern:
            raise GateError(f"CODEOWNERS entry {entry!r} has no path")
        if not anchored:
            pattern = "**/" + pattern
        if entry.endswith("/"):
            regexes.append(mc.glob_regex(pattern + "/**"))
        else:
            regexes.append(mc.glob_regex(pattern))
            regexes.append(mc.glob_regex(pattern + "/**"))
    return regexes


def changed_paths(pages, expected):
    """Every path the PR touches, from slurped pull-request-files pages. Raises when the list is
    malformed or holds fewer files than the event reports (GitHub stops listing at 3,000)."""
    if not isinstance(pages, list) or any(not isinstance(page, list) for page in pages):
        raise GateError("pull request files response is not a list of pages")
    files = [item for page in pages for item in page]
    if not isinstance(expected, int) or isinstance(expected, bool) or expected < 1:
        raise GateError(f"changed file count {expected!r} is not a positive integer")
    if len(files) != expected:
        raise GateError(f"fetched {len(files)} changed files but the PR reports {expected}")
    paths = []
    for item in files:
        if not isinstance(item, dict) or not isinstance(item.get("filename"), str) or not item["filename"]:
            raise GateError("a changed file entry has no filename")
        paths.append(item["filename"])
        previous = item.get("previous_filename")
        if previous is not None:
            if not isinstance(previous, str) or not previous:
                raise GateError(f"{item['filename']}: previous_filename is not a path")
            paths.append(previous)
    return paths


def decide(paths, classes, owners):
    """(exit code, reason) for the changed paths."""
    owned = sorted({p for p in paths if any(rx.match(p) for rx in owners)})
    merge_class = mc.classify(paths, classes)
    if merge_class == "owner" or owned:
        named = sorted(set(owned) | {p for p in paths if mc.path_class(p, classes) == "owner"})
        shown = ", ".join(named[:10]) + (f" and {len(named) - 10} more" if len(named) > 10 else "")
        return OWNER, (f"owner review required: merge class {merge_class},"
                       f" {len(owned)} CODEOWNERS path(s); {shown}")
    return ENABLE, f"merge class {merge_class}; no CODEOWNERS path among {len(paths)} path(s)"


def gate(files_json, expected, classes_path=mc.CLASSES, codeowners_path=mc.CODEOWNERS):
    try:
        pages = json.loads(Path(files_json).read_text(encoding="utf-8"))
        paths = changed_paths(pages, expected)
        classes = mc.load_classes(classes_path)
        owners = codeowners_patterns(Path(codeowners_path).read_text(encoding="utf-8"))
    except (OSError, ValueError, KeyError, TypeError, GateError) as err:
        return UNKNOWN, f"cannot classify the PR, so auto-merge stays off: {err}"
    return decide(paths, classes, owners)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("files_json", help="output of gh api --paginate --slurp .../pulls/N/files")
    parser.add_argument("expected", help="changed_files from the pull_request event")
    args = parser.parse_args(argv)
    try:
        expected = int(args.expected)
    except ValueError:
        print(f"cannot classify the PR, so auto-merge stays off: changed file count {args.expected!r}")
        return UNKNOWN
    try:
        event = json.loads(Path(os.environ["GITHUB_EVENT_PATH"]).read_text(encoding="utf-8"))
        body = event["pull_request"]["body"]
        if body is not None and not isinstance(body, str):
            raise GateError("invalid PR description")
    except (OSError, ValueError, KeyError, TypeError, GateError):
        print("cannot read the PR description, so auto-merge stays off")
        return UNKNOWN
    if any(line.strip() == "<!-- manual-merge -->" for line in (body or "").splitlines()):
        print("manual merge requested in the PR description")
        return OWNER
    code, reason = gate(args.files_json, expected)
    print(reason)
    return code


if __name__ == "__main__":
    sys.exit(main())
