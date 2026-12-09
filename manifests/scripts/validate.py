#!/usr/bin/env python3
"""Validate the canonical community manifests and their registry."""

from __future__ import annotations

import argparse
from pathlib import Path
import re
import sys
from typing import Any

from jsonschema import Draft202012Validator
from jsonschema.exceptions import SchemaError
import yaml


REPO_ROOT = Path(__file__).resolve().parents[2]
SCHEMA_DIR = REPO_ROOT / "manifests" / "schema"
COMMUNITY_MANIFEST_SLUG = re.compile(r"[a-z0-9][a-z0-9._-]{0,63}")
RESERVED_COMMUNITY_MANIFEST_SLUGS = {"kit-catalog", "registry-index"}


def _load_yaml(path: Path) -> tuple[Any | None, list[str]]:
    try:
        return yaml.safe_load(path.read_text(encoding="utf-8")), []
    except (OSError, UnicodeError, yaml.YAMLError) as error:
        return None, [f"{path}: YAML parse failed: {error}"]


def _validate_option_group_semantics(
    path: Path, document: dict[str, Any]
) -> list[str]:
    option_groups = document.get("option_groups")
    if not isinstance(option_groups, dict):
        return []
    selections = document.get("selections")
    selection_map = selections if isinstance(selections, dict) else {}

    errors: list[str] = []
    for group_id, raw_group in sorted(
        option_groups.items(), key=lambda item: str(item[0])
    ):
        if not isinstance(raw_group, dict):
            continue
        minimum = raw_group.get("min")
        maximum = raw_group.get("max")
        if (
            isinstance(minimum, int)
            and not isinstance(minimum, bool)
            and isinstance(maximum, int)
            and not isinstance(maximum, bool)
            and minimum > maximum
        ):
            errors.append(
                f"{path}: option_groups.{group_id}.min must not exceed max"
            )

        rule = raw_group.get("rule", "pick_one")
        effective_maximum: int | None = None
        if rule == "pick_one":
            effective_maximum = (
                min(maximum, 1)
                if isinstance(maximum, int) and not isinstance(maximum, bool)
                else 1
            )
        elif (
            rule in ("pick_any", "pick_n")
            and isinstance(maximum, int)
            and not isinstance(maximum, bool)
            and maximum >= 0
        ):
            effective_maximum = maximum

        selection = selection_map.get(group_id)
        selection_count: int | None = None
        if isinstance(selection, str):
            selection_count = 1
        elif isinstance(selection, list):
            selection_count = len(selection)
        if (
            effective_maximum is not None
            and selection_count is not None
            and selection_count > effective_maximum
        ):
            unit = "variant id" if effective_maximum == 1 else "variant ids"
            errors.append(
                f"{path}: selections.{group_id} must contain no more than "
                f"{effective_maximum} {unit}"
            )
    return errors


def validate_manifest(path: Path, schema_dir: Path = SCHEMA_DIR) -> list[str]:
    """Return deterministic validation errors for one versioned manifest."""
    document, errors = _load_yaml(path)
    if errors:
        return errors
    if not isinstance(document, dict):
        return [f"{path}: manifest must be a YAML mapping"]

    version = document.get("version")
    if not isinstance(version, int) or isinstance(version, bool):
        return [f"{path}: manifest version must be an integer"]
    if version not in (1, 2):
        return [f"{path}: unsupported manifest version {version}"]

    schema_path = schema_dir / f"print-partner-manifest-v{version}.json"
    try:
        schema = yaml.safe_load(schema_path.read_text(encoding="utf-8"))
        Draft202012Validator.check_schema(schema)
        validator = Draft202012Validator(schema)
    except SchemaError as error:
        return [f"{schema_path}: schema is invalid: {error.message}"]
    except (OSError, UnicodeError, yaml.YAMLError) as error:
        return [f"{schema_path}: schema load failed: {error}"]

    validation_errors = sorted(
        validator.iter_errors(document),
        key=lambda error: (list(error.absolute_path), error.message),
    )
    rendered: list[str] = []
    for error in validation_errors:
        field = ".".join(str(part) for part in error.absolute_path) or "<root>"
        rendered.append(f"{path}: schema validation failed at {field}: {error.message}")
    rendered.extend(_validate_option_group_semantics(path, document))
    return rendered


def check_registry(repo_root: Path = REPO_ROOT) -> list[str]:
    """Check each registry entry's slug and that its manifest exists under community/."""
    manifests_root = repo_root / "manifests"
    registry_path = manifests_root / "registry" / "index.yaml"
    registry, errors = _load_yaml(registry_path)
    if errors:
        return errors
    if not isinstance(registry, dict) or not isinstance(registry.get("entries"), list):
        return [f"{registry_path}: registry must contain an entries array"]

    community_root = (manifests_root / "community").resolve()
    for index, entry in enumerate(registry["entries"]):
        if not isinstance(entry, dict):
            errors.append(f"{registry_path}: entries[{index}] must be a mapping")
            continue
        slug = entry.get("slug")
        manifest_file = entry.get("manifest_file")
        if not isinstance(slug, str) or not slug:
            errors.append(f"{registry_path}: entries[{index}].slug must be a non-empty string")
            continue
        if (
            not COMMUNITY_MANIFEST_SLUG.fullmatch(slug)
            or slug in RESERVED_COMMUNITY_MANIFEST_SLUGS
        ):
            errors.append(
                f"{registry_path}: entries[{index}].slug must be 1 to 64 lowercase "
                "letters, digits, dots, hyphens or underscores, starting with a letter "
                "or digit, and not kit-catalog or registry-index"
            )
            continue
        if not isinstance(manifest_file, str) or not manifest_file:
            errors.append(
                f"{registry_path}: entries[{index}].manifest_file must be a non-empty string"
            )
            continue
        canonical = (community_root / manifest_file).resolve()
        if not canonical.is_relative_to(community_root):
            errors.append(
                f"{registry_path}: entries[{index}].manifest_file escapes manifests/community"
            )
            continue
        if not canonical.is_file():
            errors.append(f"{canonical}: canonical manifest source is missing")
    return errors


def validate_repository(repo_root: Path = REPO_ROOT) -> list[str]:
    """Validate every canonical community manifest and the registry."""
    manifests_root = repo_root / "manifests"
    errors: list[str] = []
    yaml_paths = sorted(manifests_root.rglob("*.yaml")) + sorted(
        manifests_root.rglob("*.yml")
    )
    for path in yaml_paths:
        document, parse_errors = _load_yaml(path)
        errors.extend(parse_errors)
        if parse_errors:
            continue
        if path.name == "manifest.yaml":
            errors.extend(validate_manifest(path, manifests_root / "schema"))
        elif document is not None and not isinstance(document, dict):
            errors.append(f"{path}: expected a YAML mapping")
    errors.extend(check_registry(repo_root))
    return errors


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--repo-root",
        type=Path,
        default=REPO_ROOT,
        help="repository root (defaults to the validator's checkout)",
    )
    args = parser.parse_args(argv)
    repo_root = args.repo_root.resolve()
    errors = validate_repository(repo_root)
    if errors:
        print("\n".join(errors), file=sys.stderr)
        return 1
    print("Manifest validation passed (v1/v2 schemas and registry).")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
