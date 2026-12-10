"""Unit tests for the packaged-smoke helpers. They need no display and no app."""

import contextlib
import io
import json
import pathlib
import sqlite3
import tempfile
import unittest

import install_deb
import legacy_fixture
import macos_ui
import smoke


def corpus(path):
    """A tiny schema 34 database with the tables legacy_fixture.py touches."""
    connection = sqlite3.connect(path)
    statements = [
        "CREATE TABLE app_settings(tenant_id TEXT, key TEXT, value TEXT)",
        "INSERT INTO app_settings VALUES('default','schema_version','34')",
        "CREATE TABLE board_posts(id INTEGER)",
        "CREATE TABLE board_comments(id INTEGER)",
        "CREATE TABLE projects(id INTEGER, legacy_manifest_cutover INTEGER)",
        "CREATE TABLE build_profiles(id INTEGER, name TEXT)",
        "INSERT INTO build_profiles VALUES(1,'Kit')",
    ]
    for table in legacy_fixture.PRESERVED_TABLES:
        if table != "build_profiles":
            statements.append(f'CREATE TABLE "{table}"(id INTEGER, value TEXT)')
            statements.append(f"INSERT INTO \"{table}\" VALUES(1,'{table}')")
    connection.executescript(";".join(statements))
    connection.commit()
    connection.close()


def migrate(database):
    connection = sqlite3.connect(database)
    connection.executescript(
        "CREATE TABLE board_posts(id INTEGER); CREATE TABLE board_comments(id INTEGER);"
        "UPDATE app_settings SET value='34' WHERE key='schema_version';"
    )
    connection.commit()
    connection.close()


class LegacyFixtureTest(unittest.TestCase):
    def setUp(self):
        self.root = pathlib.Path(tempfile.mkdtemp())
        corpus(self.root / "corpus.db")
        self.meta = legacy_fixture.derive(self.root / "corpus.db", self.root / "out")
        self.database = self.root / "out" / "print-partner.db"

    def test_derives_schema_31_without_board_tables(self):
        connection = sqlite3.connect(self.database)
        self.assertEqual(legacy_fixture.schema_version(connection), 31)
        tables = legacy_fixture.table_names(connection)
        self.assertNotIn("board_posts", tables)
        columns = [row[1] for row in connection.execute("PRAGMA table_info(projects)")]
        self.assertNotIn("legacy_manifest_cutover", columns)
        connection.close()
        self.assertEqual(self.meta["builds"], ["Kit"])
        written = json.loads((self.root / "out" / "fixture.json").read_text())
        self.assertEqual(written["preservedDigest"], self.meta["preservedDigest"])

    def test_refuses_a_corpus_that_is_not_schema_34(self):
        connection = sqlite3.connect(self.database)
        connection.execute("UPDATE app_settings SET value='31'")
        connection.commit()
        connection.close()
        with self.assertRaises(ValueError):
            legacy_fixture.derive(self.database, self.root / "again")

    def test_migrated_database_with_unchanged_rows_passes(self):
        migrate(self.database)
        result = smoke.verify_database(self.database, self.meta)
        self.assertEqual(result["schemaVersion"], 34)

    def test_unmigrated_database_fails(self):
        with self.assertRaisesRegex(smoke.SmokeFailure, "not migrated"):
            smoke.verify_database(self.database, self.meta)

    def test_changed_plate_row_fails(self):
        migrate(self.database)
        connection = sqlite3.connect(self.database)
        connection.execute("UPDATE accepted_plates SET value='moved'")
        connection.commit()
        connection.close()
        with self.assertRaisesRegex(smoke.SmokeFailure, "Plan or Plate rows changed"):
            smoke.verify_database(self.database, self.meta)

    def test_dropped_plan_table_fails(self):
        migrate(self.database)
        connection = sqlite3.connect(self.database)
        connection.execute("DROP TABLE plan_revisions")
        connection.commit()
        connection.close()
        with self.assertRaisesRegex(ValueError, "plan_revisions is missing"):
            smoke.verify_database(self.database, self.meta)


