import hashlib
import importlib.util
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import yaml


ROOT = Path(__file__).resolve().parents[1]
EVENT = json.loads((ROOT / "scripts/fixtures/merge_group/checks_requested.json").read_text())
EVENT_NAME = "merge_group"


def job_runs(condition, contexts):
    """Whether a required job's `if` lets it run on a non-PR event.

    Only the shapes the required jobs use are accepted; anything else raises.
    """
    assert contexts["github"]["event_name"] != "pull_request"
    draft = "github.event_name != 'pull_request' || !github.event.pull_request.draft"
    if condition in ("", draft):
        return True
    prefix = f"({draft}) && ("
    if not condition.startswith(prefix) or not condition.endswith(")"):
        raise ValueError(f"unsupported job condition: {condition!r}")
    rest = condition[len(prefix):-1]
    event = contexts["github"]["event_name"]
    linux_events = ("pull_request", "push", "merge_group")
    linux_clause = " || ".join(f"github.event_name == '{name}'" for name in linux_events)
    linux_guard = f"!cancelled() && ({linux_clause}) && "
    if rest.startswith("always() && "):
        rest = rest[len("always() && "):]
    if rest.startswith(linux_guard):
        if event not in linux_events:
            return False
        rest = "!cancelled() && " + rest[len(linux_guard):]
    known = {}
    outputs = contexts["needs"]["changes"]["outputs"]
    for kind in ("relevant", "windows", "web", "ui"):
        known[f"!cancelled() && (needs.changes.result != 'success' || needs.changes.outputs.{kind} != 'false')"] = (
            contexts["needs"]["changes"]["result"] != "success"
            or outputs.get(kind, "false") != "false")
    if rest not in known:
        raise ValueError(f"unsupported job condition: {condition!r}")
    return known[rest]


