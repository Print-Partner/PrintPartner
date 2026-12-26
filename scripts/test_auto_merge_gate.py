import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

from scripts import auto_merge_gate as gate
from scripts import merge_class as mc


def pages(*paths, renamed_from=None):
    files = [{"filename": p} for p in paths]
    if renamed_from:
        files[0]["previous_filename"] = renamed_from
    return [files]


class GateTests(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)

    def run_gate(self, data, expected, **paths):
        files = Path(self.tmp.name) / "files.json"
        files.write_text(data if isinstance(data, str) else json.dumps(data), encoding="utf-8")
        return gate.gate(files, expected, **paths)

    def test_lane_paths_enable(self):
        code, reason = self.run_gate(pages("rust/crates/pp-api/src/lib.rs", "web/apps/ui/src/App.tsx"), 2)
        self.assertEqual(code, gate.ENABLE, reason)
        self.assertIn("merge class lane", reason)

    def test_sensitive_paths_still_enable(self):
        code, reason = self.run_gate(pages("AGENTS.md"), 1)
        self.assertEqual((code, reason.split(";")[0]), (gate.ENABLE, "merge class sensitive"))

    def test_owner_class_refuses(self):
        for path in (".github/workflows/auto-merge.yml", "scripts/merge_class.py", "Dockerfile.rust"):
            code, reason = self.run_gate(pages("README.md", path), 2)
            self.assertEqual(code, gate.OWNER, path)
            self.assertIn("owner review required", reason)
            self.assertIn(path, reason)

    def test_codeowners_path_refuses_even_when_class_is_not_owner(self):
        owners = Path(self.tmp.name) / "CODEOWNERS"
        owners.write_text("# comment\n/docs/owned/ @poitee\n/web/apps/ui/vite.config.ts @poitee\n",
                          encoding="utf-8")
        for path in ("docs/owned/a/b.md", "web/apps/ui/vite.config.ts"):
            code, reason = self.run_gate(pages(path), 1, codeowners_path=owners)
            self.assertEqual(code, gate.OWNER, path)
            self.assertIn("merge class lane, 1 CODEOWNERS path(s)", reason)

    def test_live_codeowners_paths_refuse(self):
        for path in ("rust/crates/pp-api/tests/snapshots/x.snap", "rust/scripts/check-boundaries.py",
                     "scripts/linear/pr_status_sync.py", "scripts/workaround-baseline.json"):
            self.assertEqual(self.run_gate(pages(path), 1)[0], gate.OWNER, path)

    def test_block_message_names_codeowners_and_owner_class_paths(self):
        owners = Path(self.tmp.name) / "CODEOWNERS"
        owners.write_text("/docs/owned/ @poitee\n", encoding="utf-8")
        code, reason = self.run_gate(pages("docs/owned/a.md", "Dockerfile.rust"), 2, codeowners_path=owners)
        self.assertEqual(code, gate.OWNER)
        self.assertIn("Dockerfile.rust, docs/owned/a.md", reason)

    def test_rename_out_of_an_owner_path_refuses(self):
        code, _ = self.run_gate(pages("notes/agent-guard.py", renamed_from="scripts/agent-guard.py"), 1)
        self.assertEqual(code, gate.OWNER)

    def test_short_file_list_fails_closed(self):
        code, reason = self.run_gate(pages("README.md"), 3001)
        self.assertEqual(code, gate.UNKNOWN)
        self.assertIn("fetched 1 changed files but the PR reports 3001", reason)

    def test_paginated_pages_are_joined(self):
        data = [[{"filename": f"rust/f{i}.rs"} for i in range(100)], [{"filename": "rust/g.rs"}]]
        self.assertEqual(self.run_gate(data, 101)[0], gate.ENABLE)

    def test_bad_responses_fail_closed(self):
        for data, expected in [
            ("not json", 1),
            ({"message": "API rate limit exceeded"}, 1),
            ([{"message": "Not Found"}], 1),
            ([[{"name": "README.md"}]], 1),
            ([[{"filename": ""}]], 1),
            ([[{"filename": "README.md", "previous_filename": 7}]], 1),
            ([[]], 0),
            (pages("README.md"), True),
        ]:
            code, reason = self.run_gate(data, expected)
            self.assertEqual(code, gate.UNKNOWN, data)
            self.assertIn("auto-merge stays off", reason)

    def test_missing_rules_fail_closed(self):
        missing = Path(self.tmp.name) / "absent"
        for kwargs in ({"classes_path": missing}, {"codeowners_path": missing}):
            self.assertEqual(self.run_gate(pages("README.md"), 1, **kwargs)[0], gate.UNKNOWN, kwargs)

    def test_cli_rejects_a_non_numeric_count(self):
        self.assertEqual(gate.main([str(Path(self.tmp.name) / "x"), "abc"]), gate.UNKNOWN)

    def run_workflow_gate(self, event, *paths):
        root = Path(self.tmp.name)
        files = root / "files.json"
        files.write_text(json.dumps(pages(*paths)), encoding="utf-8")
        env = os.environ.copy()
        env.pop("GITHUB_EVENT_PATH", None)
        if event is not None:
            payload = root / "event.json"
            payload.write_text(json.dumps(event), encoding="utf-8")
            env["GITHUB_EVENT_PATH"] = str(payload)
        return subprocess.run(
            [sys.executable, "-I", gate.__file__, str(files), str(len(paths))],
            text=True, capture_output=True, env=env, check=False,
        )

    def test_manual_hold_on_lane_and_sensitive_changes(self):
        body = "COMPUTE WINS\r\n\r\n  <!-- manual-merge -->  \r\n\r\nPrivate text"
        for action in ("opened", "reopened", "ready_for_review", "synchronize"):
            for paths in (("rust/Cargo.toml", "docs/development/ci.md"),
                          ("rust/crates/pp-storage/src/schema.rs",)):
                with self.subTest(action=action, paths=paths):
                    result = self.run_workflow_gate({"action": action, "pull_request": {"body": body}}, *paths)
                    self.assertEqual(result.returncode, gate.OWNER, result.stderr)
                    self.assertEqual(result.stdout, "manual merge requested in the PR description\n")

    def test_ordinary_pr_uses_existing_path_rules(self):
        for body in (None, "", "Use `<!-- manual-merge -->` to request a hold."):
            with self.subTest(body=body):
                result = self.run_workflow_gate({"pull_request": {"body": body}}, "rust/Cargo.toml")
                self.assertEqual(result.returncode, gate.ENABLE, result.stderr)
                self.assertIn("merge class lane", result.stdout)
        result = self.run_workflow_gate({"pull_request": {"body": None}}, "scripts/auto_merge_gate.py")
        self.assertEqual(result.returncode, gate.OWNER)
        self.assertIn("owner review required", result.stdout)

    def test_unreadable_event_or_invalid_body_keeps_auto_merge_off(self):
        for event in (None, [], {}, {"pull_request": {}}, {"pull_request": {"body": ["private"]}}):
            with self.subTest(event=event):
                result = self.run_workflow_gate(event, "README.md")
                self.assertEqual(result.returncode, gate.UNKNOWN, result.stderr)
                self.assertEqual(result.stdout, "cannot read the PR description, so auto-merge stays off\n")