class DataDirectoryTest(unittest.TestCase):
    def setUp(self):
        self.root = pathlib.Path(tempfile.mkdtemp())
        (self.root / "fixture").mkdir()
        (self.root / "fixture" / "print-partner.db").write_bytes(b"db")

    def test_marker_matches_the_documented_format(self):
        storage = pathlib.Path(__file__).resolve().parents[2] / "docs" / "storage.md"
        documented = storage.read_text().split("### Ownership marker format")[1]
        example = documented.split("```json\n")[1].split("\n```")[0]
        self.assertEqual(smoke.RUST_OWNED_MARKER, example.encode() + b"\n")

    def test_rust_owned_directory_gets_a_private_marker(self):
        data = self.root / "data"
        smoke.prepare_data(data, self.root / "fixture", rust_owned=True)
        marker = data / ".pp-rust-owned.json"
        self.assertEqual(marker.stat().st_mode & 0o777, 0o600)
        self.assertEqual(data.stat().st_mode & 0o777, 0o700)
        self.assertEqual(
            sorted(smoke.directory_state(data)), [".", ".pp-rust-owned.json", "print-partner.db"]
        )

    def test_directory_state_sees_a_changed_database(self):
        data = self.root / "data"
        smoke.prepare_data(data, self.root / "fixture", rust_owned=False)
        before = smoke.directory_state(data)
        (data / "print-partner.db").write_bytes(b"changed")
        self.assertNotEqual(before, smoke.directory_state(data))

    def test_directory_state_sees_nested_entries_and_modes(self):
        data = self.root / "data"
        smoke.prepare_data(data, self.root / "fixture", rust_owned=False)
        (data / "logs").mkdir()
        before = smoke.directory_state(data)
        (data / "logs" / "a.log").write_text("x")
        nested = smoke.directory_state(data)
        self.assertNotEqual(before, nested)
        (data / "print-partner.db").chmod(0o600)
        self.assertNotEqual(nested, smoke.directory_state(data))


def library(home, owners=((smoke.OWNER_EMAIL, "hash"),), marker=smoke.RUST_OWNED_MARKER):
    """A data directory under home shaped like the one the app creates."""
    data = home / ".print-partner"
    data.mkdir(parents=True, exist_ok=True)
    (data / ".pp-rust-owned.json").write_bytes(marker)
    connection = sqlite3.connect(data / "print-partner.db")
    connection.execute("CREATE TABLE users(id TEXT, email TEXT, password_hash TEXT, created_at TEXT)")
    for index, (email, password_hash) in enumerate(owners):
        connection.execute(
            "INSERT INTO users VALUES(?,?,?,'2026-12-07T00:00:00.000Z')",
            (f"user-{index}", email, password_hash),
        )
    connection.commit()
    connection.close()


class LaunchEnvironmentTest(unittest.TestCase):
    """GRE-2204: the smoke launches as a double-click does, with no runtime switch."""

    class UI:
        def env(self, home):
            return {"PATH": "/usr/bin"}

    def test_launch_environment_has_no_rebuild_switch(self):
        env = smoke.app_env(self.UI(), pathlib.Path("/home/smoke"))
        self.assertEqual(env, {"PATH": "/usr/bin", "HOME": "/home/smoke"})

    def test_rebuild_flag_is_gone(self):
        with contextlib.redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
            smoke.main(["--app", "x", "--output", "y", "--fixture", "z", "--rebuild"])


class FakeOwnInstallUI:
    """Shows each screen in turn; records what was typed into which form."""

    def __init__(self, screens):
        self.screens, self.typed = list(screens), []

    def find_content(self, pids, needle):
        return {"role": "link"} if self.screens[0] == "today" and needle == smoke.TODAY else None

    def setup_form(self, pids, labels, button):
        shown = {"setup": smoke.OWNER_BUTTON, "sign-in": smoke.SIGN_IN_BUTTON}.get(self.screens[0])
        return ({name: name for name in labels}, button) if shown == button else None

    def complete_setup(self, window, form, values):
        self.typed.append((form[1], values))
        self.screens.pop(0)


class FakeLaunch:
    def __init__(self, ui):
        self.ui = ui

    def main_window(self):
        return {"title": smoke.WINDOW_TITLE, "visible": True, "width": 1280, "height": 850}

    def wait(self, description, probe, timeout=None):
        for _ in range(5):
            result = probe()
            if result:
                return result
        raise smoke.SmokeFailure(f"timed out waiting for {description}")

    def pids(self):
        return {1}

    def elapsed(self):
        return 0.0