class MergeGroupWorkflowTests(unittest.TestCase):
    def test_drafts_skip_every_pr_ci_job_and_ready_events_restart_them(self):
        guard = "github.event_name != 'pull_request' || !github.event.pull_request.draft"
        count = 0
        for path in (ROOT / ".github/workflows").glob("*.yml"):
            workflow = yaml.load(path.read_text(), Loader=yaml.BaseLoader)
            events = workflow.get("on", {})
            if not isinstance(events, dict) or "pull_request" not in events:
                continue
            count += 1
            with self.subTest(workflow=path.name):
                types = events["pull_request"]["types"]
                self.assertIn("ready_for_review", types)
                self.assertIn("converted_to_draft", types)
                for job_id, job in workflow["jobs"].items():
                    with self.subTest(job=job_id):
                        condition = job.get("if", "")
                        self.assertTrue(condition == guard or condition.startswith(f"({guard}) && ("),
                                        f"{path.name}:{job_id} allocates a runner on draft PRs")
        self.assertGreater(count, 0)

    def test_required_workflows_still_emit_job_checks_for_drafts(self):
        for filename, names in (("actionlint.yml", {"actionlint", "zizmor"}),
                                ("rust-cross-os.yml", {"rust (linux)"}),
                                ("web-ci.yml", {"release-audit", "ui"}),
                                ("rust-image.yml", {"rust image"})):
            workflow = yaml.load((ROOT / ".github/workflows" / filename).read_text(),
                                 Loader=yaml.BaseLoader)
            self.assertNotIn("paths", workflow["on"]["pull_request"])
            self.assertNotIn("paths-ignore", workflow["on"]["pull_request"])
            self.assertTrue(names <= {job.get("name", job_id)
                                      for job_id, job in workflow["jobs"].items()})

    def test_required_workflows_accept_merge_group_fixture(self):
        for filename in ("actionlint.yml", "rust-cross-os.yml", "web-ci.yml",
                         "rust-image.yml"):
            with self.subTest(workflow=filename):
                workflow = yaml.load(
                    (ROOT / ".github/workflows" / filename).read_text(), Loader=yaml.BaseLoader
                )
                # No branches filter: the merge-group step checks base_ref itself, and a filter that
                # skipped a group would leave the required check pending.
                self.assertEqual(workflow["on"].get("merge_group"), {"types": [EVENT["action"]]})

    def test_file_checks_and_ruff_share_a_checkout_but_report_independent_failures(self):
        workflow = yaml.load((ROOT / ".github/workflows/actionlint.yml").read_text(), Loader=yaml.BaseLoader)
        jobs = workflow["jobs"]
        lint = jobs["python-lint"]
        self.assertEqual(lint["if"], "github.event_name != 'pull_request' || !github.event.pull_request.draft")
        self.assertNotIn("needs", lint)
        self.assertNotIn("continue-on-error", lint)
        checkout, guidance, sizes, paths, install, ruff = lint["steps"]
        self.assertEqual(checkout["id"], "checkout")
        self.assertEqual(install["id"], "install")
        self.assertTrue(checkout["uses"].startswith("actions/checkout@"))
        self.assertEqual(checkout["with"]["persist-credentials"], "false")
        for step in lint["steps"]:
            self.assertNotIn("continue-on-error", step)
        self.assertNotIn("if", guidance)
        self.assertIn("python3 -B scripts/check-agent-guidance.py", guidance["run"].splitlines())
        # A previous failure must not silence the next independent diagnostic.
        for step in (sizes, paths, install):
            self.assertEqual(step["if"], "${{ !cancelled() && steps.checkout.outcome == 'success' }}")
        self.assertEqual(ruff["if"], "${{ !cancelled() && steps.install.outcome == 'success' }}")
        for step, name in ((sizes, "large-files"), (paths, "case-collisions")):
            self.assertEqual(step["run"].splitlines(), [
                f"python3 -B -m unittest discover -s scripts -p test_check_{name.replace('-', '_')}.py -v",
                f"python3 -B scripts/check-{name}.py",
            ])
        self.assertIn('pip" install -r requirements-dev.txt', install["run"])
        self.assertEqual(ruff["run"].splitlines(), [
            "python3 -B -m unittest discover -s scripts -p test_ruff_lint.py -v",
            "ruff check scripts rust/scripts web/scripts slicer-sidecar .claude/hooks",
        ])

    def test_release_audit_runs_without_path_selection_or_dependencies(self):
        workflow = yaml.load((ROOT / ".github/workflows/web-ci.yml").read_text(),
                             Loader=yaml.BaseLoader)
        job = workflow["jobs"]["release-audit"]
        self.assertEqual(job["if"],
                         "github.event_name != 'pull_request' || !github.event.pull_request.draft")
        self.assertNotIn("needs", job)
        self.assertNotIn("continue-on-error", job)
        self.assertEqual(workflow["permissions"], {"contents": "read"})
        self.assertNotIn("permissions", job)
        checkout, setup, verify, audit = job["steps"]
        self.assertEqual(checkout, {
            "uses": "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1",
            "with": {"persist-credentials": "false"}})
        self.assertEqual(setup, {
            "uses": "actions/setup-node@949feb2413d6458794dcd2491c4babbbce0c15c1",
            "with": {"node-version": "22.23.3"}})
        self.assertEqual(verify, {"name": "Verify pinned Node version",
                                  "run": 'test "$(node --version)" = "v22.23.3"'})
        self.assertEqual(audit, {"name": "Audit public release inputs",
                                "run": "node scripts/audit-public-release.mjs"})
        for event in ("pull_request", "push", "merge_group"):
            self.assertNotIn("paths", workflow["on"][event])
            self.assertNotIn("paths-ignore", workflow["on"][event])

    def test_ui_job_uses_path_selection_and_fails_closed(self):
        workflow = yaml.load((ROOT / ".github/workflows/web-ci.yml").read_text(),
                             Loader=yaml.BaseLoader)
        jobs = workflow["jobs"]
        for event in ("push", "pull_request", "merge_group"):
            self.assertNotIn("paths", workflow["on"][event])
            self.assertNotIn("paths-ignore", workflow["on"][event])
        step = next(step for step in jobs["changes"]["steps"] if step.get("id") == "ui")
        self.assertEqual(step["run"], "python3 scripts/ci-path-filter.py ui")
        self.assertEqual(jobs["changes"]["outputs"]["ui"], "${{ steps.ui.outputs.relevant }}")
        self.assertEqual(step["env"], {
            "EVENT_NAME": "${{ github.event_name }}",
            "BASE_SHA": "${{ github.event.pull_request.base.sha }}",
            "HEAD_SHA": "${{ github.event.pull_request.head.sha }}"})
        checkout = jobs["changes"]["steps"][0]
        self.assertEqual(checkout["with"]["fetch-depth"], "0")
        self.assertEqual(checkout["with"]["persist-credentials"], "false")
        self.assertNotIn("web", jobs)
        self.assertNotIn("web-build", jobs)
        self.assertNotIn("sidecar", jobs)
        self.assertNotIn("docker", jobs)
        for selected, result, runs in (("false", "success", False), ("true", "success", True),
                                       ("", "failure", True)):
            contexts = {"github": {"event_name": "merge_group"}, "needs": {
                "changes": {"result": result, "outputs": {"ui": selected, "relevant": "true"}}}}
            job = jobs["ui"]
            self.assertEqual(job["needs"], ["changes"])
            self.assertEqual(job_runs(job["if"], contexts), runs)
        self.assertEqual(jobs["ui"]["steps"][0]["env"], {"SELECTOR_RESULT": "${{ needs.changes.result }}"})
        self.assertEqual(jobs["ui"]["steps"][0]["run"], 'test "$SELECTOR_RESULT" = success')

    def test_every_required_check_reports_on_merge_groups(self):
        """Each required context comes from a job that a merge_group run starts and cannot skip."""
        required = {"actionlint": "actionlint.yml", "zizmor": "actionlint.yml",
                    "rust (linux)": "rust-cross-os.yml", "ui": "web-ci.yml",
                    "release-audit": "web-ci.yml", "rust image": "rust-image.yml"}
        ruleset = json.loads((ROOT / "docs/development/main-ci-controls.ruleset.json").read_text())
        (checks,) = [rule["parameters"]["required_status_checks"] for rule in ruleset["rules"]
                     if rule["type"] == "required_status_checks"]
        self.assertCountEqual(checks, [{"context": context, "integration_id": 15368} for context in required])
        contexts = {"github": {"event_name": EVENT_NAME}, "needs": {
            "changes": {"result": "success", "outputs": {"relevant": "true", "windows": "true",
                                                        "ui": "true", "web": "false"}},
            "rust-linux-parts": {"result": "success"}}}
        for context, filename in required.items():
            with self.subTest(context=context):
                workflow = yaml.load((ROOT / ".github/workflows" / filename).read_text(),
                                     Loader=yaml.BaseLoader)
                self.assertIn("merge_group", workflow["on"])
                (job,) = [job for job_id, job in workflow["jobs"].items()
                          if job.get("name", job_id) == context]
                self.assertTrue(job_runs(job.get("if", ""), contexts), f"{context} skips merge groups")
                self.assertNotIn("continue-on-error", job)

    def test_default_branch_requires_independent_review_and_has_no_bypass_actors(self):
        ruleset = json.loads((ROOT / "docs/development/main-ci-controls.ruleset.json").read_text())
        self.assertEqual(ruleset["enforcement"], "active")
        self.assertEqual(ruleset["conditions"]["ref_name"], {"include": ["~DEFAULT_BRANCH"], "exclude": []})
        self.assertEqual(ruleset["bypass_actors"], [])
        rules = {rule["type"]: rule.get("parameters") for rule in ruleset["rules"]}
        self.assertTrue({"deletion", "non_fast_forward", "merge_queue"} <= rules.keys())
        reviews = rules["pull_request"]
        self.assertEqual(reviews["allowed_merge_methods"], ["squash"])
        self.assertEqual(reviews["required_approving_review_count"], 0)
        self.assertIs(reviews["dismiss_stale_reviews_on_push"], True)
        self.assertIs(reviews["required_review_thread_resolution"], True)

    def test_merge_groups_run_linux_rust_on_hosted_runners(self):
        spec = importlib.util.spec_from_file_location("ci_rust_runner", ROOT / "scripts/ci-rust-runner.py")
        runner = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(runner)

        def fetch(path, token):
            raise AssertionError(f"merge groups must not query runners: {path}")

        for mode in ("", "local", "hosted"):
            with self.subTest(mode=mode):
                runs_on, _ = runner.choose({"EVENT_NAME": EVENT_NAME, "PP_RUST_RUNNER": mode,
                                            "REPOSITORY": "o/r", "RUNNER_TOKEN": "admin"}, fetch, None)
                self.assertEqual(runs_on, runner.HOSTED)

    def test_required_lint_and_rust_jobs_use_the_filter(self):
        for filename, kind, contexts in (
            ("actionlint.yml", "actions", {"actionlint": "actionlint", "zizmor": "zizmor"}),
            ("rust-cross-os.yml", "rust", {"rust-linux": "rust (linux)"}),
        ):
            with self.subTest(workflow=filename):
                workflow = yaml.load(
                    (ROOT / ".github/workflows" / filename).read_text(), Loader=yaml.BaseLoader
                )
                jobs = workflow["jobs"]
                select = next(step for step in jobs["changes"]["steps"]
                              if step.get("id") == "select")
                self.assertIn(f"python3 scripts/ci-path-filter.py {kind}", select["run"].splitlines())
                self.assertEqual(select["env"], {
                    "EVENT_NAME": "${{ github.event_name }}",
                    "BASE_SHA": "${{ github.event.pull_request.base.sha }}",
                    "HEAD_SHA": "${{ github.event.pull_request.head.sha }}",
                })
                self.assertEqual(jobs["changes"]["outputs"]["relevant"],
                                 "${{ steps.select.outputs.relevant }}")
                for job_id, context in contexts.items():
                    job = jobs[job_id]
                    self.assertEqual(job.get("name", job_id), context)
                    selected = "needs.changes.outputs.relevant != 'false'"
                    event_guard = ""
                    if job_id == "rust-linux":
                        event_guard = ("(github.event_name == 'pull_request' || "
                                       "github.event_name == 'push' || "
                                       "github.event_name == 'merge_group') && ")
                        self.assertEqual(job["needs"], ["changes", "rust-linux-parts"])
                        self.assertEqual(job["if"], "(github.event_name != 'pull_request' || "
                                         "!github.event.pull_request.draft) && (always() && "
                                         "!cancelled() && "
                                         f"{event_guard}(needs.changes.result != 'success' || {selected}))")
                        self.assertFalse(any(step.get("uses", "").startswith("actions/checkout@")
                                             for step in job["steps"]))
                    else:
                        self.assertEqual(job["needs"], "changes")
                        self.assertEqual(job["if"], "(github.event_name != 'pull_request' || "
                                         "!github.event.pull_request.draft) && (!cancelled() && "
                                         f"{event_guard}(needs.changes.result != 'success' || {selected}))")
                        checkout = next(step for step in job["steps"]
                                        if step.get("uses", "").startswith("actions/checkout@"))
                        self.assertNotIn("ref", checkout.get("with", {}))
                if filename == "rust-cross-os.yml":
                    self.assertNotIn("windows", {step.get("id") for step in jobs["changes"]["steps"]})
                    self.assertIn("python3 scripts/ci-affected-nextest-filter.py",
                                  select["run"].splitlines())
                    self.assertEqual(jobs["changes"]["outputs"]["nextest_filter"],
                                     "${{ steps.select.outputs.nextest_filter }}")
                    self.assertEqual(jobs["changes"]["outputs"]["linux_parts"],
                                     "${{ steps.runner.outputs.linux_parts }}")
                    parts = jobs["rust-linux-parts"]
                    self.assertEqual(parts["needs"], "changes")
                    self.assertEqual(
                        parts["strategy"]["matrix"]["part"],
                        "${{ fromJSON(needs.changes.outputs.linux_parts || '[\"1/1\"]') }}")
                    self.assertEqual(parts["strategy"]["fail-fast"], "false")
                    self.assertIn("needs.changes.result == 'success'", parts["if"])
                    self.assertNotIn("always()", parts["if"])
                    self.assertEqual(
                        parts["env"]["NEXTEST_FILTER"],
                        "${{ needs.changes.outputs.nextest_filter || 'all()' }}")
                    self.assertEqual([step["run"] for step in parts["steps"]
                                      if step.get("name") == "nextest"],
                                     ["python3 rust/scripts/run-nextest-part.py"])
                    clippy = [step["run"] for step in parts["steps"]
                              if step.get("run", "").lstrip().startswith("cargo clippy")]
                    self.assertEqual(clippy, [
                        "cargo clippy --manifest-path rust/Cargo.toml --locked --workspace "
                        "--all-targets --keep-going -- -D warnings"])
                    self.assertFalse(any("check-clippy-limits.py" in step.get("run", "")
                                         or "cargo test" in step.get("run", "")
                                         for step in parts["steps"]))
                    checkout = next(step for step in parts["steps"]
                                    if step.get("uses", "").startswith("actions/checkout@"))
                    self.assertNotIn("ref", checkout.get("with", {}))
                    cache = next(step for step in parts["steps"]
                                 if step.get("uses", "").startswith("Swatinem/rust-cache@"))
                    self.assertEqual(cache["with"]["shared-key"], "rust-linux")
                    self.assertEqual(
                        cache["with"]["save-if"],
                        "${{ (github.ref == 'refs/heads/main' || github.event_name == 'pull_request') "
                        "&& matrix.part == '1/6' }}")
                    self.assertNotIn("rust-linux-build", jobs)
                    self.assertNotIn("rust-linux-rebuild", jobs)
                    failed = {"github": {"event_name": "merge_group"}, "needs": {
                        "changes": {"result": "failure", "outputs": {"relevant": "false"}}}}
                    skipped = {"github": {"event_name": "merge_group"}, "needs": {
                        "changes": {"result": "success", "outputs": {"relevant": "false"}}}}
                    self.assertTrue(job_runs(jobs["rust-linux"]["if"], failed))
                    self.assertFalse(job_runs(jobs["rust-linux"]["if"], skipped))

    def test_linux_nextest_parts_select_targets_before_compiling(self):
        jobs = yaml.load((ROOT / ".github/workflows/rust-cross-os.yml").read_text(),
                         Loader=yaml.BaseLoader)["jobs"]
        step, = [s for s in jobs["rust-linux-parts"]["steps"] if s.get("name") == "nextest"]
        self.assertEqual(step["env"]["NEXTEST_PARTITION"], "${{ matrix.part }}")
        base = ["nextest", "run", "--manifest-path", "rust/Cargo.toml", "--locked",
                "--workspace", "--no-fail-fast", "--no-tests=warn", "-E", "rdeps(=pp-core)"]
        targets = [{"kind": ["lib"], "name": "api", "test": True},
                   {"kind": ["bin"], "name": "cli", "test": True},
                   {"kind": ["example"], "name": "corpus", "test": False}]
        targets.extend({"kind": ["test"], "name": n, "test": True} for n in "fabcde")
        # A workspace selector builds matching targets in both packages.
        metadata = {"packages": [{"targets": targets}, {"targets": [targets[-1]]}]}
        with tempfile.TemporaryDirectory() as directory:
            cargo = Path(directory) / "cargo"
            cargo.write_text(
                "#!/usr/bin/env python3\n"
                "import json, os, sys\n"
                "if sys.argv[1] == 'metadata':\n"
                "    print(os.environ['METADATA'])\n"
                "    sys.exit(int(os.environ.get('METADATA_EXIT', '0')))\n"
                "print(json.dumps(sys.argv[1:]))\n"
                "sys.exit(int(os.environ.get('TEST_EXIT', '0')))\n")
            cargo.chmod(0o755)

            def run(part, status=0, fallback=False, **extra):
                env = dict(os.environ, PATH=directory + os.pathsep + os.environ["PATH"],
                           NEXTEST_PARTITION=part, NEXTEST_FILTER=base[-1],
                           METADATA=json.dumps(metadata))
                env.update(METADATA_EXIT="0", TEST_EXIT="0")
                env.update(extra)
                result = subprocess.run(["bash", "-eo", "pipefail", "-c", step["run"]],
                                        cwd=ROOT, env=env, text=True, capture_output=True)
                self.assertEqual(result.returncode, status, result.stderr)
                self.assertEqual("using full workspace hash partition" in result.stderr, fallback)
                return [json.loads(line) for line in result.stdout.splitlines()]

            self.assertEqual(run("1/1", METADATA_EXIT="5"), [base + ["--partition", "hash:1/1"]])
            examples = ["build", "--manifest-path", "rust/Cargo.toml",
                        "--locked", "--workspace", "--examples", "--profile", "test"]
            unit = base + ["--lib", "--bins", "--partition"]
            self.assertEqual(run("1/6"), [examples, unit + ["hash:1/2"]])
            self.assertEqual(run("2/6"), [unit + ["hash:2/2"]])
            for i, names in enumerate(("ae", "bf", "c", "d"), start=3):
                flags = [arg for name in names for arg in ("--test", name)]
                self.assertEqual(run(f"{i}/6"), [base + flags])
            self.assertEqual(run("3/6", status=5, METADATA_EXIT="5"), [])
            self.assertEqual(run("0/6", status=2), [])
            self.assertEqual(run("6/6", status=7, TEST_EXIT="7"), [base + ["--test", "d"]])

            failed_build = run("1/6", status=6, TEST_EXIT="6")
            self.assertEqual([args[0] for args in failed_build], ["build"])
            del targets[2]
            self.assertEqual(run("1/6"), [unit + ["hash:1/2"]])
            targets.append({"kind": ["example"], "name": "optional", "test": True})
            for i in range(1, 7):
                self.assertEqual(run(f"{i}/6", fallback=True),
                                 [base + ["--partition", f"hash:{i}/6"]])
            for change in ({"test": False}, {"name": "a*"}, {"name": "-option"},
                           {"kind": ["lib", "cdylib"]}, {"required-features": ["opt"]}):
                with self.subTest(change=change):
                    targets[-1] = {"kind": ["test"], "test": True, "name": "x", **change}
                    self.assertEqual(run("3/6", fallback=True), [base + ["--partition", "hash:3/6"]])
            del targets[4:]
            self.assertEqual(run("4/6", fallback=True), [base + ["--partition", "hash:4/6"]])

    def test_merge_groups_run_linux_nextest_not_other_oses(self):
        """A merge group runs the Linux fmt, clippy and nextest job, not the nightly builds."""
        jobs = yaml.load((ROOT / ".github/workflows/rust-cross-os.yml").read_text(),
                         Loader=yaml.BaseLoader)["jobs"]
        self.assertIn("github.event_name == 'merge_group'", jobs["rust-linux"]["if"])
        self.assertIn("github.event_name == 'merge_group'", jobs["rust-linux-parts"]["if"])
        self.assertNotIn("merge_group", jobs["rust-nightly"]["if"])
        self.assertIn("github.event_name == 'schedule' || github.event_name == 'workflow_dispatch'",
                      jobs["rust-nightly"]["if"])
        tests, checks = [], []
        for step in jobs["rust-linux-parts"]["steps"]:
            run = step.get("run", "")
            if run == "python3 rust/scripts/run-nextest-part.py":
                tests.append(step)
            elif "cargo fmt" in run or "cargo clippy" in run:
                checks.append(step)
        self.assertEqual([step["name"] for step in tests], ["nextest"])
        self.assertNotIn("merge_group", tests[0].get("if", ""))
        self.assertIn("matrix.part != 'check'", tests[0]["if"])
        self.assertEqual([step["name"] for step in checks], ["cargo fmt", "clippy"])
        for step in checks:
            self.assertIn("matrix.part == 'check' || matrix.part == '1/1'", step["if"])

    def test_rust_jobs_build_one_fresh_ui_with_the_dependencies_the_part_needs(self):
        jobs = yaml.load((ROOT / ".github/workflows/rust-cross-os.yml").read_text(),
                         Loader=yaml.BaseLoader)["jobs"]
        targets = [{"kind": [kind], "test": True, "name": name} for kind, name in
                   (("lib", "lib"), ("bin", "bin"), *(("test", n) for n in "abcd"))]
        client = "web/node_modules/@print-partner/rust-client/package.json"
        ui = "web/apps/ui/package.json"

        def run(job, part, *, missing=None, fallback=False):
            step, = [s for s in jobs[job]["steps"] if "build-desktop-manifest.py" in s.get("run", "")]
            if job == "rust-linux-parts":
                self.assertEqual(step["env"]["NEXTEST_PARTITION"], "${{ matrix.part }}")
            with tempfile.TemporaryDirectory() as directory:
                root = Path(directory)
                (root / "rust").mkdir()
                (root / "rust/scripts").symlink_to(ROOT / "rust/scripts", target_is_directory=True)
                (root / "web/apps/ui/dist").mkdir(parents=True)
                (root / "web/apps/ui/dist/index.html").write_text("stale")
                (root / "web/package.json").write_text('{"version":"1.0.0"}')
                for path in (client, ui):
                    if path != missing:
                        (root / path).parent.mkdir(parents=True, exist_ok=True)
                        (root / path).write_text("{}")
                for name, body in {
                    "node": "echo /usr/bin/node",
                    "sudo": "exit 0",
                    "cargo": 'test "$1" = metadata\necho "$METADATA"',
                    "npm": (
                        'test "$VITE_PRINT_PARTNER_DESKTOP" = 1\n'
                        'echo "$*" >> calls\n'
                        'if [ "$3" = run ]; then\n'
                        '  test "$4 $5 $6" = "build --workspace @print-partner/ui"\n'
                        '  printf fresh > web/apps/ui/dist/index.html\n'
                        'fi'
                    ),
                }.items():
                    tool = root / name
                    tool.write_text("#!/bin/sh\nset -eu\n" + body + "\n")
                    tool.chmod(0o755)
                metadata = {"packages": [{"targets": targets[:-1] if fallback else targets}]}
                env = dict(step["env"], PATH=directory + os.pathsep + os.environ["PATH"],
                           RUNNER_OS="Linux", GITHUB_SHA="b" * 40, NEXTEST_PARTITION=part,
                           METADATA=json.dumps(metadata), PYTHONDONTWRITEBYTECODE="1")
                result = subprocess.run(["bash", "-c", step["run"]], env=env, cwd=root,
                                        text=True, capture_output=True)
                output = root / "rust/bundle-manifest.json"
                if missing:
                    self.assertNotEqual(result.returncode, 0)
                    self.assertIn(f"Missing {missing} after npm ci", result.stderr)
                    self.assertFalse(output.exists())
                    return
                self.assertEqual(result.returncode, 0, result.stderr)
                manifest = json.loads(output.read_text())
                self.assertEqual(manifest["commit"], env["GITHUB_SHA"])
                self.assertEqual(manifest["replacement_frontend"],
                                 {"index.html": hashlib.sha256(b"fresh").hexdigest()})
                install, build = (root / "calls").read_text().splitlines()
                self.assertEqual(build, f"--prefix {root}/web run build --workspace @print-partner/ui")
                return install

        full = "--prefix web ci"
        scoped = full + " --workspace @print-partner/ui"
        for part in ("1/1", "1/6", "2/6", "3/6", "4/6", "5/6", "6/6", "check"):
            with self.subTest(part=part):
                expected = full if part in ("1/1", "1/6", "2/6") else scoped
                self.assertEqual(run("rust-linux-parts", part), expected)
        self.assertEqual(run("rust-linux-parts", "3/6", fallback=True), full)
        self.assertEqual(run("rust-nightly", ""), full)
        for job in ("rust-linux-parts", "rust-nightly"):
            for missing in (client, ui):
                with self.subTest(job=job, missing=missing):
                    run(job, "4/6", missing=missing)

    def test_only_the_hosted_linux_manifest_step_reuses_web_ci_npm_downloads(self):
        jobs = yaml.load((ROOT / ".github/workflows/rust-cross-os.yml").read_text(),
                         Loader=yaml.BaseLoader)["jobs"]
        fixture, manifest = [s["with"] for s in jobs["rust-linux-parts"]["steps"]
                             if s.get("uses", "").startswith("actions/setup-node@")]
        self.assertNotIn("cache", fixture)
        self.assertEqual(manifest["cache"], "${{ runner.environment == 'github-hosted' && 'npm' || '' }}")
        self.assertEqual(manifest["package-manager-cache"], "false")
        self.assertEqual(manifest["cache-dependency-path"], "web/package-lock.json")

    def test_pushes_to_main_run_linux_rust_only(self):
        """A push to main runs the Linux job. Windows and macOS stay on the nightly build."""
        workflow = yaml.load((ROOT / ".github/workflows/rust-cross-os.yml").read_text(),
                             Loader=yaml.BaseLoader)
        self.assertEqual(workflow["on"]["push"], {"branches": ["main"]})
        self.assertIn("schedule", workflow["on"])
        jobs = workflow["jobs"]
        self.assertIn("github.event_name == 'push'", jobs["rust-linux"]["if"])
        self.assertNotIn("push", jobs["rust-nightly"]["if"])
        alert = jobs["alert-macos-main"]
        self.assertEqual(alert["needs"], "rust-nightly")
        self.assertTrue(alert["if"].endswith(
            "(failure() && (github.event_name == 'schedule' || github.event_name == 'workflow_dispatch'))"),
            alert["if"])
        self.assertEqual(jobs["rust-nightly"]["strategy"]["matrix"]["include"], [
            {"os": "windows-latest", "name": "windows"},
            {"os": "macos-26", "name": "macos"},
        ])

    def test_native_macos_plan_respects_paths_and_event(self):
        workflow = yaml.load((ROOT / ".github/workflows/desktop-native-macos.yml").read_text(),
                             Loader=yaml.BaseLoader)
        steps = workflow["jobs"]["changes"]["steps"]
        plan = next(step["run"] for step in steps if step.get("id") == "plan")
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory, "output")
            for event, relevant, label, draft, macos, intel in (
                ("pull_request", "false", "false", "false", "false", "false"),
                ("pull_request", "true", "false", "false", "true", "false"),
                ("pull_request", "true", "false", "true", "false", "false"),
                ("merge_group", "false", "false", "true", "true", "true"),
                ("push", "false", "false", "true", "true", "true"),
            ):
                with self.subTest(event=event, relevant=relevant, label=label, draft=draft):
                    output.write_text("")
                    subprocess.run(["bash", "-e", "-c", plan], check=True,
                                   env={**os.environ, "EVENT_NAME": event, "RELEVANT": relevant,
                                        "HAS_LABEL": label, "IS_DRAFT": draft,
                                        "GITHUB_OUTPUT": str(output),
                                        "GITHUB_STEP_SUMMARY": str(Path(directory, "summary"))})
                    self.assertEqual(output.read_text(), f"macos={macos}\nintel={intel}\n")

    def test_named_windows_tests_read_the_nightly_cache_without_writing(self):
        jobs = yaml.load((ROOT / ".github/workflows/rust-cross-os.yml").read_text(),
                         Loader=yaml.BaseLoader)["jobs"]

        def cache(job):
            step, = [s for s in jobs[job]["steps"] if s.get("uses", "").startswith("Swatinem/rust-cache@")]
            return step["with"]

        writer = cache("rust-nightly")
        reader = cache("rust-windows-tests")
        self.assertEqual(writer["shared-key"], "rust-nightly")
        self.assertEqual(writer.get("save-if", "true"), "true")
        self.assertEqual(reader, {"shared-key": writer["shared-key"],
                                  "workspaces": writer["workspaces"], "save-if": "false"})

    def test_windows_measures_the_ui_without_building_it_twice(self):
        jobs = yaml.load((ROOT / ".github/workflows/rust-cross-os.yml").read_text(),
                         Loader=yaml.BaseLoader)["jobs"]
        step, = [s for s in jobs["rust-windows-tests"]["steps"]
                 if "build-desktop-manifest.py" in s.get("run", "")]
        # Record the commands as Git Bash runs them. The manifest generator
        # builds the UI when npm links the workspace and its Rust client.
        commands = subprocess.run(
            ["bash", "-c", 'npm() { echo "npm $*"; }\npython3() { echo "$VITE_PRINT_PARTNER_DESKTOP $*"; }\n'
             + step["run"]], check=True, text=True, capture_output=True,
            env={**os.environ, **step["env"], "GITHUB_SHA": "a" * 40},
        )
        self.assertEqual(commands.stdout.splitlines(), [
            "npm --prefix web ci --workspace @print-partner/ui",
            "1 rust/scripts/build-desktop-manifest.py --web web --output rust/bundle-manifest.json --commit "
            + "a" * 40,
        ])

    def test_nightly_builds_do_not_use_the_cross_os_label(self):
        rust = (ROOT / ".github/workflows/rust-cross-os.yml").read_text()
        self.assertNotIn("ci:cross-os", rust)
        native = yaml.load((ROOT / ".github/workflows/desktop-native-macos.yml").read_text(),
                           Loader=yaml.BaseLoader)
        self.assertEqual(list(native["on"]), ["workflow_dispatch"])
        self.assertTrue(any(step.get("run") == "python3 scripts/ci-path-filter.py macos"
                            for step in native["jobs"]["changes"]["steps"]))

    def test_merge_group_runs_filters_even_for_docs_only_changes(self):
        with tempfile.TemporaryDirectory() as directory:
            directory = Path(directory)

            def git(*args):
                return subprocess.check_output(["git", *args], cwd=directory, text=True).strip()

            git("init", "-q")
            git("config", "user.name", "Merge group fixture")
            git("config", "user.email", "fixture@example.com")
            readme = directory / "README.md"
            readme.write_text("base\n")
            git("add", "README.md")
            git("commit", "-qm", "base")
            base = git("rev-parse", "HEAD")
            readme.write_text("docs-only update\n")
            git("commit", "-qam", "docs")
            head = git("rev-parse", "HEAD")
            event = {**EVENT, "merge_group": {**EVENT["merge_group"],
                                             "base_sha": base, "head_sha": head}}
            event_path = directory / "event.json"
            event_path.write_text(json.dumps(event))
            pull_request = event.get("pull_request", {})
            for kind in ("actions", "rust"):
                for event_name, base_sha, head_sha, expected in (
                    ("pull_request", base, head, "false"),
                    ("merge_group", pull_request.get("base", {}).get("sha", ""),
                     pull_request.get("head", {}).get("sha", ""), "true"),
                    ("merge_group", event["merge_group"]["base_sha"],
                     event["merge_group"]["head_sha"], "true"),
                ):
                    with self.subTest(kind=kind, event=event_name, base=base_sha):
                        output = directory / "output"
                        summary = directory / "summary"
                        output.write_text("")
                        summary.write_text("")
                        result = subprocess.run(
                            [sys.executable, str(ROOT / "scripts/ci-path-filter.py"), kind],
                            cwd=directory, text=True, capture_output=True, check=True,
                            env={**os.environ, "EVENT_NAME": event_name, "BASE_SHA": base_sha,
                                 "HEAD_SHA": head_sha, "GITHUB_EVENT_PATH": str(event_path),
                                 "GITHUB_SHA": head, "GITHUB_REF": event["merge_group"]["head_ref"],
                                 "GITHUB_OUTPUT": str(output), "GITHUB_STEP_SUMMARY": str(summary)},
                        )
                        self.assertEqual(output.read_text(), f"relevant={expected}\n")
                        self.assertEqual(result.stdout, f"{kind} inputs changed: {expected}\n")
                        self.assertEqual(summary.read_text(), result.stdout)


