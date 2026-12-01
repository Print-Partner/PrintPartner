"""Tests for scripts/archive-reviewed-resources.py."""

import contextlib
import importlib.util
import io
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
            {"operation": "source.sync", "owner": "node", "participants": ["http.POST /sync", "job.sync"]},
        ],
        "live_formats": {
            "sqlite-schema": {"node_reads": 34, "rust_writes": 35},
            "kit-catalog": {"node_reads": 1, "rust_writes": "none"},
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

    def test_rejects_bad_schema_duplicate_op_unknown_kind_and_missing_required_fields(self):
        manifest, source_sync = _sample_inputs()
        bad_schema = {**manifest, "schema": "v1"}
        with self.assertRaises(ValueError):
            MOD.render_archive(bad_schema, source_sync)

        dup = json.loads(json.dumps(manifest))
        dup["resources"]["reviewed"].append({"operation": "tool.beta", "resources": []})
        with self.assertRaises(ValueError):
            MOD.render_archive(dup, source_sync)

        bad_kind = json.loads(json.dumps(manifest))
        bad_kind["resources"]["reviewed"][1]["resources"].append({"kind": "socket", "name": "x"})
        with self.assertRaises(ValueError):
            MOD.render_archive(bad_kind, source_sync)

        no_sync_participants = {"operation": "source.sync", "owner": "node"}
        with self.assertRaises(ValueError):
            MOD.render_archive(manifest, no_sync_participants)
        with self.assertRaises(ValueError):
            MOD.render_archive(manifest, {"operation": "source.sync", "owner": "node", "participants": []})

        missing_rust_writes = json.loads(json.dumps(manifest))
        del missing_rust_writes["live_formats"]["kit-catalog"]["rust_writes"]
        with self.assertRaises(ValueError):
            MOD.render_archive(missing_rust_writes, source_sync)

        missing_op_participants = json.loads(json.dumps(manifest))
        missing_op_participants["operations"][0]["participants"] = []
        with self.assertRaises(ValueError):
            MOD.render_archive(missing_op_participants, source_sync)

    def test_check_flag_detects_missing_matching_drifted_participant_ids_and_invalid_inputs(self):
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
            with contextlib.redirect_stderr(io.StringIO()):
                self.assertEqual(MOD.main([*base_args, "--check"]), 1)
                self.assertEqual(MOD.main(base_args), 0)
                self.assertEqual(MOD.main([*base_args, "--check"]), 0)

                # Same count, different participant ID must fail --check.
                swapped = json.loads(json.dumps(manifest))
                swapped["operations"][0]["participants"][1] = "job.different"
                manifest_path.write_text(json.dumps(swapped), encoding="utf-8")
                self.assertEqual(MOD.main([*base_args, "--check"]), 1)

                # Missing rust_writes in live_formats must fail --check instead of defaulting to none.
                manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
                bad_fmt = json.loads(json.dumps(manifest))
                del bad_fmt["live_formats"]["kit-catalog"]["rust_writes"]
                manifest_path.write_text(json.dumps(bad_fmt), encoding="utf-8")
                self.assertEqual(MOD.main([*base_args, "--check"]), 1)

                # Missing source.sync participants must fail --check instead of returning empty set.
                manifest_path.write_text(json.dumps(manifest), encoding="utf-8")
                sync_path.write_text(json.dumps({"operation": "source.sync", "owner": "node"}), encoding="utf-8")
                self.assertEqual(MOD.main([*base_args, "--check"]), 1)

                # Invalid live_formats versions (string digits, bad strings, non-positive/out-of-range ints) fail --check.
                sync_path.write_text(json.dumps(source_sync), encoding="utf-8")
                for fmt_name, field, bad_val in [
                    ("sqlite-schema", "node_reads", "34"),
                    ("sqlite-schema", "rust_writes", "35"),
                    ("sqlite-schema", "node_reads", 0),
                    ("sqlite-schema", "rust_writes", -1),
                    ("sqlite-schema", "node_reads", 2**32),
                    ("kit-catalog", "rust_writes", "none "),
                    ("kit-catalog", "rust_writes", "invalid"),
                    ("kit-catalog", "rust_writes", True),
                    ("kit-catalog", "rust_writes", None),
                ]:
                    bad_ver = json.loads(json.dumps(manifest))
                    bad_ver["live_formats"][fmt_name][field] = bad_val
                    manifest_path.write_text(json.dumps(bad_ver), encoding="utf-8")
                    self.assertEqual(MOD.main([*base_args, "--check"]), 1, (fmt_name, field, bad_val))

                # Whitespace-only participant ID drift must fail --check instead of normalizing away.
                ws_drift = json.loads(json.dumps(manifest))
                ws_drift["operations"][0]["participants"][1] = "job.sync "
                manifest_path.write_text(json.dumps(ws_drift), encoding="utf-8")
                self.assertEqual(MOD.main([*base_args, "--check"]), 1)

                # Malformed JSON returns exit 1 cleanly.
                manifest_path.write_text("{not json", encoding="utf-8")
                self.assertEqual(MOD.main([*base_args, "--check"]), 1)

    def test_rejects_invalid_live_formats_and_whitespace_or_delimiter_identifiers(self):
        manifest, source_sync = _sample_inputs()

        extra_field = json.loads(json.dumps(manifest))
        extra_field["live_formats"]["kit-catalog"]["extra"] = 1
        with self.assertRaises(ValueError):
            MOD.render_archive(extra_field, source_sync)

        both_import_and_resources = json.loads(json.dumps(manifest))
        both_import_and_resources["resources"]["reviewed"][0]["resources"] = []
        with self.assertRaises(ValueError):
            MOD.render_archive(both_import_and_resources, source_sync)

        for bad_pid in ("job.sync ", " job.sync", "job\tsync", "job\nsync", "job|sync", "job`sync"):
            bad_manifest = json.loads(json.dumps(manifest))
            bad_manifest["operations"][0]["participants"][1] = bad_pid
            with self.assertRaises(ValueError, msg=bad_pid):
                MOD.render_archive(bad_manifest, source_sync)

        for bad_op in ("tool.beta ", " tool.beta"):
            bad_manifest = json.loads(json.dumps(manifest))
            bad_manifest["resources"]["reviewed"][1]["operation"] = bad_op
            with self.assertRaises(ValueError, msg=bad_op):
                MOD.render_archive(bad_manifest, source_sync)

        bad_resource = json.loads(json.dumps(manifest))
        bad_resource["resources"]["reviewed"][1]["resources"][0]["name"] = "kit-catalog "
        with self.assertRaises(ValueError):
            MOD.render_archive(bad_resource, source_sync)

        bad_unresolved = json.loads(json.dumps(manifest))
        bad_unresolved["resources"]["unresolved"][0] = "tool.unreviewed "
        with self.assertRaises(ValueError):
            MOD.render_archive(bad_unresolved, source_sync)

        for bad_token in ("table:projects ", " table:projects", "table: projects"):
            bad_sync = json.loads(json.dumps(source_sync))
            bad_sync["participants"][0]["resources"][0] = bad_token
            with self.assertRaises(ValueError, msg=bad_token):
                MOD.render_archive(manifest, bad_sync)

    def test_committed_archive_matches_live_manifests_with_all_82_operations_and_69_participants(self):
        self.assertEqual(MOD.main(["--check"]), 0)
        manifest = json.loads(MOD.DEFAULT_MANIFEST.read_text(encoding="utf-8"))
        source_sync = json.loads(MOD.DEFAULT_SOURCE_SYNC.read_text(encoding="utf-8"))
        rows = MOD.resolve_reviewed_operations(manifest, source_sync)
        ops = MOD.resolve_node_operations(manifest)
        self.assertEqual(len(rows), 82)
        all_participants = [pid for op in ops for pid in op.participants]
        self.assertEqual(len(all_participants), 69)

        text = MOD.DEFAULT_OUTPUT.read_text(encoding="utf-8")
        for row in rows:
            self.assertIn(f"`{row.operation}`", text)
        for pid in all_participants:
            self.assertIn(f"`{pid}`", text)


if __name__ == "__main__":
    unittest.main()
