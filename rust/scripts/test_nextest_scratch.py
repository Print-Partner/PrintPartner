"""Check the nextest wrapper with child processes that leak, crash or time out."""

import os
from pathlib import Path
import signal
import subprocess
import sys
import tempfile
import unittest


class NextestScratchTests(unittest.TestCase):
    def wrapped(self, program):
        wrapper = Path(__file__).with_name("check-test-scratch.py")
        with tempfile.TemporaryDirectory() as root:
            result = subprocess.run(
                [sys.executable, "-IS", wrapper, sys.executable, "-IS", "-c", program],
                env=dict(os.environ, TMPDIR=root, TEMP=root, TMP=root),
                start_new_session=True, capture_output=True, text=True, timeout=10,
            )
            self.assertEqual(list(Path(root).iterdir()), [])
            return result

    def test_leak_fails_a_passing_process_and_preserves_a_failure(self):
        for status, expected in [(0, 1), (23, 23)]:
            result = self.wrapped(f"""
import pathlib, tempfile
leak = pathlib.Path(tempfile.gettempdir()) / "lost-part.stl"
leak.touch()
leak.chmod(0o400)
raise SystemExit({status})
""")
            self.assertEqual(result.returncode, expected, result.stderr)
            self.assertIn("lost-part.stl", result.stderr)

    @unittest.skipUnless(os.name == "posix", "POSIX process groups and signal status")
    def test_child_signal_and_whole_group_timeout_reach_nextest(self):
        child = self.wrapped("import os, signal; os.kill(os.getpid(), signal.SIGKILL)")
        self.assertEqual(child.returncode, -signal.SIGKILL, child.stderr)
        group = self.wrapped("""
import os, signal, tempfile
if os.getpgrp() != os.getppid():
    raise RuntimeError("wrapper must lead its own process group")
tempfile.mkdtemp()
os.killpg(os.getpgrp(), signal.SIGTERM)
""")
        self.assertEqual(group.returncode, -signal.SIGTERM, group.stderr)