class MainPushConcurrencyTests(unittest.TestCase):
    """Main pushes never cancel a running run (GRE-1228) and queue at most one pending run per workflow."""

    MAIN_GROUP = "github.event_name == 'push' && github.ref == 'refs/heads/main' && github.run_attempt == '1' && 'main'"

    def test_only_pull_requests_cancel_and_other_events_get_their_own_group(self):
        checked = bounded = 0
        for path in sorted((ROOT / ".github/workflows").glob("*.yml")):
            workflow = yaml.load(path.read_text(), Loader=yaml.BaseLoader)
            events = workflow.get("on", {})
            concurrency = workflow.get("concurrency")
            if not isinstance(events, dict) or "push" not in events or not isinstance(concurrency, dict):
                continue
            cancel = concurrency["cancel-in-progress"]
            if cancel in {"false", "true"}:
                self.assertEqual(cancel, "false", f"{path.name} cancels runs on every event")
                continue
            checked += 1
            with self.subTest(workflow=path.name):
                expected = "${{ github.event_name == 'pull_request' }}"
                if path.name in {"rust-cross-os.yml", "rust-image.yml"}:
                    expected = "${{ github.event_name == 'pull_request' || github.event_name == 'merge_group' }}"
                    self.assertIn("github.event_name == 'merge_group'", concurrency["group"])
                    self.assertIn("github.ref", concurrency["group"])
                    self.assertIn("github.event.merge_group.head_sha", concurrency["group"])
                self.assertEqual(cancel, expected)
                self.assertIn("github.run_id", concurrency["group"])
                bounded += 1
                self.assertIn(self.MAIN_GROUP, concurrency["group"])
        # Desktop workflows (GRE-1649) and the integration smoke (GRE-1115) no
        # longer run on push, so fewer workflows share the main-push group.
        self.assertGreaterEqual(checked, 7)
        self.assertEqual(bounded, checked)


if __name__ == "__main__":
    unittest.main()
