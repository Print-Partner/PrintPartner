#!/usr/bin/env python3
"""Generate or verify the historical archive of reviewed operation resource sets.

Preserves all reviewed resource sets from `ownership-manifest.json` and
`source-sync-ownership.json` under `docs/history/` ahead of RET-02 gateway
proxy and ownership manifest removal (`GRE-1115`).
"""

from __future__ import annotations

import argparse
import json
from dataclasses import dataclass
from pathlib import Path
import sys
from typing import Any

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_MANIFEST = ROOT / "rust/crates/pp-gateway/ownership-manifest.json"
DEFAULT_SOURCE_SYNC = ROOT / "web/apps/server/src/data/source-sync-ownership.json"
DEFAULT_OUTPUT = ROOT / "docs/history/reviewed-operation-resources.md"
EXPECTED_SCHEMA = "pp-ownership-manifest-v2"


@dataclass(frozen=True)
class ReviewedOperation:
    operation: str
    source: str
    tables: tuple[str, ...]
    files: tuple[str, ...]


def _parse_source_sync_resources(source_sync: dict[str, Any]) -> tuple[tuple[str, ...], tuple[str, ...]]:
    if source_sync.get("operation") != "source.sync":
        raise ValueError(f"expected source.sync ownership file, got {source_sync.get('operation')!r}")
    tables: set[str] = set()
    files: set[str] = set()
    for participant in source_sync.get("participants", []):
        for token in participant.get("resources", []):
            kind, sep, name = str(token).partition(":")
            if not sep or not name:
                raise ValueError(f"malformed source.sync resource token: {token!r}")
            if kind == "table":
                tables.add(name)
            elif kind == "file":
                files.add(name)
            else:
                raise ValueError(f"unknown source.sync resource kind: {kind!r}")
    return tuple(sorted(tables)), tuple(sorted(files))


def resolve_reviewed_operations(
    manifest: dict[str, Any],
    source_sync: dict[str, Any],
) -> list[ReviewedOperation]:
    if manifest.get("schema") != EXPECTED_SCHEMA:
        raise ValueError(f"expected manifest schema {EXPECTED_SCHEMA!r}, got {manifest.get('schema')!r}")
    resources_block = manifest.get("resources")
    if not isinstance(resources_block, dict) or not isinstance(resources_block.get("reviewed"), list):
        raise ValueError("manifest missing resources.reviewed list")

    sync_tables, sync_files = _parse_source_sync_resources(source_sync)
    resolved: list[ReviewedOperation] = []
    seen_ops: set[str] = set()

    for entry in resources_block["reviewed"]:
        operation = str(entry.get("operation") or "").strip()
        if not operation:
            raise ValueError("reviewed entry missing operation name")
        if operation in seen_ops:
            raise ValueError(f"duplicate reviewed operation: {operation!r}")
        seen_ops.add(operation)

        if "import" in entry:
            if entry["import"] != "source.sync":
                raise ValueError(f"unsupported import {entry['import']!r} on {operation!r}")
            resolved.append(
                ReviewedOperation(
                    operation=operation,
                    source="source-sync-ownership.json",
                    tables=sync_tables,
                    files=sync_files,
                )
            )
            continue

        raw_resources = entry.get("resources")
        if not isinstance(raw_resources, list):
            raise ValueError(f"reviewed entry {operation!r} missing resources list")
        tables: set[str] = set()
        files: set[str] = set()
        for item in raw_resources:
            kind = item.get("kind")
            name = str(item.get("name") or "").strip()
            if not name:
                raise ValueError(f"empty resource name in {operation!r}")
            if kind == "table":
                tables.add(name)
            elif kind == "file":
                files.add(name)
            else:
                raise ValueError(f"unknown resource kind {kind!r} in {operation!r}")
        resolved.append(
            ReviewedOperation(
                operation=operation,
                source="ownership-manifest.json",
                tables=tuple(sorted(tables)),
                files=tuple(sorted(files)),
            )
        )

    return resolved


def _fmt_names(names: tuple[str, ...]) -> str:
    if not names:
        return "—"
    return ", ".join(f"`{name}`" for name in names)


def render_archive(manifest: dict[str, Any], source_sync: dict[str, Any]) -> str:
    reviewed = resolve_reviewed_operations(manifest, source_sync)
    unresolved = manifest.get("resources", {}).get("unresolved", [])
    operations = manifest.get("operations", [])
    live_formats = manifest.get("live_formats", {})

    all_tables = sorted({table for row in reviewed for table in row.tables})
    all_files = sorted({family for row in reviewed for family in row.files})

    lines: list[str] = [
        "# Reviewed operation resource sets (historical archive)",
        "",
        "Historical archive preserved under `GRE-1115` (`RET-02`) before removing the",
        "compatibility ownership manifest and gateway proxy code.",
        "",
        "- **Provenance:** `rust/crates/pp-gateway/ownership-manifest.json`",
        "  (`pp-ownership-manifest-v2`) and",
        "  `web/apps/server/src/data/source-sync-ownership.json`",
        f"- **Counts:** {len(reviewed)} reviewed operations,"
        f" {len(unresolved)} unresolved operations,"
        f" {len(all_tables)} distinct SQLite tables,"
        f" {len(all_files)} distinct file families,"
        f" {len(operations)} Node-owned operations,"
        f" {len(live_formats)} `live_formats` entries",
        "- **Verify while source manifests exist:**",
        "  `python3 scripts/archive-reviewed-resources.py --check`",
        "",
        f"## Reviewed operations ({len(reviewed)})",
        "",
        "| # | Operation | Source | Tables | Files |",
        "| --- | --- | --- | --- | --- |",
    ]

    for index, row in enumerate(reviewed, start=1):
        lines.append(
            f"| {index} | `{row.operation}` | `{row.source}` |"
            f" {_fmt_names(row.tables)} | {_fmt_names(row.files)} |"
        )

    lines.extend([
        "",
        f"## Node-owned operations in manifest ({len(operations)})",
        "",
        "| Operation | Owner | Participants |",
        "| --- | --- | --- |",
    ])
    for op in operations:
        lines.append(
            f"| `{op['operation']}` | `{op['owner']}` | {len(op.get('participants', []))} |"
        )

    lines.extend([
        "",
        f"## Live formats in manifest ({len(live_formats)})",
        "",
        "| Format | Node reads | Rust writes |",
        "| --- | --- | --- |",
    ])
    for fmt, counts in live_formats.items():
        lines.append(
            f"| `{fmt}` | `{counts.get('node_reads', 'none')}` |"
            f" `{counts.get('rust_writes', 'none')}` |"
        )

    lines.append("")
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--manifest", type=Path, default=DEFAULT_MANIFEST)
    parser.add_argument("--source-sync", type=Path, default=DEFAULT_SOURCE_SYNC)
    parser.add_argument("--output", type=Path, default=DEFAULT_OUTPUT)
    parser.add_argument(
        "--check",
        action="store_true",
        help="verify the committed archive matches the manifests without writing",
    )
    args = parser.parse_args(argv)

    manifest = json.loads(args.manifest.read_text(encoding="utf-8"))
    source_sync = json.loads(args.source_sync.read_text(encoding="utf-8"))
    rendered = render_archive(manifest, source_sync)

    if args.check:
        if not args.output.is_file():
            print(f"archive missing: {args.output}", file=sys.stderr)
            return 1
        existing = args.output.read_text(encoding="utf-8")
        if existing != rendered:
            print(
                f"archive out of date: {args.output}; rerun scripts/archive-reviewed-resources.py",
                file=sys.stderr,
            )
            return 1
        return 0

    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text(rendered, encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
