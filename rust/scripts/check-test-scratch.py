"""Run one nextest process and fail if it leaves temporary files behind."""

import os
import subprocess
import sys
import tempfile


def main(command):
    with tempfile.TemporaryDirectory(prefix="pp-") as root:
        env = dict(os.environ, TMPDIR=root, TMP=root, TEMP=root, CARGO_TARGET_TMPDIR=root)
        status = subprocess.run(command, env=env).returncode
        leftovers = os.listdir(root)
        if leftovers:
            print(f"test leaked scratch: {leftovers}", file=sys.stderr)
            return status or 1
        return status


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