class OwnInstallTest(unittest.TestCase):
    def setUp(self):
        self.home = pathlib.Path(tempfile.mkdtemp())
        self.restore = smoke.expect_clean_quit
        smoke.expect_clean_quit = lambda launch, receipt, screenshot: None

    def tearDown(self):
        smoke.expect_clean_quit = self.restore

    def today(self, screens, first):
        ui, receipt = FakeOwnInstallUI(screens), {}
        smoke.expect_today(FakeLaunch(ui), receipt, "secret-password", first, "today.png")
        return ui, receipt

    def test_first_launch_creates_the_owner_then_reaches_today(self):
        ui, receipt = self.today(["setup", "today"], first=True)
        self.assertEqual(
            ui.typed,
            [
                (
                    smoke.OWNER_BUTTON,
                    {
                        "Email": smoke.OWNER_EMAIL,
                        "Password": "secret-password",
                        "Password again": "secret-password",
                    },
                )
            ],
        )
        self.assertIn("ownerCreated", receipt)

    def test_today_on_a_new_directory_without_the_form_fails(self):
        with self.assertRaisesRegex(smoke.SmokeFailure, "without the first-run form"):
            self.today(["today"], first=True)

    def test_reopen_reaches_today_with_or_without_sign_in(self):
        ui, receipt = self.today(["today"], first=False)
        self.assertEqual((ui.typed, "signedIn" in receipt), ([], False))
        ui, receipt = self.today(["sign-in", "today"], first=False)
        self.assertEqual(
            ui.typed,
            [(smoke.SIGN_IN_BUTTON, {"Email": smoke.OWNER_EMAIL, "Password": "secret-password"})],
        )
        self.assertIn("signedIn", receipt)

    def test_sign_in_asked_after_the_owner_form_fails(self):
        with self.assertRaisesRegex(smoke.SmokeFailure, smoke.SIGNED_OUT_AFTER_SETUP):
            self.today(["setup", "sign-in", "today"], first=True)

    def test_a_form_filled_only_in_part_is_filled_again(self):
        ui = FakeOwnInstallUI(["setup", "setup", "today"])
        reports = iter([{"Email": {"typed": 27}, "Password": None, "submit": None}, None])
        complete = ui.complete_setup

        def partly(window, form, values):
            report = next(reports)
            if report is None:
                return complete(window, form, values)
            ui.screens.pop(0)
            return report

        ui.complete_setup = partly
        receipt = {}
        smoke.expect_today(FakeLaunch(ui), receipt, "secret-password", True, "today.png")
        self.assertEqual((receipt["formRetries"], len(ui.typed)), (1, 1))
        self.assertIn("ownerCreated", receipt)

    def test_a_form_that_never_fills_fails(self):
        ui = FakeOwnInstallUI(["setup"] * 5)
        ui.complete_setup = lambda window, form, values: {"submit": {"pressed": False}}
        with self.assertRaisesRegex(smoke.SmokeFailure, "not filled after 3 tries"):
            smoke.expect_today(FakeLaunch(ui), {}, "secret-password", True, "today.png")

    def test_first_run_form_on_reopen_fails(self):
        with self.assertRaisesRegex(smoke.SmokeFailure, "did not persist"):
            self.today(["setup", "today"], first=False)

    def test_library_identity_is_the_marker_and_the_owner(self):
        library(self.home)
        identity = smoke.library_identity(self.home)
        self.assertEqual(identity, smoke.library_identity(self.home))
        (self.home / ".print-partner" / ".pp-rust-owned.json").write_bytes(b"{}")
        self.assertNotEqual(identity["marker"], smoke.library_identity(self.home)["marker"])

    def test_library_without_a_marker_or_with_another_owner_fails(self):
        with self.assertRaisesRegex(smoke.SmokeFailure, "no Rust-owned library"):
            smoke.library_identity(self.home)
        library(self.home, owners=((smoke.OWNER_EMAIL, "hash"), ("other@example.invalid", "hash")))
        with self.assertRaisesRegex(smoke.SmokeFailure, "expected one owner account, found 2"):
            smoke.library_identity(self.home)

    def test_a_remembered_address_is_not_an_own_install(self):
        library(self.home)
        remembered = self.home / ".config" / "com.poitee.printpartner" / smoke.CONNECTED_FILE
        remembered.parent.mkdir(parents=True)
        remembered.write_text('{"version":1,"address":"http://192.168.1.20:8080"}')
        with self.assertRaisesRegex(smoke.SmokeFailure, "remembered another install"):
            smoke.library_identity(self.home)

    def test_connected_file_name_matches_the_desktop_crate(self):
        source = pathlib.Path(__file__).resolve().parents[2]
        connected = (source / "rust/crates/pp-desktop/src/connected.rs").read_text()
        self.assertIn(f'pub const FILE: &str = "{smoke.CONNECTED_FILE}";', connected)

    def test_own_install_takes_no_fixture_expectation(self):
        for flags in (["--own-install", "--rust-owned"], ["--own-install", "--expect-refusal"], []):
            with self.assertRaises(SystemExit), contextlib.redirect_stderr(io.StringIO()):
                smoke.main(["--app", "x", "--output", "y", *flags])


