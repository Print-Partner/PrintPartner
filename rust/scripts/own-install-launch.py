"""Launch a debug pp-desktop own install twice on a new data directory.

GRE-1680: the launch path docs/desktop.md documents, checked without a
person. Each launch runs the Rust-only runtime from a stage built by
stage-desktop.py, opens the window, closes it to the tray and shows it again,
then quits through --test-exit-seconds. Both launches must exit 0 with a
clean shutdown proof. The ownership marker the first launch writes must be the
one the second launch finds, and Share on network must stay off: no
share-on-network.json is written. Creating the owner account on the first-run
form needs a person or UI automation and is not checked here.

    python3 rust/scripts/own-install-launch.py --binary rust/target/debug/pp-desktop \\
        --stage /tmp/pp-stage --data /tmp/pp-own-install
"""
import argparse
import json
import os
import pathlib
import subprocess
import sys

MARKER = '.pp-rust-owned.json'
SHARE_FILE = 'share-on-network.json'
PROOF_TRUE = ('tracked_idle', 'gateway_idle', 'storage_released', 'gateway_stopped')


def launch(binary, stage, data, seconds):
    result = subprocess.run(
        [str(binary), '--dev-stage', str(stage), '--data', str(data),
         '--test-exit-seconds', str(seconds)],
        env={**os.environ, 'PP_DESKTOP_REBUILD': '1'},
        capture_output=True, text=True, timeout=seconds + 180,
    )
    sys.stderr.write(result.stderr)
    lines = {}
    for line in result.stdout.splitlines():
        try:
            value = json.loads(line)
        except ValueError:
            continue
        if isinstance(value, dict):
            lines.update(value)
    if result.returncode != 0:
        raise SystemExit(f'pp-desktop exited {result.returncode}')
    window = lines.get('native_window') or {}
    if not (window.get('close_hid') and window.get('show_visible')):
        raise SystemExit(f'the window did not hide to the tray and show again: {window}')
    if lines.get('errors') != [] or not all(lines.get(key) is True for key in PROOF_TRUE):
        raise SystemExit(f'shutdown proof not clean: {lines}')
    marker = data / MARKER
    if not marker.is_file():
        raise SystemExit('no ownership marker in the data directory')
    if (data / SHARE_FILE).exists():
        raise SystemExit('Share on network saved a choice nobody made')
    return marker.read_bytes()


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--binary', type=pathlib.Path, required=True)
    parser.add_argument('--stage', type=pathlib.Path, required=True)
    parser.add_argument('--data', type=pathlib.Path, required=True)
    parser.add_argument('--seconds', type=int, default=20)
    args = parser.parse_args()
    if args.data.exists() and any(args.data.iterdir()):
        parser.error('--data must be a new or empty directory')
    args.data.mkdir(parents=True, exist_ok=True)
    first = launch(args.binary, args.stage, args.data, args.seconds)
    second = launch(args.binary, args.stage, args.data, args.seconds)
    if first != second:
        raise SystemExit('the second launch found another library')
    print(json.dumps({'own_install_launches': 2, 'same_marker': True, 'share_file': False}))


if __name__ == '__main__':
    main()
