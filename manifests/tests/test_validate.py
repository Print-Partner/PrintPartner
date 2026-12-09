from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

import yaml

from manifests.scripts.validate import (
    check_registry,
    validate_manifest,
)


REPO_ROOT = Path(__file__).resolve().parents[2]
FIXTURES = Path(__file__).parent / "fixtures"
SCHEMAS = REPO_ROOT / "manifests" / "schema"


class ManifestValidatorTests(unittest.TestCase):
    def test_accepts_valid_v1_and_v2_documents(self) -> None:
        for name in ("valid-v1.yaml", "valid-v2.yaml"):
            with self.subTest(name=name):
                self.assertEqual(validate_manifest(FIXTURES / name, SCHEMAS), [])

    def test_rejects_documents_against_their_versioned_schema(self) -> None:
        for name in ("invalid-v1.yaml", "invalid-v2.yaml"):
            with self.subTest(name=name):
                errors = validate_manifest(FIXTURES / name, SCHEMAS)
                self.assertTrue(errors, f"{name} unexpectedly passed validation")
                self.assertTrue(
                    any("schema validation failed" in error for error in errors),
                    errors,
                )

    def test_rejects_inverted_option_group_bounds(self) -> None:
        with TemporaryDirectory() as directory:
            root = Path(directory)
            for version in (1, 2):
                with self.subTest(version=version):
                    path = root / f"v{version}.yaml"
                    path.write_text(
                        "format: print-partner-manifest\n"
                        f"version: {version}\n"
                        "option_groups:\n"
                        "  toolhead:\n"
                        "    rule: pick_n\n"
                        "    min: 2\n"
                        "    max: 1\n"
                        "    parts:\n"
                        "      - '**/toolhead/**'\n"
                    )

                    errors = validate_manifest(path, SCHEMAS)

                    self.assertTrue(
                        any(
                            "option_groups.toolhead.min must not exceed max" in error
                            for error in errors
                        ),
                        errors,
                    )

    def test_rejects_duplicate_multi_select_values(self) -> None:
        with TemporaryDirectory() as directory:
            path = Path(directory) / "duplicate-selection.yaml"
            path.write_text(
                "format: print-partner-manifest\n"
                "version: 2\n"
                "selections:\n"
                "  extras: [skirts, skirts]\n"
            )

            errors = validate_manifest(path, SCHEMAS)

            self.assertTrue(
                any("schema validation failed at selections.extras" in error for error in errors),
                errors,
            )

    def test_rejects_pick_one_bounds_above_one(self) -> None:
        with TemporaryDirectory() as directory:
            root = Path(directory)
            for version in (1, 2):
                with self.subTest(version=version):
                    path = root / f"v{version}.yaml"
                    path.write_text(
                        "format: print-partner-manifest\n"
                        f"version: {version}\n"
                        "option_groups:\n"
                        "  toolhead:\n"
                        "    rule: pick_one\n"
                        "    max: 2\n"
                        "    parts: ['**/toolhead/**']\n"
                    )

                    errors = validate_manifest(path, SCHEMAS)

                    self.assertTrue(
                        any(
                            "schema validation failed at option_groups.toolhead.max"
                            in error
                            for error in errors
                        ),
                        errors,
                    )

    def test_rejects_selection_above_known_group_maximum(self) -> None:
        with TemporaryDirectory() as directory:
            path = Path(directory) / "too-many-selections.yaml"
            path.write_text(
                "format: print-partner-manifest\n"
                "version: 2\n"
                "option_groups:\n"
                "  extras:\n"
                "    rule: pick_n\n"
                "    max: 2\n"
                "    parts: ['extras/**']\n"
                "selections:\n"
                "  extras: [skirts, panels, screen]\n"
            )

            errors = validate_manifest(path, SCHEMAS)

            self.assertTrue(
                any(
                    "selections.extras must contain no more than 2 variant ids"
                    in error
                    for error in errors
                ),
                errors,
            )

    def test_rejects_multiple_pick_one_selection_ids(self) -> None:
        with TemporaryDirectory() as directory:
            path = Path(directory) / "too-many-pick-one-selections.yaml"
            path.write_text(
                "format: print-partner-manifest\n"
                "version: 2\n"
                "option_groups:\n"
                "  toolhead:\n"
                "    rule: pick_one\n"
                "    parts: ['toolhead/**']\n"
                "selections:\n"
                "  toolhead: [stock, addon]\n"
            )

            errors = validate_manifest(path, SCHEMAS)

            self.assertTrue(
                any(
                    "selections.toolhead must contain no more than 1 variant id"
                    in error
                    for error in errors
                ),
                errors,
            )

    def test_rejects_pick_one_selection_above_explicit_zero_maximum(self) -> None:
        with TemporaryDirectory() as directory:
            path = Path(directory) / "disabled-pick-one-selection.yaml"
            path.write_text(
                "format: print-partner-manifest\n"
                "version: 2\n"
                "option_groups:\n"
                "  disabled:\n"
                "    rule: pick_one\n"
                "    max: 0\n"
                "    parts: ['disabled/**']\n"
                "selections:\n"
                "  disabled: legacy\n"
            )

            errors = validate_manifest(path, SCHEMAS)

            self.assertTrue(
                any(
                    "selections.disabled must contain no more than 0 variant ids"
                    in error
                    for error in errors
                ),
                errors,
            )

    def test_rejects_unsupported_manifest_versions(self) -> None:
        errors = validate_manifest(FIXTURES / "unsupported-v3.yaml", SCHEMAS)
        self.assertTrue(any("unsupported manifest version 3" in error for error in errors), errors)

    def test_rejects_missing_string_and_boolean_versions(self) -> None:
        with TemporaryDirectory() as directory:
            root = Path(directory)
            cases = {
                "missing.yaml": "format: print-partner-manifest\n",
                "string.yaml": "format: print-partner-manifest\nversion: '2'\n",
                "boolean.yaml": "format: print-partner-manifest\nversion: true\n",
            }
            for name, document in cases.items():
                with self.subTest(name=name):
                    path = root / name
                    path.write_text(document)
                    errors = validate_manifest(path, SCHEMAS)
                    self.assertTrue(
                        any("manifest version must be an integer" in error for error in errors),
                        errors,
                    )

    def test_rejects_malformed_json_schema(self) -> None:
        with TemporaryDirectory() as directory:
            root = Path(directory)
            manifest = root / "manifest.yaml"
            schema_dir = root / "schema"
            schema_dir.mkdir()
            manifest.write_text("format: print-partner-manifest\nversion: 1\n")
            (schema_dir / "print-partner-manifest-v1.json").write_text(
                '{"type": "not-a-json-schema-type"}'
            )

            errors = validate_manifest(manifest, schema_dir)

            self.assertTrue(any("schema is invalid" in error for error in errors), errors)

    def write_registry(self, root: Path, entries: list) -> None:
        canonical = root / "manifests/community/example/manifest.yaml"
        registry = root / "manifests/registry/index.yaml"
        canonical.parent.mkdir(parents=True)
        registry.parent.mkdir(parents=True)
        canonical.write_text("format: print-partner-manifest\nversion: 1\n")
        registry.write_text(yaml.safe_dump({"entries": entries}))

    def test_repository_registry_is_valid(self) -> None:
        self.assertEqual(check_registry(REPO_ROOT), [])

    def test_rejects_invalid_registry_slugs(self) -> None:
        for slug in (
            "kit-catalog", "registry-index", "", None, 7, "Example",
            "../escape", "a/b", "a\\b", ".hidden", "-prefix", "_prefix",
            "has space", "éxample", "example\n", "a" * 65,
        ):
            with self.subTest(slug=slug), TemporaryDirectory() as directory:
                root = Path(directory)
                self.write_registry(root, [
                    {"slug": "valid-first", "manifest_file": "example/manifest.yaml"},
                    {"slug": slug, "manifest_file": "example/manifest.yaml"},
                ])
                errors = check_registry(root)
                self.assertTrue(any("entries[1].slug" in error for error in errors), errors)

    def test_accepts_valid_registry_slug_near_misses(self) -> None:
        slugs = (
            "kit-catalog-v2", "registry-index-v2", "kit-catalog_", "registry-index.",
            "0", "a" * 64, "a.b_c-d",
        )
        with TemporaryDirectory() as directory:
            root = Path(directory)
            self.write_registry(root, [
                {"slug": slug, "manifest_file": "example/manifest.yaml"} for slug in slugs
            ])
            self.assertEqual(check_registry(root), [])

    def test_rejects_missing_or_escaping_manifest_files(self) -> None:
        for manifest_file, expected in (
            ("missing/manifest.yaml", "canonical manifest source is missing"),
            ("../registry/index.yaml", "escapes manifests/community"),
        ):
            with self.subTest(manifest_file=manifest_file), TemporaryDirectory() as directory:
                root = Path(directory)
                self.write_registry(root, [{"slug": "example", "manifest_file": manifest_file}])
                errors = check_registry(root)
                self.assertTrue(any(expected in error for error in errors), errors)

if __name__ == "__main__":
    unittest.main()
