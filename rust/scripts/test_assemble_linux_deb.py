import importlib.util
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

spec = importlib.util.spec_from_file_location(
    "assemble_linux_deb", Path(__file__).with_name("assemble-linux-deb.py"))
assembler = importlib.util.module_from_spec(spec)
spec.loader.exec_module(assembler)

FILES = ("web/apps/web/dist/index.html", "web/package.json", "release.json")


def write(path, text, mode=0o644):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(text)
    path.chmod(mode)


class AssembleLinuxDebTest(unittest.TestCase):
    def setUp(self):
        self.root = Path(tempfile.mkdtemp())
        self.stage = self.root / "stage"
        write(self.stage / "web/apps/web/dist/index.html", "<!doctype html>")
        write(self.stage / "web/package.json", "{}")
        write(self.stage / "release.json", "{}")
        self.write_config({str(self.stage / name): "desktop-runtime/" + name
                           for name in ("web", "release.json")})

    def write_config(self, resources):
        config = {"bundle": {"active": True, "resources": resources}}
        (self.stage / "bundle-config.json").write_text(json.dumps(config))

    def deb(self, edit=None):
        """Build a .deb the way tauri does from the stage's runtime."""
        package = self.root / "package"
        runtime = package / "usr/lib/Print Partner/desktop-runtime"
        write(package / "DEBIAN/control", "Package: print-partner\nVersion: 1\n"
              "Architecture: all\nMaintainer: test\nDescription: test\n")
        write(package / "usr/bin/pp-desktop", "app", 0o755)
        for relative in FILES:
            source = self.stage / relative
            write(runtime / relative, source.read_text(), source.stat().st_mode & 0o777)
        if edit:
            edit(runtime)
        deb = self.root / "print-partner.deb"
        subprocess.run(["dpkg-deb", "--root-owner-group", "--build", str(package), str(deb)],
                       check=True, stdout=subprocess.DEVNULL)
        return deb

    def test_matching_package_passes_unchanged(self):
        deb = self.deb()
        before = deb.read_bytes()
        result = assembler.assemble(self.stage, deb)
        self.assertEqual(deb.read_bytes(), before)
        self.assertGreater(result["runtime_entries"], len(FILES))

    def test_changed_file_is_refused(self):
        deb = self.deb(lambda runtime: (runtime / "release.json").write_text("[]"))
        with self.assertRaises(SystemExit):
            assembler.assemble(self.stage, deb)

    def test_extra_file_is_refused(self):
        deb = self.deb(lambda runtime: (runtime / "web/extra.js").write_text("x"))
        with self.assertRaises(SystemExit):
            assembler.assemble(self.stage, deb)

    def test_missing_file_is_refused(self):
        deb = self.deb(lambda runtime: os.remove(runtime / "web/package.json"))
        with self.assertRaises(SystemExit):
            assembler.assemble(self.stage, deb)

    def test_stage_link_is_refused(self):
        # tauri drops links, so a stage that holds one cannot match its .deb.
        (self.stage / "web/node_modules").mkdir()
        (self.stage / "web/node_modules/server").symlink_to("../apps")
        with self.assertRaises(SystemExit) as refused:
            assembler.assemble(self.stage, self.deb())
        self.assertIn("web/node_modules/server", str(refused.exception))

    def test_group_writable_stage_matches_the_bundler_modes(self):
        deb = self.deb()
        (self.stage / "web/apps").chmod(0o775)
        for path in (self.stage / "web").rglob("*"):
            if path.is_file():
                path.chmod(path.stat().st_mode | 0o020)
        assembler.assemble(self.stage, deb)

    def test_stage_reached_through_a_symlink_is_accepted(self):
        alias = self.root / "alias"
        alias.symlink_to(self.stage)
        self.write_config({str(alias / name): "desktop-runtime/" + name
                           for name in ("web", "release.json")})
        assembler.assemble(self.stage, self.deb())

    def test_changed_directory_mode_is_refused(self):
        deb = self.deb(lambda runtime: (runtime / "web/apps").chmod(0o700))
        with self.assertRaises(SystemExit):
            assembler.assemble(self.stage, deb)

    def test_resource_mapping_outside_the_runtime_is_refused(self):
        self.write_config({str(self.stage / "web"): "elsewhere/web"})
        with self.assertRaises(SystemExit):
            assembler.assemble(self.stage, self.deb())

    def test_gained_executable_bit_is_refused(self):
        deb = self.deb(lambda runtime: (runtime / "web/package.json").chmod(0o755))
        with self.assertRaises(SystemExit):
            assembler.assemble(self.stage, deb)


if __name__ == "__main__":
    unittest.main()