class MigratedReplacementUITest(unittest.TestCase):
    """expect_usable on a stage that serves the replacement UI."""

    def usable(self, screens):
        ui, receipt = FakeOwnInstallUI(screens), {"expectText": "Parity Build"}
        ui.pressed = []
        find = ui.find_content
        ui.find_content = lambda pids, needle: (
            {"role": "link"} if ui.screens[0] == needle else find(pids, needle)
        )
        ui.press = lambda pids, name: (
            ui.pressed.append(name) or ui.screens.pop(0) == "today"
        )
        restore = smoke.expect_clean_quit, smoke.verify_database
        smoke.expect_clean_quit = lambda launch, receipt, screenshot: None
        smoke.verify_database = lambda database, fixture: {}
        try:
            smoke.expect_usable(FakeLaunch(ui), receipt, {}, None)
        finally:
            smoke.expect_clean_quit, smoke.verify_database = restore
        return ui, receipt

    def test_owner_form_then_the_build_on_today(self):
        ui, receipt = self.usable(["setup", "Parity Build"])
        self.assertEqual([button for button, _ in ui.typed], [smoke.OWNER_BUTTON])
        values = ui.typed[0][1]
        self.assertEqual(values["Password"], values["Password again"])
        self.assertEqual((ui.pressed, "buildsOpened" in receipt), ([], False))

    def test_sign_in_asked_after_the_owner_form_fails(self):
        with self.assertRaisesRegex(smoke.SmokeFailure, smoke.SIGNED_OUT_AFTER_SETUP):
            self.usable(["setup", "sign-in", "Parity Build"])

    def test_build_missing_from_today_is_found_under_builds(self):
        ui, receipt = self.usable(["setup", "today", "Parity Build"])
        self.assertEqual(ui.pressed, [smoke.BUILDS])
        self.assertIn("buildsOpened", receipt)


class InstallTreeTest(unittest.TestCase):
    stage = {
        "web": ("dir", None),
        "web/a.js": ("file", "1", False),
        "web/node_modules": ("dir", None),
        "web/node_modules/@pp": ("dir", None),
        "web/node_modules/@pp/core": ("link", "../../packages/core"),
        "bin": ("dir", None),
        "bin/node": ("file", "2", True),
    }

    def packaged(self, **changes):
        return {**self.stage, **changes}

    def test_identical_tree_passes(self):
        found = install_deb.differences(self.stage, self.packaged())
        self.assertFalse(any(found.values()))

    def test_dropped_link_fails(self):
        tree = self.packaged()
        del tree["web/node_modules/@pp/core"]
        self.assertEqual(
            install_deb.differences(self.stage, tree)["missing"], ["web/node_modules/@pp/core"]
        )

    def test_retargeted_link_fails(self):
        tree = self.packaged(**{"web/node_modules/@pp/core": ("link", "../elsewhere")})
        self.assertEqual(
            install_deb.differences(self.stage, tree)["changed"], ["web/node_modules/@pp/core"]
        )

    def test_changed_file_and_lost_executable_bit_fail(self):
        tree = self.packaged(**{"web/a.js": ("file", "x", False), "bin/node": ("file", "2", False)})
        self.assertEqual(
            install_deb.differences(self.stage, tree)["changed"], ["bin/node", "web/a.js"]
        )

    def test_extra_file_fails(self):
        tree = self.packaged(**{"web/b.js": ("file", "3", False)})
        self.assertEqual(install_deb.differences(self.stage, tree)["extra"], ["web/b.js"])


