import contextlib
import importlib.util
import io
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = Path(__file__).with_name("check-case-collisions.py")
SPEC = importlib.util.spec_from_file_location("check_case_collisions", SCRIPT)
CHECK = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(CHECK)


class CaseCollisionTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        subprocess.run(["git", "init", "-q", str(self.root)], check=True)
        self.blob = subprocess.run(
            ["git", "-C", str(self.root), "hash-object", "-w", "--stdin"],
            input=b"fixture\n",
            capture_output=True,
            check=True,
        ).stdout.decode().strip()

    def index_paths(self, *paths):
        for path in paths:
            subprocess.run(
                [
                    "git",
                    "-C",
                    str(self.root),
                    "update-index",
                    "--add",
                    "--cacheinfo",
                    f"100644,{self.blob},{path}",
                ],
                check=True,
            )

    def stage_worktree_file(self, path):
        target = self.root / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text("ok\n", encoding="utf-8")
        subprocess.run(["git", "-C", str(self.root), "add", "--", path], check=True)

    def test_empty_index_passes(self):
        self.assertEqual(CHECK.collisions(self.root), [])
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(CHECK.main(self.root), 0)
        self.assertIn("0 tracked paths", out.getvalue())

    def test_distinct_paths_and_safe_same_stem_pairs_pass(self):
        for path in (
            "README.md",
            "web/apps/ui/src/library/SourceFiles.tsx",
            "web/apps/ui/src/library/SourceFiles.test.tsx",
            "web/apps/ui/src/library/sourceFilesModel.ts",
            "web/apps/ui/src/library/sourceFilesModel.test.ts",
            "web/apps/future/src/App.tsx",
            "web/apps/future/src/App.css",
            "web/scripts/desktop-parity/gre487.md",
            "web/scripts/desktop-parity/gre487.mts",
            "web/packages/domain/src/index.js",
            "web/packages/domain/src/index.d.ts",
            "web/packages/domain/src/mod.js",
            "web/packages/domain/src/mod.mjs",
            "web/apps/ui/src/foo.ts",
            "web/apps/ui/src/foo.test.ts",
        ):
            self.stage_worktree_file(path)
        self.assertEqual(CHECK.collisions(self.root), [])
        out = io.StringIO()
        with contextlib.redirect_stdout(out):
            self.assertEqual(CHECK.main(self.root), 0)
        self.assertIn("15 tracked paths", out.getvalue())

    def test_same_directory_file_case_collision_fails(self):
        self.index_paths("docs/Guide.md", "docs/guide.md")
        found = CHECK.collisions(self.root)
        self.assertEqual(
            found,
            ["case-insensitive path collision: docs/Guide.md vs docs/guide.md"],
        )

    def test_root_level_case_collision_fails(self):
        self.index_paths("README.md", "readme.md")
        found = CHECK.collisions(self.root)
        self.assertEqual(found, ["case-insensitive path collision: README.md vs readme.md"])

    def test_directory_casing_mismatch_fails_with_offending_paths(self):
        self.index_paths("web/Utils/a.ts", "web/utils/b.ts")
        found = CHECK.collisions(self.root)
        self.assertEqual(len(found), 1)
        self.assertIn("web/Utils vs web/utils", found[0])
        self.assertIn("web/Utils/a.ts", found[0])
        self.assertIn("web/utils/b.ts", found[0])

    def test_nested_directory_mismatch_avoids_redundant_matching_child_reports(self):
        only_parent = CHECK.find_collisions(["A/Sub/x.txt", "a/Sub/y.txt"])
        self.assertEqual(len(only_parent), 1)
        self.assertIn("A vs a", only_parent[0])

        both = CHECK.find_collisions(["A/sub/x.txt", "a/Sub/y.txt"])
        self.assertEqual(len(both), 2)
        self.assertIn("A vs a", both[0])
        self.assertIn("A/sub vs a/Sub", both[1])

    def test_file_vs_directory_case_collision_fails(self):
        self.index_paths("docs/guide", "docs/Guide/intro.md")
        found = CHECK.collisions(self.root)
        self.assertEqual(
            found,
            ["case-insensitive file/directory collision: docs/Guide/intro.md vs docs/guide"],
        )

    def test_unicode_casefold_and_normalization_collisions_fail(self):
        self.index_paths("fixtures/Straße.stl", "fixtures/STRASSE.stl")
        found = CHECK.collisions(self.root)
        self.assertEqual(
            found,
            ["case-insensitive path collision: fixtures/STRASSE.stl vs fixtures/Straße.stl"],
        )

        nfc_nfd = CHECK.find_collisions(["docs/caf\u00e9.md", "docs/cafe\u0301.md"])
        self.assertEqual(len(nfc_nfd), 1)
        self.assertIn("docs/caf\u00e9.md", nfc_nfd[0])
        self.assertIn("docs/cafe\u0301.md", nfc_nfd[0])

    def test_js_ts_script_stem_case_collisions_fail(self):
        self.index_paths(
            "web/apps/ui/src/library/SourceFiles.tsx",
            "web/apps/ui/src/library/sourceFiles.ts",
        )
        found = CHECK.collisions(self.root)
        self.assertEqual(
            found,
            [
                "case-insensitive script stem collision: "
                "web/apps/ui/src/library/SourceFiles.tsx vs "
                "web/apps/ui/src/library/sourceFiles.ts"
            ],
        )

        test_stem = CHECK.find_collisions(
            [
                "web/apps/ui/src/library/SourceFiles.test.tsx",
                "web/apps/ui/src/library/sourceFiles.test.ts",
            ]
        )
        self.assertEqual(len(test_stem), 1)

        mixed_ext = CHECK.find_collisions(["web/src/Helper.mjs", "web/src/helper.ts"])
        self.assertEqual(len(mixed_ext), 1)

    def test_duplicate_identical_path_does_not_self_collide(self):
        self.assertEqual(CHECK.find_collisions(["docs/guide.md", "docs/guide.md"]), [])

    def test_main_exits_nonzero_with_stderr_on_collision(self):
        self.index_paths(
            "web/apps/ui/src/library/SourceFiles.tsx",
            "web/apps/ui/src/library/sourceFiles.ts",
            "docs/Guide.md",
            "docs/guide.md",
        )
        out = io.StringIO()
        err = io.StringIO()
        with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
            code = CHECK.main(self.root)
        self.assertEqual(code, 1)
        self.assertEqual(out.getvalue(), "")
        stderr = err.getvalue()
        self.assertIn("docs/Guide.md", stderr)
        self.assertIn("docs/guide.md", stderr)
        self.assertIn("SourceFiles.tsx", stderr)
        self.assertIn("sourceFiles.ts", stderr)

    def test_repository_has_no_case_collisions_and_source_files_is_renamed(self):
        tracked = set(CHECK.tracked_paths(ROOT))
        self.assertIn("web/apps/ui/src/library/sourceFilesModel.ts", tracked)
        self.assertIn("web/apps/ui/src/library/SourceFiles.tsx", tracked)
        self.assertNotIn("web/apps/ui/src/library/sourceFiles.ts", tracked)

        result = subprocess.run(
            [sys.executable, "-B", str(SCRIPT)],
            cwd=ROOT,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("have no case-insensitive collisions", result.stdout)


if __name__ == "__main__":
    unittest.main()