class CodeownersPatternTests(unittest.TestCase):
    def matches(self, entry, path):
        return any(rx.match(path) for rx in gate.codeowners_patterns(f"{entry} @poitee\n"))

    def test_semantics(self):
        cases = [
            ("/scripts/linear/", "scripts/linear/a/b.py", True),
            ("/scripts/linear/", "scripts/linear", False),
            ("/Dockerfile.rust", "Dockerfile.rust", True),
            ("/Dockerfile.rust", "Dockerfile.rust.bak", False),
            ("/Dockerfile.rust", "sub/Dockerfile.rust", False),
            ("/scripts/", "scripts/x.py", True),
            ("/scripts/", "web/scripts/x.js", False),
            ("/rust/scripts/check-*", "rust/scripts/check-x.py", True),
            ("/rust/scripts/check-*", "rust/scripts/sub/check-x.py", False),
            ("/rust/crates/**/snapshots/", "rust/crates/pp-api/tests/snapshots/a.snap", True),
            ("/docs/owned", "docs/owned/x.md", True),
            ("CODEOWNERS", "deep/dir/CODEOWNERS", True),
            ("docs/owned", "other/docs/owned", False),
        ]
        for entry, path, expected in cases:
            self.assertEqual(self.matches(entry, path), expected, (entry, path))

    def test_every_live_entry_compiles_and_is_classified(self):
        text = mc.CODEOWNERS.read_text(encoding="utf-8")
        self.assertGreaterEqual(len(gate.codeowners_patterns(text)), len(mc.codeowners_entries(text)))
        self.assertEqual(mc.uncovered(mc.codeowners_entries(text), mc.load_classes()), [])


if __name__ == "__main__":
    unittest.main()
