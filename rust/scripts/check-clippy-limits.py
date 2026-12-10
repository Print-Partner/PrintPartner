"""Limit Rust complexity findings on Linux."""

import argparse
from collections import Counter
import json
from pathlib import Path
import subprocess
import sys
import tempfile

LINTS = (
    "clippy::cognitive_complexity",
    "clippy::too_many_lines",
    "clippy::match_same_arms",
)
BASE_REF = "origin/main"
BASELINE = "clippy-limits-baseline.json"
ROOT = Path(__file__).resolve().parents[1]


def parse_counts(counts):
    if (
        not isinstance(counts, dict)
        or counts.keys() != set(LINTS)
        or any(type(n) is not int or n < 0 for n in counts.values())
    ):
        raise ValueError("baseline must contain nonnegative integer counts for every lint")
    return counts


def parse_baseline(text):
    return parse_counts(json.loads(text))


def parse_main_baseline(text):
    """Read origin/main's baseline, which may still hold the retired off/on modes."""
    baseline = json.loads(text)
    # GRE-2209 removed the desktop_rebuild feature; its "on" counts are the build.
    if isinstance(baseline, dict) and baseline.keys() == {"off", "on"}:
        return parse_counts(baseline["on"])
    return parse_counts(baseline)


def main_baseline():
    subprocess.run(
        ["git", "rev-parse", "--verify", BASE_REF + "^{commit}"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=True,
    )
    # A missing file is allowed only for the first landing, not a missing ref.
    listed = subprocess.run(
        ["git", "ls-tree", "--name-only", BASE_REF, "--", BASELINE],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=True,
    )
    if not listed.stdout.strip():
        return None
    shown = subprocess.run(
        ["git", "show", f"{BASE_REF}:./{BASELINE}"],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=True,
    )
    return parse_main_baseline(shown.stdout)


def clippy_command():
    command = [
        "cargo",
        "clippy",
        "--manifest-path",
        "Cargo.toml",
        "--locked",
        "--workspace",
        "--all-targets",
        "--keep-going",
        "--message-format=json",
    ]
    command += ["--"]
    for lint in LINTS:
        command += ["-W", lint]
    return command


def read_diagnostics(lines, members):
    """Count each source span once, not once per lib/test compilation."""
    hits = {}
    finished = False
    for line in lines:
        message = json.loads(line)
        if message.get("reason") == "build-finished":
            if message.get("success") is not True:
                raise ValueError("Clippy compilation failed")
            finished = True
        if message.get("reason") != "compiler-message":
            continue
        diagnostic = message["message"]
        code = (diagnostic.get("code") or {}).get("code")
        if diagnostic["level"] == "error":
            raise ValueError(diagnostic.get("rendered") or diagnostic["message"])
        if code in {"unknown_lints", "renamed_and_removed_lints"}:
            raise ValueError(diagnostic.get("rendered") or diagnostic["message"])
        if message["package_id"] not in members or code not in LINTS:
            continue
        spans = tuple(
            (span["file_name"], span["byte_start"], span["byte_end"])
            for span in diagnostic["spans"]
            if span["is_primary"]
        )
        if not spans:
            raise ValueError(f"{code} has no primary source span")
        hits[(code, spans)] = diagnostic.get("rendered") or diagnostic["message"]
    if not finished:
        raise ValueError("Clippy output has no successful build-finished record")
    counts = Counter(code for code, _ in hits)
    return {lint: counts[lint] for lint in LINTS}, hits


def scan(members):
    print("Checking Clippy limits", flush=True)
    with tempfile.TemporaryFile(mode="w+") as output:
        # Keep build progress on stderr and stream JSON through a temporary file.
        result = subprocess.run(clippy_command(), cwd=ROOT, stdout=output)
        output.seek(0)
        diagnostics = read_diagnostics(output, members)
        result.check_returncode()
        return diagnostics


def compare(actual, baseline, previous):
    failures = []
    for lint in LINTS:
        count, allowed = actual[lint], baseline[lint]
        print(f"{lint}: {count} findings (baseline {allowed})")
        if count != allowed:
            action = "fix new findings" if count > allowed else "lower the baseline"
            failures.append(f"{lint}: {action}")
        if previous is not None and allowed > previous[lint]:
            failures.append(f"{lint}: baseline rose over {BASE_REF}")
    for failure in failures:
        print(f"Clippy limits FAILED: {failure}")
    return 1 if failures else 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--update",
        action="store_true",
        help="regenerate counts; increases over origin/main still fail",
    )
    args = parser.parse_args()
    if sys.platform != "linux":
        raise ValueError("Clippy limits use a Linux baseline; run on Linux")
    previous = main_baseline()
    baseline = None if args.update else parse_baseline((ROOT / BASELINE).read_text())
    metadata = subprocess.run(
        [
            "cargo",
            "metadata",
            "--manifest-path",
            "Cargo.toml",
            "--locked",
            "--no-deps",
            "--format-version=1",
        ],
        cwd=ROOT,
        capture_output=True,
        text=True,
        check=True,
    )
    members = set(json.loads(metadata.stdout)["workspace_members"])
    if not members:
        raise ValueError("Cargo metadata has no workspace members")
    actual, hits = scan(members)
    if baseline is None:
        baseline = actual
    status = compare(actual, baseline, previous)
    for (lint, _), rendered in hits.items():
        if actual[lint] > baseline[lint]:
            print(rendered)
    if previous is None:
        print(f"{BASE_REF} has no {BASELINE} yet; first landing.")
    if status == 0:
        if args.update:
            (ROOT / BASELINE).write_text(json.dumps(actual, indent=2) + "\n")
        print("Clippy limits passed.")
    return status


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"Clippy limits error: {error}", file=sys.stderr)
        if isinstance(error, subprocess.CalledProcessError) and error.stderr:
            print(error.stderr, file=sys.stderr)
        sys.exit(2)
