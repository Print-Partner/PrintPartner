import hashlib
import json
import os
import pathlib
import subprocess
import sys
import tempfile
import unittest

from stage_dependencies import stage_locked_dependencies

SCRIPT = pathlib.Path(__file__).with_name("stage-desktop.py")
MANIFEST = pathlib.Path(__file__).with_name("build-desktop-manifest.py")
COMMIT = "a" * 40
REJECTED = (
    "supply the native pinned Node 24.21.0 ABI 137 runtime "
    "(Linux ELF, macOS Mach-O or Windows node.exe), not a dispatcher script:"
)
FLEET_DISPATCHER = pathlib.Path("/opt/agent-fleet/bin/node")


def run_stage(node, output, web, env=None):
    return subprocess.run(
        [sys.executable, str(SCRIPT), "--web", str(web), "--node", str(node),
         "--output", str(output), "--commit", COMMIT],
        capture_output=True,
        text=True,
        env=env,
    )


class StageNodeTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.temporary.name)
        self.web = self.root / "web"
        self.web.mkdir()
        self.output = self.root / "stage"
        self.marker = self.root / "invoked"
        self.env = os.environ.copy()
        self.env["PP_STAGE_INVOKED"] = str(self.marker)

    def tearDown(self):
        self.temporary.cleanup()

    def write_dispatcher(self, path):
        path.write_text('#!/bin/sh\n: > "$PP_STAGE_INVOKED"\nexit 0\n')
        path.chmod(0o755)

    def assert_refused(self, result):
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertIn(REJECTED, result.stderr)
        self.assertNotIn("Traceback", result.stderr)
        self.assertFalse(self.marker.exists(), result.stderr)
        self.assertFalse(self.output.exists(), result.stderr)

    def test_shebang_dispatcher_is_refused_before_it_runs(self):
        node = self.root / "node"
        self.write_dispatcher(node)
        self.assert_refused(run_stage(node, self.output, self.web, self.env))

    def test_symlink_to_dispatcher_is_refused_before_it_runs(self):
        node = self.root / "node"
        self.write_dispatcher(node)
        link = self.root / "node-link"
        link.symlink_to(node)
        self.assert_refused(run_stage(link, self.output, self.web, self.env))

    def test_plain_text_node_is_refused_without_a_stage(self):
        node = self.root / "node"
        node.write_text("echo not a binary\n")
        node.chmod(0o755)
        self.assert_refused(run_stage(node, self.output, self.web, self.env))

    def test_empty_node_is_refused_without_a_stage(self):
        node = self.root / "node"
        node.write_bytes(b"")
        node.chmod(0o755)
        self.assert_refused(run_stage(node, self.output, self.web, self.env))

    def test_mach_o_header_is_not_rejected_as_a_dispatcher(self):
        node = self.root / "node"
        node.write_bytes(b"\xcf\xfa\xed\xfe" + b"\x00" * 32)
        node.chmod(0o755)
        result = run_stage(node, self.output, self.web)
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("dispatcher script", result.stderr)
        self.assertFalse(self.output.exists(), result.stderr)

    def test_elf_header_is_not_rejected_as_a_dispatcher(self):
        node = self.root / "node"
        node.write_bytes(b"\x7fELF" + b"\x00" * 32)
        node.chmod(0o755)
        result = run_stage(node, self.output, self.web)
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("dispatcher script", result.stderr)
        self.assertFalse(self.output.exists(), result.stderr)

    @unittest.skipIf(sys.platform == "win32", "a Windows host accepts node.exe")
    def test_windows_node_exe_is_refused_off_windows(self):
        # GRE-1680: the PE header is accepted only on a Windows host.
        node = self.root / "node.exe"
        node.write_bytes(b"MZ" + b"\x00" * 62)
        node.chmod(0o755)
        self.assert_refused(run_stage(node, self.output, self.web, self.env))

    @unittest.skipUnless(sys.platform == "win32", "needs a Windows host")
    def test_windows_node_exe_is_not_rejected_as_a_dispatcher_on_windows(self):
        node = self.root / "node.exe"
        node.write_bytes(b"MZ" + b"\x00" * 62)
        result = run_stage(node, self.output, self.web)
        self.assertNotEqual(result.returncode, 0)
        self.assertNotIn("dispatcher script", result.stderr)
        self.assertFalse(self.output.exists(), result.stderr)

    @unittest.skipUnless(FLEET_DISPATCHER.is_file(), "fleet dispatcher absent")
    def test_fleet_dispatcher_is_refused_before_stage_mutation(self):
        result = run_stage(FLEET_DISPATCHER, self.output, self.web, self.env)
        self.assert_refused(result)
        self.assertIn(str(FLEET_DISPATCHER), result.stderr)


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)


