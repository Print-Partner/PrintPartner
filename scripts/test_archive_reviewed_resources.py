"""Tests for scripts/archive-reviewed-resources.py."""

import importlib.util
import json
from pathlib import Path
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "scripts/archive-reviewed-resources.py"
SPEC = importlib.util.spec_from_file_location("archive_reviewed_resources", SCRIPT)
assert SPEC and SPEC.loader
MOD = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = MOD
SPEC.loader.exec_module(MOD)


def _sample_inputs() -> tuple[dict, dict]:
    manifest = {
        "schema": "pp-ownership-manifest-v2",
        "operations": [
            {"operation": "source.sync", "owner": "node", "participants": ["a", "b"]},
        ],
        "live_formats": {
            "sqlite-schema": {"node_reads": 34, "rust_writes": 35},
        },
        "resources": {
            "reviewed": [
                {"operation": "source.sync", "import": "source.sync"},
                {
                    "operation": "tool.beta",
                    "resources": [
                        {"kind": "file", "name": "kit-catalog"},
                        {"kind": "table", "name": "projects"},
                        {"kind": "table", "name": "app_settings"},
                    ],
                },
            ],
            "unresolved": ["tool.unreviewed"],
        },
    }
    source_sync = {
        "operation": "source.sync",
        "owner": "node",
        "participants": [
            {"id": "p1", "resources": ["table:projects", "file:source-workspace"]},
            {"id": "p2", "resources": ["table:source_docs", "file:source-workspace"]},
        ],
    }
    return manifest, source_sync


class ArchiveReviewedResourcesTests(unittest.TestCase):
    def test_resolves_source_sync_union_and_sorts_entries(self):
        manifest, source_sync = _sample_inputs()
        rows = MOD.resolve_reviewed_operations(manifest, source_sync)
        self.assertEqual(len(rows), 2)
        self.assertEqual(rows[0].operation, "source.sync")
        self.assertEqual(rows[0].tables, ("projects", "source_docs"))
        self.assertEqual(rows[0].files, ("source-workspace",))
        self.assertEqual(rows[1].tables, ("app_settings", "projects"))
        self.assertEqual(rows[1].files, ("kit-catalog",))

    def test_rejects_bad_schema_duplicate_op_or_unknown_kind(self):
        manifest, source_sync = _sample_inputs()
        bad_schema = {**manifest, "schema": "v1"}
        with self.assertRaises(ValueError):
            MOD.resolve_reviewed_operations(bad_schema, source_sync)

        dup = json.loads(json.dumps(manifest))
        dup["resources"]["reviewed"].append({"operation": "tool.beta", "resources": []})
        with self.assertRaises(ValueError):
            MOD.resolve_reviewed_operations(dup, source_sync)

        bad_kind = json.loads(json.dumps(manifest))
        bad_kind["resources"]["reviewed"][1]["resources"].append({"kind": "socket", "name": "x"})
        with self.assertRaises(ValueError):
            MOD.resolve_reviewed_operations(bad_kind, source_sync)

    def test_check_flag_detects_missing_matching_and_drifted_output(self):
        manifest, source_sync = _sample_inputs()
        with tempfile.TemporaryDirectory() as tmp:
            tmp_dir = Path(tmp)
            manifest_path = tmp_dir / "manifest.json"
            sync_path = tmp_dir / "sync.json"
            out_path = tmp_dir / "archive.md"
            manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
            sync_path.write_text(json.dumps(source_sync), encoding="utf-8")

            base_args = [
                "--manifest", str(manifest_path),
                "--source-sync", str(sync_path),
                "--output", str(out_path),
            ]
            self.assertEqual(MOD.main([*base_args, "--check"]), 1)
            self.assertEqual(MOD.main(base_args), 0)
            self.assertEqual(MOD.main([*base_args, "--check"]), 0)
            out_path.write_text("# drifted\n", encoding="utf-8")
            self.assertEqual(MOD.main([*base_args, "--check"]), 1)

    def test_committed_archive_matches_live_manifests_with_all_82_operations(self):
        self.assertEqual(MOD.main(["--check"]), 0)
        manifest = json.loads(MOD.DEFAULT_MANIFEST.read_text(encoding="utf-8"))
        source_sync = json.loads(MOD.DEFAULT_SOURCE_SYNC.read_text(encoding="utf-8"))
        rows = MOD.resolve_reviewed_operations(manifest, source_sync)
        self.assertEqual(len(rows), 82)
        text = MOD.DEFAULT_OUTPUT.read_text(encoding="utf-8")
        for row in rows:
            self.assertIn(f"`{row.operation}`", text)


if __name__ == "__main__":
    unittest.main()
