"""Unit tests for pure helpers in scripts/cutover-rehearsal.py."""

from __future__ import annotations

import importlib.util
from pathlib import Path
import tempfile
import unittest

SCRIPT_PATH = Path(__file__).resolve().parent / "cutover-rehearsal.py"
SPEC = importlib.util.spec_from_file_location("cutover_rehearsal", SCRIPT_PATH)
assert SPEC is not None and SPEC.loader is not None
MOD = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(MOD)


class CutoverRehearsalTests(unittest.TestCase):
    def test_compare_immutable_inventories_detects_no_diff_on_match(self) -> None:
        base = {
            "build_ids": [1, 2, 5],
            "source_ids": [1, 2],
            "plan_revision_count": 10,
            "plan_revisions_sha256": "aaa",
            "required_unit_count": 47,
            "required_units_sha256": "bbb",
            "accepted_plate_count": 6,
            "accepted_plates_sha256": "ccc",
            "open_drafts": [(3, 1, "open")],
            "open_unmatched_prints": 18,
            "users_count": 1,
            "schema_version": 34,
            "sessions_count": 2,
        }
        upgraded = {**base, "schema_version": 57, "sessions_count": 0}
        self.assertEqual(MOD.compare_immutable_inventories(base, upgraded), [])

    def test_compare_immutable_inventories_flags_changed_ids(self) -> None:
        base = {
            "build_ids": [1, 2],
            "source_ids": [1],
            "plan_revision_count": 2,
            "plan_revisions_sha256": "aaa",
            "required_unit_count": 4,
            "required_units_sha256": "bbb",
            "accepted_plate_count": 1,
            "accepted_plates_sha256": "ccc",
            "open_drafts": [],
            "open_unmatched_prints": 18,
            "users_count": 1,
        }
        mutated = {**base, "required_units_sha256": "changed", "open_unmatched_prints": 17}
        mismatches = MOD.compare_immutable_inventories(base, mutated)
        self.assertEqual(len(mismatches), 2)
        self.assertTrue(any("required_units_sha256" in m for m in mismatches))
        self.assertTrue(any("open_unmatched_prints" in m for m in mismatches))

    def test_merge_cookies_overrides_duplicate_keys(self) -> None:
        merged = MOD.merge_cookies("a=1; b=2", ["b=3", "c=4"])
        self.assertEqual(merged, "a=1; b=3; c=4")

    def test_directory_digest_detects_single_byte_change(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            target = root / "print-partner.db"
            target.write_bytes(b"original-bytes")
            first = MOD.directory_digest(root)
            target.write_bytes(b"modified-bytes")
            second = MOD.directory_digest(root)
            self.assertNotEqual(first["sha256"], second["sha256"])

    def test_markdown_report_keeps_synthetic_label_and_omits_secrets(self) -> None:
        report = {
            "timestamp_utc": "2026-12-07T22:00:00Z",
            "artifact_pins": {
                "git_commit": "abcdef123456",
                "node_version": "v24.21.0",
                "pp_server_path": "rust/target/release/pp-server",
                "pp_server_sha256": "1111",
                "bundle_manifest_sha256": "2222",
            },
            "dataset": {
                "dataset_class": "synthetic",
                "label": MOD.SYNTHETIC_LABEL,
            },
            "total_duration_ms": 5000,
            "phases": [
                {"phase": "phase_0", "title": "Inventory", "duration_ms": 100, "passed": True},
            ],
        }
        md = MOD.format_markdown_report(report)
        self.assertIn(MOD.SYNTHETIC_LABEL, md)
        self.assertIn("`abcdef123456`", md)
        self.assertNotIn(MOD.OWNER_PASSWORD, md)
        self.assertNotIn("ppk_", md)


if __name__ == "__main__":
    unittest.main()