def dangling_links(root):
    return [os.path.join(directory, name)
            for directory, dirs, files in os.walk(root)
            for name in dirs + files
            if os.path.islink(os.path.join(directory, name))
            and not os.path.exists(os.path.join(directory, name))]


class StageWorkspaceLinkTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.temporary.name)
        self.source = self.root / "source"
        self.stage = self.root / "stage"
        self.web = self.stage / "web"
        self.lock = {"packages": {
            "": {"version": "3.3.0"},
            "node_modules/@print-partner/contracts": {"resolved": "packages/contracts", "link": True},
            "node_modules/@print-partner/ui": {"resolved": "apps/ui", "link": True},
            "node_modules/left-pad": {"version": "1.3.0"},
        }}
        write(self.source / "packages/contracts/package.json", "{}")
        write(self.source / "apps/ui/package.json", "{}")
        write(self.source / "node_modules/left-pad/index.js", "module.exports = 1\n")
        links = self.source / "node_modules/@print-partner"
        links.mkdir(parents=True)
        (links / "contracts").symlink_to("../../packages/contracts")
        (links / "ui").symlink_to("../../apps/ui")
        self.stage_artifacts()

    def tearDown(self):
        self.temporary.cleanup()

    def stage_artifacts(self):
        version = json.dumps({"version": "3.3.0"})
        write(self.web / "package.json",
              json.dumps({"version": "3.3.0", "workspaces": ["apps/*", "packages/*"]}))
        for name in ["apps/server/package.json",
                     "packages/contracts/package.json", "packages/domain/package.json"]:
            write(self.web / name, version)
        write(self.web / "package-lock.json", json.dumps(self.lock))
        write(self.web / "apps/web/dist/index.html", "<!doctype html>")
        write(self.web / "apps/web/dist/desktop-build.json",
              json.dumps({"mode": "desktop", "version": "3.3.0", "service_worker": False}))
        write(self.web / "apps/server/dist/current/desktop-resolution.js", "")
        write(self.web / "packages/contracts/dist/current/index.js", "")
        write(self.web / "packages/domain/dist/current/index.js", "")
        self.node = self.stage / "bin/node"
        write(self.node, "#!/bin/sh\necho v24.21.0\n")
        self.node.chmod(0o755)

    def build_manifest(self):
        return subprocess.run(
            [sys.executable, str(MANIFEST), "--web", str(self.web), "--node", str(self.node),
             "--package-root", str(self.stage), "--output", str(self.root / "manifest.json"),
             "--commit", COMMIT],
            capture_output=True, text=True)

    def test_unstaged_workspace_link_is_skipped_and_manifest_builds(self):
        skipped = stage_locked_dependencies(self.source, self.web, self.lock)
        self.assertEqual(skipped, ["node_modules/@print-partner/ui"])
        self.assertFalse(os.path.lexists(self.web / "node_modules/@print-partner/ui"))
        self.assertTrue((self.web / "node_modules/@print-partner/contracts/package.json").is_file())
        self.assertTrue((self.web / "node_modules/left-pad/index.js").is_file())
        self.assertEqual(dangling_links(self.stage), [])
        result = self.build_manifest()
        self.assertEqual(result.returncode, 0, result.stderr)
        links = json.loads((self.root / "manifest.json").read_text())["dependencies"]["links"]
        self.assertEqual(links, {"web/node_modules/@print-partner/contracts": "../../packages/contracts"})

    def test_source_manifest_builds_replacement_with_its_client_installed(self):
        stage_locked_dependencies(self.source, self.web, self.lock)
        write(self.web / "apps/ui/package.json", "{}")
        npm = self.node.with_name("npm")
        write(npm, '#!/bin/sh\nmkdir -p "$2/apps/ui/dist"\nprintf built > "$2/apps/ui/dist/index.html"\n')
        npm.chmod(0o755)
        # The partial workspace install leaves the replacement unbuilt.
        result = self.build_manifest()
        self.assertEqual(result.returncode, 0, result.stderr)
        measured = json.loads((self.root / "manifest.json").read_text())
        self.assertEqual(measured["replacement_frontend"], {})
        write(self.web / "node_modules/@print-partner/rust-client/package.json", "{}")
        result = self.build_manifest()
        self.assertEqual(result.returncode, 0, result.stderr)
        measured = json.loads((self.root / "manifest.json").read_text())
        self.assertEqual(measured["replacement_frontend"],
                         {"index.html": hashlib.sha256(b"built").hexdigest()})

    def test_replacement_ui_staged_after_dependencies_ships_without_its_alias(self):
        # stage-desktop.py copies apps/ui/dist only after the dependencies, so
        # the apps/ui link is skipped as for a stage without the replacement UI.
        script = SCRIPT.read_text()
        self.assertLess(script.index("stage_locked_dependencies(source, web"),
                        script.index("shutil.copytree(source / REPLACEMENT_UI"))
        skipped = stage_locked_dependencies(self.source, self.web, self.lock)
        write(self.web / "apps/ui/dist/index.html", "<!doctype html>")
        self.assertEqual(skipped, ["node_modules/@print-partner/ui"])
        result = self.build_manifest()
        self.assertEqual(result.returncode, 0, result.stderr)
        measured = json.loads((self.root / "manifest.json").read_text())
        self.assertEqual(measured["replacement_frontend"],
                         {"index.html": hashlib.sha256(b"<!doctype html>").hexdigest()})
        self.assertEqual(measured["dependencies"]["links"],
                         {"web/node_modules/@print-partner/contracts": "../../packages/contracts"})
        self.assertEqual(measured["dependencies"]["unshipped_links"], [])
        self.assertFalse([path for path in measured["dependencies"]["files"]
                          if path.startswith("web/apps/ui/")])

    def test_dangling_workspace_link_fails_the_manifest(self):
        stage_locked_dependencies(self.source, self.web, self.lock)
        (self.web / "node_modules/@print-partner/ui").symlink_to("../../apps/ui")
        result = self.build_manifest()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("FileNotFoundError", result.stderr)

    def test_link_at_a_resolver_root_fails_the_manifest(self):
        # A link at node_modules itself would choose which measured directory
        # Node resolves from without a link record; pp-compat refuses it too.
        stage_locked_dependencies(self.source, self.web, self.lock)
        (self.web / "node_modules").rename(self.web / "vendor")
        (self.web / "node_modules").symlink_to("vendor")
        result = self.build_manifest()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Dependency root is a link", result.stderr)

    def test_dangling_link_at_a_resolver_root_fails_the_manifest(self):
        # The package root's node_modules is a resolver root too. A dangling
        # link there is refused, not skipped as a missing root.
        stage_locked_dependencies(self.source, self.web, self.lock)
        (self.stage / "node_modules").symlink_to("missing-vendor")
        result = self.build_manifest()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Dependency root is a link", result.stderr)

    def test_source_manifest_records_but_does_not_follow_unshipped_workspace_links(self):
        # A source checkout: the build-desktop-manifest step measures web/ in place,
        # with every workspace link npm created, and Vitest keeps a cache in apps/ui.
        write(self.web / "package.json", json.dumps(
            {"version": "3.3.0", "workspaces": ["apps/*", "packages/*", "tools/*"]}))
        write(self.web / "node_modules/left-pad/index.js", "module.exports = 1\n")
        write(self.web / "apps/ui/package.json", "{}")
        write(self.web / "tools/cli/package.json", "{}")
        write(self.web / "apps/ui/node_modules/react-router/index.js", "")
        links = self.web / "node_modules/@print-partner"
        links.mkdir(parents=True)
        (links / "contracts").symlink_to("../../packages/contracts")
        (links / "ui").symlink_to("../../apps/ui")
        (links / "cli").symlink_to("../../tools/cli")
        result = self.build_manifest()
        self.assertEqual(result.returncode, 0, result.stderr)
        before = json.loads((self.root / "manifest.json").read_text())["dependencies"]
        self.assertEqual(before["unshipped_links"], ["web/node_modules/@print-partner/cli",
                                                     "web/node_modules/@print-partner/ui"])
        self.assertFalse([path for path in before["files"] if path.startswith("web/tools/")])
        self.assertEqual(before["links"]["web/node_modules/@print-partner/ui"], "../../apps/ui")
        self.assertIn("web/packages/contracts/package.json", before["files"])
        self.assertFalse([path for path in before["files"] if path.startswith("web/apps/ui/")])
        self.assertNotIn("web/apps/ui/node_modules", before["roots"])

        write(self.web / "apps/ui/node_modules/.vite/vitest/results.json", "{}")
        write(self.web / "apps/ui/dist/index.html", "<!doctype html>")
        result = self.build_manifest()
        self.assertEqual(result.returncode, 0, result.stderr)
        measured = json.loads((self.root / "manifest.json").read_text())
        self.assertIn("index.html", measured["replacement_frontend"])
        self.assertIn("desktop-build.json", measured["frontend"])
        after = measured["dependencies"]
        self.assertEqual(after, before)

    def test_community_manifests_stage_from_canonical_manifests_only(self):
        stage_locked_dependencies(self.source, self.web, self.lock)
        # Stale Node server copy must not be measured in community_manifests.
        write(self.web / "apps/server/dist/current/data/manifests/stale.yaml", "entries: []\n")
        index_text = (
            "# Comment\n"
            "entries:\n"
            "  - slug: example-kit\n"
            "    target_repo: Example-Printer\n"
            "    title: \"Example: Kit\"\n"
            "    manifest_file: 'example-kit/manifest.yaml'\n"
            "    status: approved\n"
        )
        manifest_text = "format: print-partner-manifest\nversion: 1\n"
        write(self.stage / "manifests/registry/index.yaml", index_text)
        write(self.stage / "manifests/community/example-kit/manifest.yaml", manifest_text)
        write(self.web / "dist/manifests/removed-old.yaml", "stale\n")

        result = self.build_manifest()
        self.assertEqual(result.returncode, 0, result.stderr)
        measured = json.loads((self.root / "manifest.json").read_text())
        self.assertEqual(measured["community_manifests"], {
            "registry-index.yaml": hashlib.sha256(index_text.encode()).hexdigest(),
            "example-kit.yaml": hashlib.sha256(manifest_text.encode()).hexdigest(),
        })
        self.assertFalse((self.web / "dist/manifests/removed-old.yaml").exists())
        self.assertFalse((self.web / "dist/manifests/stale.yaml").exists())

        # Empty shipped registry cleans up previously staged slug files.
        write(self.stage / "manifests/registry/index.yaml", "entries: []\n")
        result = self.build_manifest()
        self.assertEqual(result.returncode, 0, result.stderr)
        measured = json.loads((self.root / "manifest.json").read_text())
        self.assertEqual(measured["community_manifests"], {
            "registry-index.yaml": hashlib.sha256(b"entries: []\n").hexdigest(),
        })
        self.assertFalse((self.web / "dist/manifests/example-kit.yaml").exists())

    def test_community_manifests_reject_invalid_slugs_escapes_and_symlinks(self):
        stage_locked_dependencies(self.source, self.web, self.lock)
        write(self.stage / "manifests/community/example/manifest.yaml", "version: 1\n")
        write(self.root / "outside.yaml", "secret\n")

        for bad_index in (
            "entries:\n  - slug: registry-index\n    manifest_file: example/manifest.yaml\n",
            "entries:\n  - slug: kit-catalog\n    manifest_file: example/manifest.yaml\n",
            "entries:\n  - slug: example\n    manifest_file: ../../outside.yaml\n",
        ):
            write(self.stage / "manifests/registry/index.yaml", bad_index)
            result = self.build_manifest()
            self.assertNotEqual(result.returncode, 0, bad_index)

        write(self.stage / "manifests/registry/index.yaml",
              "entries:\n  - slug: linked\n    manifest_file: linked/manifest.yaml\n")
        linked_dir = self.stage / "manifests/community/linked"
        linked_dir.mkdir(parents=True)
        (linked_dir / "manifest.yaml").symlink_to(self.root / "outside.yaml")
        result = self.build_manifest()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("link", result.stderr)


if __name__ == "__main__":
    unittest.main()
