import hashlib
import json
import os
import pathlib
import shutil
import subprocess
import sys
import tempfile
import unittest

SCRIPT = pathlib.Path(__file__).with_name("stage-desktop.py")
MANIFEST = pathlib.Path(__file__).with_name("build-desktop-manifest.py")
COMMIT = "a" * 40


def write(path, text):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)


def files_and_links(root):
    return sorted(path.relative_to(root).as_posix() for path in root.rglob("*")
                  if path.is_file() or path.is_symlink())


def write_web(web):
    write(web / "package.json", json.dumps({"version": "3.3.0", "workspaces": ["apps/*", "packages/*"]}))
    write(web / "apps/ui/dist/index.html", "<!doctype html>")


class StageTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.temporary.name)
        self.source = self.root / "source"
        write_web(self.source)
        # A source checkout also holds the Node server, packages and node_modules.
        write(self.source / "apps/server/dist/current/desktop.js", "")
        write(self.source / "packages/contracts/dist/current/index.js", "")
        write(self.source / "node_modules/left-pad/index.js", "")
        self.output = self.root / "stage"

    def tearDown(self):
        self.temporary.cleanup()

    def stage(self, *extra):
        return subprocess.run([sys.executable, str(SCRIPT), "--web", str(self.source),
                               "--output", str(self.output), "--commit", COMMIT, *extra],
                              capture_output=True, text=True)

    @unittest.skipIf(sys.platform == "darwin", "macOS stages under Resources/desktop-runtime")
    def test_stage_ships_only_static_files_and_identity(self):
        # The old UI's build is not shipped even when a checkout still has it.
        write(self.source / "apps/web/dist/index.html", "<!doctype html>")
        result = self.stage()
        self.assertEqual(result.returncode, 0, result.stderr)
        listed = files_and_links(self.output / "web")
        self.assertIn("apps/ui/dist/index.html", listed)
        self.assertNotIn("apps/web/dist/index.html", listed)
        self.assertIn("package.json", listed)
        self.assertFalse([path for path in listed if path.startswith(("apps/server/", "packages/", "node_modules/"))])
        self.assertFalse((self.output / "bin").exists())
        release = json.loads((self.output / "release.json").read_text())
        self.assertEqual(set(release), {"runtime_version", "commit", "web", "os", "arch"})
        self.assertEqual(release["runtime_version"], "3.3.0-web")
        manifest = json.loads((self.output / "bundle-manifest.json").read_text())
        self.assertEqual(set(manifest), {"schema", "runtime_version", "commit", "web_path",
                                         "replacement_frontend", "community_manifests"})
        self.assertEqual(manifest["web_path"], "web")
        self.assertIn("index.html", manifest["replacement_frontend"])
        resources = json.loads((self.output / "bundle-config.json").read_text())["bundle"]["resources"]
        self.assertEqual(sorted(resources.values()), ["desktop-runtime/release.json", "desktop-runtime/web"])

    def test_stage_refuses_a_missing_replacement_ui(self):
        (self.source / "apps/ui/dist/index.html").unlink()
        result = self.stage()
        self.assertEqual(result.returncode, 2)
        self.assertIn("Build the replacement UI first", result.stderr)
        self.assertFalse(self.output.exists())

    def test_node_option_is_refused(self):
        result = self.stage("--node", "/usr/bin/node")
        self.assertEqual(result.returncode, 2)
        self.assertIn("unrecognized arguments: --node", result.stderr)
        self.assertFalse(self.output.exists())


class CargoManifestTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = pathlib.Path(temporary.name).resolve()
        self.env = dict(os.environ, CARGO_HOME=str(self.root / "cargo-home"),
                        CARGO_TARGET_DIR=str(self.root / "target"))
        self.env.pop("PP_DESKTOP_RELEASE_MANIFEST", None)

    def checkout(self, name):
        # Exercise the real build script without compiling the application twice.
        root = self.root / name
        write(root / "rust/Cargo.toml", '[workspace]\nmembers = ["crates/pp-core"]\nresolver = "3"\n')
        crate = root / "rust/crates/pp-core"
        write(crate / "Cargo.toml", '[package]\nname = "pp-core"\nversion = "0.1.0"\nedition = "2024"\n')
        write(crate / "src/lib.rs", "")
        shutil.copyfile(SCRIPT.parents[1] / "crates/pp-core/build.rs", crate / "build.rs")
        write_web(root / "web")
        manifest = root / "rust/bundle-manifest.json"
        subprocess.run([sys.executable, str(MANIFEST), "--web", root / "web",
                        "--output", manifest, "--commit", name * 40],
                       check=True, stdout=subprocess.DEVNULL)
        return root

    def check(self, checkout, expected, *, cwd=None):
        run = subprocess.run(
            ["cargo", "check", "--offline", "--manifest-path", checkout / "rust/Cargo.toml",
             "-p", "pp-core", "--message-format=json"],
            cwd=cwd or checkout, env=self.env, capture_output=True, text=True)
        if expected is None:
            self.assertNotEqual(run.returncode, 0)
            self.assertIn("Generate the measured desktop manifest before building Rust", run.stderr)
            return
        self.assertEqual(run.returncode, 0, run.stderr)
        messages = map(json.loads, run.stdout.splitlines())
        [out] = [pathlib.Path(m["out_dir"]) for m in messages
                 if m["reason"] == "build-script-executed"]
        self.assertEqual((out / "bundle-manifest.json").read_bytes(), expected.read_bytes())
        watches = (out.parent / "output").read_text().splitlines()
        crate = checkout / "rust/crates/pp-core"
        paths = [(crate / line.split("=", 1)[1]).resolve() for line in watches
                 if line.startswith("cargo:rerun-if-changed=")]
        self.assertEqual(paths, [expected])
        return out

    def test_shared_target_switches_back_to_an_older_manifest(self):
        first = self.checkout("a")
        second = self.checkout("b")
        older = first / "rust/bundle-manifest.json"
        os.utime(older, (1_000_000_000, 1_000_000_000))
        out = self.check(first, older)
        self.assertEqual(self.check(second, second / "rust/bundle-manifest.json"), out)
        self.assertEqual(self.check(first, older, cwd=self.root), out)

    def test_shared_target_honors_manifest_overrides_and_in_place_updates(self):
        first = self.checkout("a")
        second = self.checkout("b")
        staged = first / "rust/staged.json"
        override = second / "rust/staged.json"
        shutil.copyfile(second / "rust/bundle-manifest.json", staged)
        shutil.copyfile(first / "rust/bundle-manifest.json", override)
        self.env["PP_DESKTOP_RELEASE_MANIFEST"] = "../../staged.json"
        self.check(first, staged)
        self.check(second, override)
        self.env["PP_DESKTOP_RELEASE_MANIFEST"] = str(override)
        self.check(first, override)
        shutil.copyfile(staged, override)
        self.check(first, override)
        override.unlink()
        self.check(first, None)


class ManifestTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.temporary.name)
        self.stage = self.root / "stage"
        self.web = self.stage / "web"
        write_web(self.web)

    def tearDown(self):
        self.temporary.cleanup()

    def build_manifest(self, env=None):
        return subprocess.run(
            [sys.executable, str(MANIFEST), "--web", str(self.web),
             "--package-root", str(self.stage), "--output", str(self.root / "manifest.json"),
             "--commit", COMMIT],
            capture_output=True, text=True, env=env)

    def test_node_option_is_refused(self):
        result = subprocess.run(
            [sys.executable, str(MANIFEST), "--web", str(self.web), "--node", "/usr/bin/node",
             "--output", str(self.root / "manifest.json"), "--commit", COMMIT],
            capture_output=True, text=True)
        self.assertEqual(result.returncode, 2)
        self.assertIn("unrecognized arguments: --node", result.stderr)

    def test_manifest_measures_only_what_the_rust_runtime_reads(self):
        write(self.web / "apps/server/dist/current/desktop.js", "")
        write(self.web / "node_modules/left-pad/index.js", "")
        result = self.build_manifest()
        self.assertEqual(result.returncode, 0, result.stderr)
        measured = json.loads((self.root / "manifest.json").read_text())
        self.assertEqual(set(measured), {"schema", "runtime_version", "commit", "web_path",
                                         "replacement_frontend", "community_manifests"})
        self.assertEqual(measured["replacement_frontend"],
                         {"index.html": hashlib.sha256(b"<!doctype html>").hexdigest()})

    def test_manifest_refuses_a_missing_replacement_ui(self):
        (self.web / "apps/ui/dist/index.html").unlink()
        result = self.build_manifest()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("The replacement UI is not built", result.stderr)

    @unittest.skipIf(sys.platform == "win32", "the npm stub is a shell script")
    def test_source_manifest_builds_replacement_with_its_client_installed(self):
        write(self.web / "apps/ui/package.json", "{}")
        tools = self.root / "tools"
        npm = tools / "npm"
        write(npm, '#!/bin/sh\nmkdir -p "$2/apps/ui/dist"\nprintf built > "$2/apps/ui/dist/index.html"\n')
        npm.chmod(0o755)
        env = {**os.environ, "PATH": str(tools) + os.pathsep + os.environ.get("PATH", "")}
        # The partial workspace install measures the replacement it was given.
        result = self.build_manifest(env)
        self.assertEqual(result.returncode, 0, result.stderr)
        measured = json.loads((self.root / "manifest.json").read_text())
        self.assertEqual(measured["replacement_frontend"],
                         {"index.html": hashlib.sha256(b"<!doctype html>").hexdigest()})
        write(self.web / "node_modules/@print-partner/rust-client/package.json", "{}")
        result = self.build_manifest(env)
        self.assertEqual(result.returncode, 0, result.stderr)
        measured = json.loads((self.root / "manifest.json").read_text())
        self.assertEqual(measured["replacement_frontend"],
                         {"index.html": hashlib.sha256(b"built").hexdigest()})

    def test_community_manifests_stage_from_canonical_manifests_only(self):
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
