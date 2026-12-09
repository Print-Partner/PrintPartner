import argparse
import json
import pathlib
import platform
import shutil
import subprocess
import sys

from desktop_workspaces import ARTIFACTS, REPLACEMENT_UI

HOST_SYSTEMS = {'darwin': 'macos', 'linux': 'linux', 'win32': 'windows'}
HOST_ARCHES = {'x86_64': 'x86_64', 'amd64': 'x86_64', 'arm64': 'aarch64', 'aarch64': 'aarch64'}

if '--self-test' in sys.argv[1:]:
    import unittest
    suite = unittest.defaultTestLoader.discover(
        str(pathlib.Path(__file__).resolve().parent),
        pattern='test_stage_desktop.py',
    )
    raise SystemExit(0 if unittest.TextTestRunner(verbosity=2).run(suite).wasSuccessful() else 1)


parser = argparse.ArgumentParser()
parser.add_argument('--web', type=pathlib.Path, required=True)
parser.add_argument('--output', type=pathlib.Path, required=True)
parser.add_argument('--commit', required=True)
args = parser.parse_args()
source = args.web.resolve(strict=True)
stage = args.output.absolute()
if stage.exists():
    parser.error('Stage must be a new directory')

# The stage is for this host: pp-desktop refuses a release.json whose os or
# arch differs from the running build.
system = HOST_SYSTEMS.get(sys.platform)
arch = HOST_ARCHES.get(platform.machine().lower())
if not system or not arch:
    parser.error('Unsupported host for a desktop stage')
web_relative = pathlib.Path('Resources/desktop-runtime/web' if system == 'macos' else 'web')
web = stage / web_relative
# The Rust runtime serves only static files: the old UI's desktop build, the
# replacement UI when it was built (npm --prefix web run build --workspace
# @print-partner/ui), and package.json for the version. It runs no Node, so the
# stage ships no Node, backend, workspace packages or node_modules.
for path in ARTIFACTS.values():
    shutil.copytree(source / path, web / path)
replacement_ui = (source / REPLACEMENT_UI / 'index.html').is_file()
if replacement_ui:
    shutil.copytree(source / REPLACEMENT_UI, web / REPLACEMENT_UI)
shutil.copy2(source / 'package.json', web / 'package.json')
package = json.loads((web / 'package.json').read_text())
release = {'runtime_version': package['version']+'-web', 'commit': args.commit,
           'web': web_relative.as_posix(), 'os': system, 'arch': arch}
identity_path = stage / ('Resources/desktop-runtime/release.json' if system == 'macos' else 'release.json')
identity_path.write_text(json.dumps(release, sort_keys=True)+'\n')
if system == 'macos':
    native_config = json.loads((pathlib.Path(__file__).resolve().parents[1] / 'crates/pp-desktop/tauri.conf.json').read_text())
    bundle = {'resources': {},
              'macOS': {'minimumSystemVersion': native_config['bundle']['macOS']['minimumSystemVersion'],
                        'files': {}}}
else:
    bundle = {'resources': {str(stage / 'web'): 'desktop-runtime/web',
                            str(stage / 'release.json'): 'desktop-runtime/release.json'}}
bundle.update({'active': True, 'icon': [str(pathlib.Path(__file__).resolve().parents[1] / 'crates/pp-desktop/icons/icon.png')]})
(stage / 'bundle-config.json').write_text(json.dumps({'bundle': bundle}, sort_keys=True)+'\n')
manifest = stage / 'bundle-manifest.json'
subprocess.run([sys.executable, str(pathlib.Path(__file__).with_name('build-desktop-manifest.py')),
    '--web', str(web), '--package-root', str(stage), '--output', str(manifest),
    '--commit', args.commit], check=True)
print(json.dumps({'stage': str(stage), 'release': release,
                  'signed': False, 'manifest': str(manifest), 'replacement_ui': replacement_ui}))
