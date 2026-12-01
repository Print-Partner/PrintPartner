#!/usr/bin/env python3
"""Generate or verify the historical archive of reviewed operation resource sets.

Preserves all reviewed resource sets, Node-owned operation participants, and
live-format declarations from `ownership-manifest.json` and
`source-sync-ownership.json` under `docs/history/` ahead of RET-02 gateway
proxy and ownership manifest removal (`GRE-1115`).
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import json
from pathlib import Path
import sys
from typing import Any

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_MANIFEST = ROOT / "rust/crates/pp-gateway/ownership-manifest.json"
DEFAULT_SOURCE_SYNC = ROOT / "web/apps/server/src/data/source-sync-ownership.json"
DEFAULT_OUTPUT = ROOT / "docs/history/reviewed-operation-resources.md"
EXPECTED_SCHEMA = "pp-ownership-manifest-v2"
MAX_U32 = 0xFFFF_FFFF
EXPECTED_LIVE_FORMATS = frozenset({
    "sqlite-schema",
    "source-revision-workspace",
    "source-covers",
    "kit-catalog",
    "path-hints",
    "community-manifests",
    "accepted-thumbnails",
    "custom-filaments",
    "filament-catalog",
    "assistant-domain",
})
EXPECTED_LIVE_FORMAT_FIELDS = frozenset({"node_reads", "rust_writes"})


@dataclass(frozen=True)
class SourceSyncOwnership:
    owner: str
    participant_ids: frozenset[str]
    tables: tuple[str, ...]
    files: tuple[str, ...]


@dataclass(frozen=True)
class ReviewedOperation:
    operation: str
    source: str
    tables: tuple[str, ...]
    files: tuple[str, ...]


@dataclass(frozen=True)
class NodeOperation:
    operation: str
    owner: str
    participants: tuple[str, ...]


@dataclass(frozen=True)
class LiveFormat:
    name: str
    node_reads: str
    rust_writes: str


def _require_non_empty_str(value: Any, label: str) -> str:
    if not isinstance(value, str) or not value:
        raise ValueError(f"{label} must be a non-empty string")
    if value != value.strip():
        raise ValueError(f"{label} must not have leading or trailing whitespace: {value!r}")
    if any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in value):
        raise ValueError(f"{label} must not contain control characters: {value!r}")
    if "|" in value or "`" in value:
        raise ValueError(f"markdown table delimiter character in {label}: {value!r}")
    return value


def _parse_positive_u32(value: Any, label: str) -> str:
    if not isinstance(value, int) or isinstance(value, bool) or not (1 <= value <= MAX_U32):
        raise ValueError(f"{label} must be an integer in 1..={MAX_U32}")
    return str(value)


def _parse_rust_writes(value: Any, label: str) -> str:
    if value == "none":
        return "none"
    try:
        return _parse_positive_u32(value, label)
    except ValueError as err:
        raise ValueError(f"{label} must be an integer in 1..={MAX_U32} or 'none'") from err


def _format_set_diff(
    actual: set[str] | frozenset[str],
    expected: set[str] | frozenset[str],
    *,
    missing_label: str = "missing",
    extra_label: str = "unknown",
) -> str:
    details: list[str] = []
    missing = sorted(expected - actual)
    extra = sorted(actual - expected)
    if missing:
        details.append(f"{missing_label} {missing!r}")
    if extra:
        details.append(f"{extra_label} {extra!r}")
    return ", ".join(details)


def _parse_source_sync_resources(source_sync: Any) -> SourceSyncOwnership:
    if not isinstance(source_sync, dict) or source_sync.get("operation") != "source.sync":
        raise ValueError(
            f"expected source.sync ownership object, got {getattr(source_sync, 'get', lambda *_: None)('operation')!r}"
        )
    owner = _require_non_empty_str(source_sync.get("owner"), "source.sync owner")
    participants = source_sync.get("participants")
    if not isinstance(participants, list) or not participants:
        raise ValueError("source.sync missing non-empty participants list")

    seen_pids: set[str] = set()
    tables: set[str] = set()
    files: set[str] = set()
    for index, participant in enumerate(participants):
        if not isinstance(participant, dict):
            raise ValueError(f"source.sync participant[{index}] must be an object")
        pid = _require_non_empty_str(participant.get("id"), f"source.sync participant[{index}].id")
        if pid in seen_pids:
            raise ValueError(f"duplicate source.sync participant id: {pid!r}")
        seen_pids.add(pid)
        p_owner = _require_non_empty_str(participant.get("owner"), f"source.sync participant[{index}].owner")
        if p_owner != owner:
            raise ValueError(f"source.sync participant {pid!r} owner {p_owner!r} != {owner!r}")
        resources = participant.get("resources")
        if not isinstance(resources, list) or not resources:
            raise ValueError(f"source.sync participant[{index}] missing non-empty resources list")
        for token in resources:
            token_str = _require_non_empty_str(token, "source.sync resource token")
            kind, sep, name = token_str.partition(":")
            if not sep:
                raise ValueError(f"malformed source.sync resource token: {token_str!r}")
            clean_name = _require_non_empty_str(name, f"source.sync resource name in {token_str!r}")
            if kind == "table":
                tables.add(clean_name)
            elif kind == "file":
                files.add(clean_name)
            else:
                raise ValueError(f"unknown source.sync resource kind: {kind!r}")
    return SourceSyncOwnership(
        owner=owner,
        participant_ids=frozenset(seen_pids),
        tables=tuple(sorted(tables)),
        files=tuple(sorted(files)),
    )


def resolve_reviewed_operations(
    manifest: dict[str, Any],
    source_sync: dict[str, Any],
) -> list[ReviewedOperation]:
    if manifest.get("schema") != EXPECTED_SCHEMA:
        raise ValueError(f"expected manifest schema {EXPECTED_SCHEMA!r}, got {manifest.get('schema')!r}")
    resources_block = manifest.get("resources")
    if not isinstance(resources_block, dict):
        raise ValueError("manifest missing resources object")
    raw_reviewed = resources_block.get("reviewed")
    if not isinstance(raw_reviewed, list) or not raw_reviewed:
        raise ValueError("manifest missing non-empty resources.reviewed list")
    unresolved = resources_block.get("unresolved")
    if not isinstance(unresolved, list):
        raise ValueError("manifest resources.unresolved must be a list of non-empty strings")
    for index, item in enumerate(unresolved):
        _require_non_empty_str(item, f"resources.unresolved[{index}]")

    sync = _parse_source_sync_resources(source_sync)
    operations = resolve_node_operations(manifest)
    source_sync_op = next((op for op in operations if op.operation == "source.sync"), None)
    if source_sync_op is None:
        raise ValueError("manifest missing 'source.sync' entry in operations")
    if source_sync_op.owner != sync.owner:
        raise ValueError(
            f"source.sync owner mismatch: manifest has {source_sync_op.owner!r}, source-sync-ownership has {sync.owner!r}"
        )
    manifest_pids = frozenset(source_sync_op.participants)
    if manifest_pids != sync.participant_ids:
        raise ValueError(
            f"source.sync participant set mismatch: "
            f"{_format_set_diff(manifest_pids, sync.participant_ids, missing_label='missing in manifest', extra_label='unexpected in manifest')}"
        )

    resolved: list[ReviewedOperation] = []
    seen_ops: set[str] = set()

    for entry in raw_reviewed:
        if not isinstance(entry, dict):
            raise ValueError("reviewed entry must be an object")
        operation = _require_non_empty_str(entry.get("operation"), "reviewed entry operation")
        if operation in seen_ops:
            raise ValueError(f"duplicate reviewed operation: {operation!r}")
        seen_ops.add(operation)

        if "import" in entry:
            if "resources" in entry:
                raise ValueError(f"reviewed entry {operation!r} cannot specify both 'import' and 'resources'")
            if entry["import"] != "source.sync":
                raise ValueError(f"unsupported import {entry['import']!r} on {operation!r}")
            resolved.append(
                ReviewedOperation(
                    operation=operation,
                    source="source-sync-ownership.json",
                    tables=sync.tables,
                    files=sync.files,
                )
            )
            continue

        raw_resources = entry.get("resources")
        if not isinstance(raw_resources, list):
            raise ValueError(f"reviewed entry {operation!r} missing resources list")
        tables: set[str] = set()
        files: set[str] = set()
        for item in raw_resources:
            if not isinstance(item, dict):
                raise ValueError(f"resource item in {operation!r} must be an object")
            kind = item.get("kind")
            name = _require_non_empty_str(item.get("name"), f"resource name in {operation!r}")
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


def resolve_node_operations(manifest: dict[str, Any]) -> list[NodeOperation]:
    raw_ops = manifest.get("operations")
    if not isinstance(raw_ops, list) or not raw_ops:
        raise ValueError("manifest missing non-empty operations list")

    operations: list[NodeOperation] = []
    seen_ops: set[str] = set()
    for index, entry in enumerate(raw_ops):
        if not isinstance(entry, dict):
            raise ValueError(f"operations[{index}] must be an object")
        op_name = _require_non_empty_str(entry.get("operation"), f"operations[{index}].operation")
        if op_name in seen_ops:
            raise ValueError(f"duplicate manifest operation: {op_name!r}")
        seen_ops.add(op_name)
        owner = _require_non_empty_str(entry.get("owner"), f"operations[{op_name}].owner")
        raw_participants = entry.get("participants")
        if not isinstance(raw_participants, list) or not raw_participants:
            raise ValueError(f"operations[{op_name}] missing non-empty participants list")
        participants: list[str] = []
        seen_participants: set[str] = set()
        for pid in raw_participants:
            pid_str = _require_non_empty_str(pid, f"participant id in {op_name}")
            if pid_str in seen_participants:
                raise ValueError(f"duplicate participant {pid_str!r} in {op_name!r}")
            seen_participants.add(pid_str)
            participants.append(pid_str)
        operations.append(NodeOperation(operation=op_name, owner=owner, participants=tuple(participants)))
    return operations


def resolve_live_formats(manifest: dict[str, Any]) -> list[LiveFormat]:
    raw_formats = manifest.get("live_formats")
    if not isinstance(raw_formats, dict) or not raw_formats:
        raise ValueError("manifest missing non-empty live_formats map")

    format_names = {_require_non_empty_str(name, "live_formats key") for name in raw_formats}
    if format_names != EXPECTED_LIVE_FORMATS:
        raise ValueError(f"live_formats invalid keys: {_format_set_diff(format_names, EXPECTED_LIVE_FORMATS)}")

    formats: list[LiveFormat] = []
    for fmt_name, counts in raw_formats.items():
        if not isinstance(counts, dict):
            raise ValueError(f"live_formats[{fmt_name!r}] must be an object")
        actual_fields = set(counts.keys())
        if actual_fields != EXPECTED_LIVE_FORMAT_FIELDS:
            raise ValueError(
                f"live_formats[{fmt_name!r}] invalid fields: {_format_set_diff(actual_fields, EXPECTED_LIVE_FORMAT_FIELDS)}"
            )
        node_reads = _parse_positive_u32(counts["node_reads"], f"live_formats[{fmt_name!r}].node_reads")
        rust_writes = _parse_rust_writes(counts["rust_writes"], f"live_formats[{fmt_name!r}].rust_writes")
        formats.append(
            LiveFormat(
                name=fmt_name,
                node_reads=node_reads,
                rust_writes=rust_writes,
            )
        )
    return formats


def _fmt_names(names: tuple[str, ...]) -> str:
    if not names:
        return "—"
    for name in names:
        if "|" in name or "`" in name:
            raise ValueError(f"markdown table delimiter character in identifier: {name!r}")
    return ", ".join(f"`{name}`" for name in names)


def render_archive(manifest: dict[str, Any], source_sync: dict[str, Any]) -> str:
    if not isinstance(manifest, dict):
        raise ValueError("manifest must be a JSON object")
    reviewed = resolve_reviewed_operations(manifest, source_sync)
    unresolved = manifest["resources"]["unresolved"]
    operations = resolve_node_operations(manifest)
    live_formats = resolve_live_formats(manifest)

    all_tables = sorted({table for row in reviewed for table in row.tables})
    all_files = sorted({family for row in reviewed for family in row.files})
    total_participants = sum(len(op.participants) for op in operations)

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
        f" {len(operations)} Node-owned operations ({total_participants} participant IDs),"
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
        "| Operation | Owner | Count | Participants |",
        "| --- | --- | --- | --- |",
    ])
    for op in operations:
        lines.append(
            f"| `{op.operation}` | `{op.owner}` | {len(op.participants)} | {_fmt_names(op.participants)} |"
        )

    lines.extend([
        "",
        f"## Live formats in manifest ({len(live_formats)})",
        "",
        "| Format | Node reads | Rust writes |",
        "| --- | --- | --- |",
    ])
    for fmt in live_formats:
        lines.append(f"| `{fmt.name}` | `{fmt.node_reads}` | `{fmt.rust_writes}` |")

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

    try:
        manifest = json.loads(args.manifest.read_text(encoding="utf-8"))
        source_sync = json.loads(args.source_sync.read_text(encoding="utf-8"))
        rendered = render_archive(manifest, source_sync)
    except ValueError as err:
        print(f"invalid manifest: {err}", file=sys.stderr)
        return 1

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