class MacTreeTest(unittest.TestCase):
    """The macOS UI's tree logic on a dump shaped like ax_probe.swift output."""

    dump = {
        "apps": [
            {
                "pid": 7,
                "windows": [
                    {
                        "r": "AXWindow",
                        "t": "Print Partner",
                        "w": 1280,
                        "h": 850,
                        "x": 0,
                        "y": 25,
                        "c": [
                            {
                                "r": "AXGroup",
                                "c": [
                                    {
                                        "r": "AXWebArea",
                                        "x": 0,
                                        "y": 60,
                                        "w": 1280,
                                        "h": 815,
                                        "c": [
                                            {"r": "AXTextField", "l": "Email"},
                                            {
                                                "r": "AXTextField",
                                                "s": "AXSecureTextField",
                                                "t": "Password",
                                            },
                                            {
                                                "r": "AXTextField",
                                                "s": "AXSecureTextField",
                                                "d": "Password again",
                                            },
                                            {
                                                "r": "AXButton",
                                                "c": [
                                                    {
                                                        "r": "AXStaticText",
                                                        "v": "Create account",
                                                    }
                                                ],
                                            },
                                            {
                                                "r": "AXCell",
                                                "c": [
                                                    {
                                                        "r": "AXLink",
                                                        "c": [
                                                            {
                                                                "r": "AXStaticText",
                                                                "v": "Parity Build",
                                                            }
                                                        ],
                                                    }
                                                ],
                                            },
                                        ],
                                    }
                                ],
                            }
                        ],
                    }
                ],
            }
        ]
    }

    onscreen = True

    def setUp(self):
        self.restore = macos_ui.notification_center
        macos_ui.notification_center = set

    def tearDown(self):
        macos_ui.notification_center = self.restore

    def ui(self, calls):
        ui = macos_ui.MacUI()

        def call(*args):
            calls.append(args)
            if args[0] == "dump":
                return self.dump
            if args[0] == "cgwindows":
                return [
                    {
                        "id": 41,
                        "pid": 7,
                        "layer": 0,
                        "onscreen": self.onscreen,
                        "x": 0,
                        "y": 25,
                        "w": 1280,
                        "h": 850,
                    }
                ]
            return {"pressed": True}

        ui.call = call
        return ui

    def test_walk_paths_follow_window_and_child_indices(self):
        paths = {path: node.get("r") for _, path, node, _ in macos_ui.walk(self.dump)}
        self.assertEqual(paths["0"], "AXWindow")
        self.assertEqual(paths["0.0.0.4.0"], "AXLink")

    def test_finds_the_build_as_page_content(self):
        found = self.ui([]).find_content({7}, "Parity Build")
        self.assertIn(found["role"], macos_ui.CONTENT_ROLES)
        self.assertIn("AXWebArea", found["path"])

    def test_window_title_alone_is_not_page_content(self):
        self.assertIsNone(self.ui([]).find_content({7}, "Print Partner"))

    def test_window_carries_its_screencapture_number(self):
        window = self.ui([]).windows({7})[0]
        self.assertEqual(
            (window["title"], window["id"], window["visible"]), ("Print Partner", 41, True)
        )

    def test_window_records_its_page_frame(self):
        self.assertEqual(self.ui([]).windows({7})[0]["page"], [0, 35, 1280, 815])

    def test_paint_counts_only_the_page_area_of_the_window_capture(self):
        calls = []
        ui = self.ui(calls)
        window = ui.windows({7})[0]
        original = macos_ui.subprocess.run
        macos_ui.subprocess.run = lambda *args, **kwargs: None
        try:
            ui.screenshot(window, "/tmp/window.png")
        finally:
            macos_ui.subprocess.run = original
        self.assertIn(("colors", "/tmp/window.png", 1280, 0, 35, 1280, 815), calls)

    def test_off_screen_window_is_not_visible_and_not_captured(self):
        self.onscreen = False
        ui = self.ui([])
        window = ui.windows({7})[0]
        self.assertEqual((window["visible"], window["id"]), (False, None))
        self.assertEqual(ui.screenshot(window, "/nonexistent.png"), 0)

    def test_setup_form_types_each_field_then_presses_the_button(self):
        calls = []
        ui = self.ui(calls)
        form = ui.setup_form({7}, smoke.OWNER_FIELDS, smoke.OWNER_BUTTON)
        self.assertIsNotNone(form)
        ui.complete_setup(None, form, {name: "x" for name in smoke.OWNER_FIELDS})
        actions = [call[:3] for call in calls if call[0] in ("type", "press")]
        self.assertEqual(
            actions,
            [
                ("type", 7, "0.0.0.0"),
                ("type", 7, "0.0.0.1"),
                ("type", 7, "0.0.0.2"),
                ("press", 7, "0.0.0.3"),
            ],
        )

    def test_startup_error_is_searched_in_the_notification_center(self):
        original = macos_ui.notification_center
        macos_ui.notification_center = lambda: {99}
        calls = []
        try:
            self.ui(calls).startup_error(set(), smoke.STARTUP_ERROR_TITLE)
        finally:
            macos_ui.notification_center = original
        self.assertIn(("dump", macos_ui.DUMP_LIMIT, 99), calls)

    def test_startup_error_is_found_by_its_message_text(self):
        self.dump = {
            "apps": [
                {
                    "pid": 7,
                    "windows": [
                        {
                            "r": "AXWindow",
                            "c": [{"r": "AXStaticText", "v": smoke.STARTUP_ERROR_TITLE}],
                        }
                    ],
                }
            ]
        }
        self.assertIsNotNone(self.ui([]).startup_error({7}, smoke.STARTUP_ERROR_TITLE))


if __name__ == "__main__":
    unittest.main()
