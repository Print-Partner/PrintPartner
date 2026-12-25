"""Run one nextest process and fail if it leaves temporary files behind."""

import os
import signal
import subprocess
import sys
import tempfile


def terminate(signum, _frame):
    # Unwind subprocess.run and the temporary directory before forwarding the signal.
    raise SystemExit(-signum)


def run(command):
    with tempfile.TemporaryDirectory(prefix="pp-") as root:
        env = dict(os.environ, TMPDIR=root, TMP=root, TEMP=root, CARGO_TARGET_TMPDIR=root)
        status = subprocess.run(command, env=env).returncode
        leftovers = os.listdir(root)
        if leftovers:
            print(f"test leaked scratch: {leftovers}", file=sys.stderr)
            return status or 1
        return status


if __name__ == "__main__":
    if os.name == "posix":
        signal.signal(signal.SIGTERM, terminate)
    try:
        status = run(sys.argv[1:])
    except SystemExit as stop:
        status = stop.code
    if os.name == "posix" and status < 0:
        # Report a child crash as a signal to nextest, even when it also leaked files.
        signum = -status
        if signum != signal.SIGKILL:
            signal.signal(signum, signal.SIG_DFL)
        signal.raise_signal(signum)
    sys.exit(status)
