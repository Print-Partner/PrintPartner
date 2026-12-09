#!/usr/bin/env python3
"""Check an unsigned Print Partner.app against its measured stage.

The desktop runtime is Rust only. The app holds one native executable,
MacOS/<CFBundleExecutable>, and Resources/desktop-runtime with the static web
builds and release.json. No Node, node_modules or native addon ships.
"""
import argparse
import hashlib
import importlib.util
import json
import os
import pathlib
import plistlib
import re
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

from desktop_workspaces import ARTIFACTS, REPLACEMENT_UI

WEB = 'Resources/desktop-runtime/web'
COMMUNITY_MANIFESTS = 'dist/manifests'
FLOOR = (13, 5, 0)
SCRIPTS = pathlib.Path(__file__).resolve().parent




def require(condition, message):
    if not condition:
        raise ValueError(message)


def digest(path):
    with path.open('rb') as stream:
        return hashlib.file_digest(stream, 'sha256').hexdigest()


def relative_path(value):
    require(isinstance(value, str) and value and '\\' not in value, 'Invalid inventory path')
    path = pathlib.PurePosixPath(value)
    require(not path.is_absolute() and all(part not in ('', '.', '..') for part in value.split('/')),
            'Inventory path must be canonical and relative: '+value)
    return value


def contained(root, path):
    resolved = path.resolve(strict=True)
    require(resolved.is_relative_to(root), 'Resource escapes Contents: '+str(path))
    return resolved


def measured_files(root, directory):
    result = {}
    for path in sorted(directory.rglob('*')):
        contained(root, path)
        if path.is_file():
            result[path.relative_to(directory).as_posix()] = digest(path)
    require(result, 'Empty artifact: '+str(directory))
    return result


def hash_map(value):
    require(isinstance(value, dict) and value, 'Empty or malformed hash inventory')
    for name, checksum in value.items():
        relative_path(name)
        require(isinstance(checksum, str) and re.fullmatch('[0-9a-f]{64}', checksum), 'Invalid SHA-256')




def verify_resources(root, manifest, arch):
    require(manifest.get('schema') == 1, 'Unsupported manifest schema')
    require(re.fullmatch('[0-9a-f]{40}', manifest.get('commit', '')), 'Invalid manifest commit')
    require(manifest.get('web_path') == WEB, 'Invalid installed web root')
    runtime_version = manifest.get('runtime_version')
    require(isinstance(runtime_version, str) and runtime_version.endswith('-web'), 'Invalid runtime version')
    version = runtime_version.removesuffix('-web')
    web = root / WEB
    contained(root, web)
    require(not os.path.lexists(root / 'MacOS/printpartner-node'), 'The retired Node runtime is installed')
    require(not [path for path in web.rglob('*') if path.name == 'node_modules'], 'node_modules is installed')
    for key, suffix in ARTIFACTS.items():
        hash_map(manifest.get(key))
        require(measured_files(root, web / suffix) == manifest[key], 'Changed or missing '+key+' inventory')
    # The replacement UI and community manifests ship only when the stage
    # measured them, and then byte for byte.
    optional = {'replacement_frontend': REPLACEMENT_UI, 'community_manifests': COMMUNITY_MANIFESTS}
    for key, suffix in optional.items():
        measured = manifest.get(key) or {}
        if measured or os.path.lexists(web / suffix):
            require(measured_files(root, web / suffix) == measured, 'Changed or missing '+key+' inventory')
    package = json.loads(contained(root, web / 'package.json').read_text())
    require(package.get('version') == version, 'Installed package version mismatch')
    release = json.loads(contained(root, root / 'Resources/desktop-runtime/release.json').read_text())
    expected = {'runtime_version': runtime_version, 'commit': manifest['commit'], 'web': WEB, 'os': 'macos',
                'arch': {'arm64': 'aarch64', 'x86_64': 'x86_64'}[arch]}
    require(release == expected, 'Installed release identity mismatch')
    desktop = json.loads((web / ARTIFACTS['frontend'] / 'desktop-build.json').read_text())
    require(desktop == {'mode': 'desktop', 'version': version, 'service_worker': False},
            'Installed frontend is not the desktop build')
    return {'artifact_files': {key: len(manifest[key]) for key in ARTIFACTS},
            **{key: len(manifest.get(key) or {}) for key in optional}}


def version(value):
    require(isinstance(value, str) and re.fullmatch(r'\d+\.\d+(?:\.\d+)?', value), 'Malformed deployment target')
    parts = tuple(int(part) for part in value.split('.'))
    return parts + (0,) * (3 - len(parts))


def load_commands(output):
    blocks = re.split(r'(?m)^Load command \d+\s*$', output)
    commands = []
    for block in blocks[1:]:
        names = re.findall(r'(?m)^\s*cmd (LC_\w+)\s*$', block)
        require(len(names) == 1, 'Malformed otool load command')
        name = names[0]
        wanted = {'LC_BUILD_VERSION': {'platform', 'minos'}, 'LC_VERSION_MIN_MACOSX': {'version'},
                  'LC_RPATH': {'path'}, 'LC_ID_DYLIB': {'name'}}.get(name, set())
        fields = {}
        for line in block.splitlines():
            parts = line.strip().split(maxsplit=1)
            if len(parts) == 2 and parts[0] in wanted:
                require(parts[0] not in fields, 'Duplicate otool field')
                fields[parts[0]] = parts[1]
        commands.append((name, fields))
    require(commands, 'Missing otool load commands')
    return commands


def deployment_target(output):
    targets = []
    for command, fields in load_commands(output):
        if command == 'LC_BUILD_VERSION':
            require(fields.get('platform') in ('1', 'macos', 'MACOS'), 'Mach-O targets a non-macOS platform')
            targets.append(version(fields.get('minos')))
        elif command == 'LC_VERSION_MIN_MACOSX':
            targets.append(version(fields.get('version')))
        elif command.startswith('LC_VERSION_MIN_'):
            raise ValueError('Mach-O targets a non-macOS platform')
    require(len(targets) == 1, 'Missing or ambiguous macOS deployment target')
    require((10, 0, 0) <= targets[0] <= FLOOR, 'Mach-O deployment target exceeds macOS 13.5')
    return '.'.join(map(str, targets[0]))


def architecture(output, expected):
    require(output.split() == [expected], 'Incorrect Mach-O architecture: '+output)


def bundle_info(info):
    require(info.get('LSMinimumSystemVersion') == '13.5', 'Info.plist must promise macOS 13.5')
    require(info.get('CFBundleIdentifier') == 'com.poitee.printpartner', 'Bundle identifier changed')
    executable = relative_path(info.get('CFBundleExecutable'))
    require('/' not in executable, 'Main executable must be in MacOS')
    return executable


def linked_libraries(output):
    lines = output.splitlines()
    require(lines and lines[0].endswith(':'), 'Malformed otool library header')
    result = []
    for line in lines[1:]:
        match = re.fullmatch(r'\s+(.+) \(compatibility version [^,]+, current version [^)]+\)', line)
        require(match is not None, 'Malformed otool library record')
        result.append(match[1])
    return result


def command(*args, **kwargs):
    return subprocess.check_output(args, text=True, **kwargs).strip()


def verify_macho(root, arch, executable, receipt):
    """Prove the main executable is the app's only Mach-O and loads only macOS system libraries."""
    records, sysroot = {}, set()
    receipt['mach_o'] = records
    receipt['sysroot_libraries'] = []
    main = root / 'MacOS' / executable
    require(main.is_file() and os.access(main, os.X_OK), 'Main executable missing')
    images = []
    for path in sorted(p for p in root.rglob('*') if p.is_file() and not p.is_symlink()):
        description = command('/usr/bin/file', '-b', str(path))
        if 'Mach-O' not in description:
            require(path.suffix not in ('.node', '.dylib') and path != main,
                    'Expected native file is not Mach-O: '+str(path))
            continue
        images.append(path)
        name = path.relative_to(root).as_posix()
        observed_arch = command('/usr/bin/lipo', '-archs', str(path))
        records[name] = {'architecture': observed_arch, 'sha256': digest(path), 'file': description}
    require(images == [main], 'Unmeasured native code in app: '+', '.join(sorted(records)))
    record = records['MacOS/'+executable]
    architecture(record['architecture'], arch)
    output = command('/usr/bin/otool', '-l', str(main))
    record['load_commands'] = output
    record['minimum_macos'] = deployment_target(output)
    rpaths = []
    for cmd, fields in load_commands(output):
        require(cmd != 'LC_ID_DYLIB', 'Main executable carries a dylib identity')
        if cmd == 'LC_RPATH':
            match = re.fullmatch(r'(.+) \(offset \d+\)', fields.get('path', ''))
            require(match is not None, 'Malformed LC_RPATH')
            rpaths.append(match[1])

    def system_library(path):
        value = str(path)
        return ((value in ('/usr/lib', '/System/Library') or value.startswith(('/usr/lib/', '/System/Library/')))
                and '\\' not in value
                and all(part not in ('', '.', '..') for part in value[1:].split('/')))

    def expand(value):
        for prefix in ('@loader_path', '@executable_path'):
            if value == prefix:
                return main.parent
            if value.startswith(prefix+'/'):
                return main.parent / value.removeprefix(prefix+'/')
        require(value.startswith('/'), 'Unresolved dyld path: '+value)
        require('\\' not in value and all(part not in ('', '.', '..') for part in value[1:].split('/')),
                'Noncanonical dyld path: '+value)
        return pathlib.Path(value)

    search = []
    for value in rpaths:
        base = expand(value)
        if not system_library(base):
            base = base.resolve()
            require(base.is_relative_to(root), 'LC_RPATH escapes Contents')
        if base not in search:
            search.append(base)
    record['rpaths'] = [str(base) for base in search]
    record['libraries'] = linked_libraries(command('/usr/bin/otool', '-L', str(main)))
    record['resolved_libraries'] = {}
    for library in record['libraries']:
        if library.startswith('@rpath/'):
            suffix = relative_path(library.removeprefix('@rpath/'))
            choices = [base / suffix for base in search]
        else:
            choices = [expand(library)]
        target = None
        for choice in choices:
            if system_library(choice):
                target = choice
                break
            # Only system libraries load: the app ships no other native code.
            require(choice.is_relative_to(root) and choice.resolve().is_relative_to(root),
                    'Native dependency escapes Contents: '+library)
            require(not choice.resolve().exists(), 'Native dependency is not Mach-O: '+library)
        require(target is not None, 'Unbundled native dependency in '+str(main)+': '+library)
        sysroot.add(str(target))
        record['resolved_libraries'][library] = str(target)
    receipt['sysroot_libraries'] = sorted(sysroot)
    return {'mach_o': records, 'sysroot_libraries': sorted(sysroot)}


def verify(app, manifest_path, arch, receipt):
    require(sys.platform == 'darwin', 'Real bundle verification requires macOS; use --self-test on Linux')
    root = (app / 'Contents').resolve(strict=True)
    with (root / 'Info.plist').open('rb') as stream:
        info = plistlib.load(stream)
    receipt['info_plist'] = {key: info.get(key) for key in
                            ('LSMinimumSystemVersion', 'CFBundleIdentifier', 'CFBundleExecutable')}
    executable = bundle_info(info)
    manifest = json.loads(manifest_path.read_text())
    receipt['manifest_sha256'] = digest(manifest_path)
    for path in root.rglob('*'):
        if path.is_symlink():
            require(not pathlib.Path(os.readlink(path)).is_absolute(), 'Absolute installed alias')
            contained(root, path)
    resources = verify_resources(root, manifest, arch)
    receipt['resources'] = resources
    native = verify_macho(root, arch, executable, receipt)
    return {'proof_class': 'unsigned_macos_bundle', 'app': str(app.resolve()), 'architecture': arch,
            'manifest_sha256': digest(manifest_path), 'minimum_macos': '13.5', 'resources': resources,
            **native, 'signed_release': False, 'native_launch': False, 'rendered_ui': False}


class ParserTests(unittest.TestCase):
    def test_main_executable_loads_only_system_libraries(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary).resolve()
            main = root / 'MacOS/pp-desktop'
            main.parent.mkdir(parents=True)
            main.write_bytes(b'pp-desktop')
            main.chmod(0o755)
            framework = '/System/Library/Frameworks/WebKit.framework/Versions/A/WebKit'
            dependencies = {main: framework}
            paths = {}
            base = 'binary:\nLoad command 0\n cmd LC_BUILD_VERSION\n platform 1\n minos 13.5\n'

            def tool(*args, **kwargs):
                image = pathlib.Path(args[-1])
                if args[0] == '/usr/bin/file':
                    return 'Mach-O 64-bit arm64'
                if args[0] == '/usr/bin/lipo':
                    return 'arm64'
                if args[1] == '-l':
                    value = paths.get(image)
                    return base + ('Load command 1\n cmd LC_RPATH\n path '+value+' (offset 12)\n' if value else '')
                if args[1] == '-L':
                    value = dependencies.get(image, '/usr/lib/libSystem.B.dylib')
                    return str(image)+':\n\t'+value+' (compatibility version 1.0.0, current version 1.0.0)'
                raise AssertionError(args)

            original_resolve = pathlib.Path.resolve

            def resolve(path, *args, **kwargs):
                if str(path) == framework:
                    return pathlib.Path('/outside/synthetic-system-indirection/WebKit')
                return original_resolve(path, *args, **kwargs)

            with patch(__name__+'.command', side_effect=tool), patch.object(pathlib.Path, 'resolve', resolve):
                report = verify_macho(root, 'arm64', 'pp-desktop', {})
                self.assertIn(framework, report['sysroot_libraries'])
                self.assertEqual(report['mach_o']['MacOS/pp-desktop']['resolved_libraries'][framework], framework)
                with patch.object(pathlib.Path, 'exists', side_effect=AssertionError('Cache-only name touched disk')):
                    verify_macho(root, 'arm64', 'pp-desktop', {})
                paths[main] = '/System/Library/Frameworks/WebKit.framework/Versions/A'
                dependencies[main] = '@rpath/WebKit'
                verify_macho(root, 'arm64', 'pp-desktop', {})
                paths[main] = '/usr/lib'
                dependencies[main] = '@rpath/libSystem.B.dylib'
                verify_macho(root, 'arm64', 'pp-desktop', {})
                paths.clear()
                for library in ['/usr/local/lib/libcustom.dylib', '/System/Library-lookalike/libcustom.dylib',
                                '/Library/Frameworks/Custom.framework/Custom', '/private/tmp/libcustom.dylib',
                                '/Users/fixture/libcustom.dylib', '/System/Volumes/unproven/libcustom.dylib',
                                '/System/Library/../../tmp/libcustom.dylib', '/usr/lib/../../tmp/libcustom.dylib',
                                '/System//Library/Frameworks/WebKit.framework/Versions/A/WebKit',
                                '/System/Library/./Frameworks/WebKit.framework/Versions/A/WebKit',
                                '//System/Library/Frameworks/WebKit.framework/Versions/A/WebKit',
                                '/usr/lib\\libcustom.dylib', '@unknown/libcustom.dylib', 'libcustom.dylib',
                                '@rpath/libcustom.dylib']:
                    dependencies[main] = library
                    with self.subTest(library=library), self.assertRaises(ValueError):
                        verify_macho(root, 'arm64', 'pp-desktop', {})
                dependencies[main] = '@rpath/WebKit'
                for rpath in ['/usr/local/lib', '/System/Library-lookalike', '/private/tmp',
                              '/System/Library/../../tmp', '/System//Library/Frameworks']:
                    paths[main] = rpath
                    with self.subTest(rpath=rpath), self.assertRaises(ValueError):
                        verify_macho(root, 'arm64', 'pp-desktop', {})
                paths[main] = '/System/Library/Frameworks/WebKit.framework/Versions/A'
                dependencies[main] = '@rpath/../../../../../tmp/libcustom.dylib'
                with self.assertRaises(ValueError):
                    verify_macho(root, 'arm64', 'pp-desktop', {})
                paths.clear()
                alias = root / 'Frameworks/user-alias.dylib'
                alias.parent.mkdir()
                alias.symlink_to('/usr/lib/libSystem.B.dylib')
                dependencies[main] = '@executable_path/../Frameworks/user-alias.dylib'
                with self.assertRaisesRegex(ValueError, 'Native dependency escapes Contents'):
                    verify_macho(root, 'arm64', 'pp-desktop', {})
                alias.unlink()
                dependencies[main] = framework
                for extra in ('MacOS/printpartner-node', 'Frameworks/addon.node'):
                    image = root / extra
                    image.write_bytes(b'native')
                    with self.subTest(extra=extra), self.assertRaisesRegex(ValueError, 'Unmeasured native code'):
                        verify_macho(root, 'arm64', 'pp-desktop', {})
                    image.unlink()
                verify_macho(root, 'arm64', 'pp-desktop', {})

    def test_architecture_and_plist_controls(self):
        architecture('arm64', 'arm64')
        architecture('x86_64', 'x86_64')
        for output in ['', 'x86_64', 'arm64 x86_64', 'arm64e']:
            with self.subTest(output=output), self.assertRaises(ValueError):
                architecture(output, 'arm64')
        info = {'LSMinimumSystemVersion': '13.5', 'CFBundleIdentifier': 'com.poitee.printpartner',
                'CFBundleExecutable': 'pp-desktop'}
        self.assertEqual(bundle_info(info), 'pp-desktop')
        for key, value in [('LSMinimumSystemVersion', '14.0'), ('LSMinimumSystemVersion', None),
                           ('CFBundleIdentifier', 'wrong'), ('CFBundleExecutable', '../escape')]:
            with self.subTest(key=key, value=value), self.assertRaises(ValueError):
                bundle_info({**info, key: value})

    def test_deployment_controls(self):
        modern = 'binary:\nLoad command 0\n      cmd LC_BUILD_VERSION\n  cmdsize 32\n platform 1\n    minos 13.5\n      sdk 26.0\n   ntools 0\n'
        legacy = 'binary:\nLoad command 0\n cmd LC_VERSION_MIN_MACOSX\n cmdsize 16\n version 11.0\n sdk 26.0\n'
        self.assertEqual(deployment_target(modern), '13.5.0')
        self.assertEqual(deployment_target(legacy), '11.0.0')
        sections = 'binary:\nLoad command 0\n cmd LC_SEGMENT_64\n sectname __text\n segname __TEXT\n sectname __stubs\n segname __TEXT\n'
        self.assertEqual(deployment_target(sections + modern.replace('Load command 0', 'Load command 1')), '13.5.0')
        for bad in ['', modern.replace('13.5', '14.0'), modern.replace('platform 1', 'platform 2'),
                    modern.replace('minos 13.5', 'minos unknown'), modern.replace('minos 13.5', ''),
                    modern + legacy, legacy.replace('LC_VERSION_MIN_MACOSX', 'LC_VERSION_MIN_IPHONEOS'),
                    modern.replace('sdk 26.0', 'minos 13.0')]:
            with self.subTest(output=bad), self.assertRaises(ValueError):
                deployment_target(bad)

    def test_library_controls(self):
        output = 'binary:\n\t/usr/lib/libSystem.B.dylib (compatibility version 1.0.0, current version 1351.0.0)'
        self.assertEqual(linked_libraries(output), ['/usr/lib/libSystem.B.dylib'])
        for bad in ['', 'binary\n', 'binary:\n bad library', output+'\nmalformed']:
            with self.subTest(output=bad), self.assertRaises(ValueError):
                linked_libraries(bad)

    def macos_stage(self, root, replacement_ui=False):
        """Run stage-desktop.py as it runs on an arm64 Mac, and load the assembly helper."""
        source = root / 'source'
        for name, text in {
                'package.json': json.dumps({'version': '3.3.0', 'workspaces': ['apps/*', 'packages/*']}),
                'apps/web/dist/index.html': '<!doctype html>',
                'apps/web/dist/desktop-build.json': json.dumps(
                    {'mode': 'desktop', 'version': '3.3.0', 'service_worker': False}),
                # A source checkout also holds the Node server and node_modules; the stage ships neither.
                'apps/server/dist/current/desktop.js': '',
                'node_modules/left-pad/index.js': '',
                **({'apps/ui/dist/index.html': '<!doctype html>'} if replacement_ui else {})}.items():
            (source / name).parent.mkdir(parents=True, exist_ok=True)
            (source / name).write_text(text)
        stage = root / 'desktop-stage'
        shim = ('import platform,runpy,sys;sys.platform="darwin";platform.machine=lambda:"arm64";'
                'sys.argv=sys.argv[1:];sys.path.insert(0,sys.argv[0].rpartition("/")[0]);'
                'runpy.run_path(sys.argv[0],run_name="__main__")')
        subprocess.run([sys.executable, '-c', shim, str(SCRIPTS / 'stage-desktop.py'),
                        '--web', str(source), '--output', str(stage), '--commit', 'a'*40],
                       check=True, capture_output=True)
        spec = importlib.util.spec_from_file_location('macos_assembly', SCRIPTS / 'assemble-macos-resources.py')
        assembly = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(assembly)
        return stage, json.loads((stage / 'bundle-manifest.json').read_text()), assembly

    def fresh_app(self, root):
        contents = root / 'app/Print Partner.app/Contents'
        (contents / 'Resources').mkdir(parents=True)
        main = contents / 'MacOS/pp-desktop'
        main.parent.mkdir()
        main.write_bytes(b'pp-desktop')
        main.chmod(0o755)
        (contents / 'Info.plist').write_bytes(plistlib.dumps({
            'CFBundleIdentifier': 'com.poitee.printpartner', 'CFBundlePackageType': 'APPL',
            'LSMinimumSystemVersion': '13.5', 'CFBundleShortVersionString': '3.3.0',
            'CFBundleExecutable': 'pp-desktop'}))
        return contents.parent

    def test_assembled_app_holds_only_the_measured_static_runtime(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary).resolve()
            stage, manifest, assembly = self.macos_stage(root)
            self.assertEqual(sorted(path.name for path in stage.iterdir()),
                             ['Resources', 'bundle-config.json', 'bundle-manifest.json'])
            completed = assembly.completed_stage(stage)
            self.assertEqual(completed.architecture, 'arm64')
            self.assertEqual(set(completed.runtime_files) - {name for name in completed.runtime_files
                                                              if name.startswith(WEB+'/apps/web/dist/')},
                             {'Resources/desktop-runtime/release.json', WEB+'/package.json'})
            app = self.fresh_app(root)
            report = assembly.assemble(stage, app)
            self.assertEqual(report['runtime_files'], len(completed.runtime_files))
            contents = app / 'Contents'
            self.assertEqual(verify_resources(contents, manifest, 'arm64')['artifact_files'],
                             {'frontend': len(manifest['frontend'])})
            self.assertEqual(sorted(path.name for path in (contents / 'MacOS').iterdir()), ['pp-desktop'])
            # A second assembly into the same app refuses to overwrite its runtime.
            with self.assertRaisesRegex(ValueError, 'Runtime destination must be absent'):
                assembly.assemble(stage, app)

    def test_stage_and_app_reject_the_retired_node_runtime(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary).resolve()
            stage, manifest, assembly = self.macos_stage(root)
            (stage / 'MacOS').mkdir()
            (stage / 'MacOS/printpartner-node').write_bytes(b'node')
            with self.assertRaisesRegex(ValueError, 'Expected a completed macOS stage'):
                assembly.completed_stage(stage)
            (stage / 'MacOS/printpartner-node').unlink()
            (stage / 'MacOS').rmdir()
            modules = stage / WEB / 'node_modules/better-sqlite3'
            modules.mkdir(parents=True)
            (modules / 'index.js').write_text('')
            with self.assertRaisesRegex(ValueError, 'node_modules is installed'):
                assembly.completed_stage(stage)
            (modules / 'index.js').unlink()
            modules.rmdir()
            modules.parent.rmdir()
            app = self.fresh_app(root)
            node = app / 'Contents/MacOS/printpartner-node'
            node.write_bytes(b'node')
            with self.assertRaisesRegex(ValueError, 'MacOS must hold only the main executable'):
                assembly.assemble(stage, app)
            node.unlink()
            (app / 'Contents/Frameworks').mkdir()
            with self.assertRaisesRegex(ValueError, 'Unexpected Frameworks'):
                assembly.assemble(stage, app)
            (app / 'Contents/Frameworks').rmdir()
            assembly.assemble(stage, app)
            node.write_bytes(b'node')
            with self.assertRaisesRegex(ValueError, 'retired Node runtime'):
                verify_resources(app / 'Contents', manifest, 'arm64')

    def test_stage_rejects_changed_extra_or_unmeasured_files(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary).resolve()
            stage, manifest, assembly = self.macos_stage(root)
            extra = stage / WEB / 'apps/server/dist/current/desktop.js'
            extra.parent.mkdir(parents=True)
            extra.write_text('')
            with self.assertRaisesRegex(ValueError, 'Runtime tree differs'):
                assembly.completed_stage(stage)
            extra.unlink()
            page = stage / WEB / 'apps/web/dist/index.html'
            original = page.read_bytes()
            page.write_text('changed')
            with self.assertRaisesRegex(ValueError, 'frontend inventory'):
                assembly.completed_stage(stage)
            page.write_bytes(original)
            for key in ['frontend', 'commit', 'web_path', 'runtime_version']:
                broken = json.loads(json.dumps(manifest))
                if key == 'frontend':
                    broken[key].pop(next(iter(broken[key])))
                else:
                    broken[key] = 'changed'
                with self.subTest(changed=key), self.assertRaises(ValueError):
                    verify_resources(stage, broken, 'arm64')
            release = stage / 'Resources/desktop-runtime/release.json'
            identity = json.loads(release.read_text())
            release.write_text(json.dumps({**identity, 'node': 'MacOS/printpartner-node'}))
            with self.assertRaisesRegex(ValueError, 'release identity'):
                verify_resources(stage, manifest, 'arm64')
            release.write_text(json.dumps(identity))
            verify_resources(stage, manifest, 'arm64')
            with self.assertRaisesRegex(ValueError, 'release identity'):
                verify_resources(stage, manifest, 'x86_64')

    def test_replacement_ui_passes_only_when_measured_byte_for_byte(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = pathlib.Path(temporary).resolve()
            stage, manifest, assembly = self.macos_stage(root, replacement_ui=True)
            self.assertIn('index.html', manifest['replacement_frontend'])
            self.assertIn(WEB+'/'+REPLACEMENT_UI+'/index.html', assembly.completed_stage(stage).runtime_files)
            page = stage / WEB / REPLACEMENT_UI / 'index.html'
            page.write_text('changed')
            with self.assertRaisesRegex(ValueError, 'replacement_frontend'):
                verify_resources(stage, manifest, 'arm64')
            unmeasured = {**manifest, 'replacement_frontend': {}}
            with self.assertRaisesRegex(ValueError, 'replacement_frontend'):
                verify_resources(stage, unmeasured, 'arm64')

    def test_completed_stage_accepts_symlinked_temporary_parent(self):
        with tempfile.TemporaryDirectory() as temporary:
            parent = pathlib.Path(temporary).resolve()
            private_tmp = parent / 'private/tmp'
            private_tmp.mkdir(parents=True)
            tmp = parent / 'tmp'
            tmp.symlink_to(private_tmp, target_is_directory=True)
            stage, _, assembly = self.macos_stage(tmp)
            self.assertNotEqual(stage.absolute(), stage.resolve(strict=True))
            self.assertEqual(assembly.completed_stage(stage).root, stage.resolve(strict=True))

    def test_hash_map_controls(self):
        for bad in [None, {}, {'../escape': 'a'*64}, {'ok': 'invalid'}, {'/absolute': 'a'*64}]:
            with self.subTest(inventory=bad), self.assertRaises(ValueError):
                hash_map(bad)


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--app', type=pathlib.Path)
    parser.add_argument('--manifest', type=pathlib.Path)
    parser.add_argument('--arch', choices=['arm64', 'x86_64'])
    parser.add_argument('--receipt', type=pathlib.Path)
    parser.add_argument('--self-test', action='store_true')
    args = parser.parse_args()
    if args.self_test:
        suite = unittest.defaultTestLoader.loadTestsFromTestCase(ParserTests)
        return 0 if unittest.TextTestRunner(verbosity=2).run(suite).wasSuccessful() else 1
    if not all((args.app, args.manifest, args.arch, args.receipt)):
        parser.error('--app, --manifest, --arch, and --receipt are required')
    receipt = {'status': 'failed', 'app': str(args.app), 'architecture': args.arch}
    try:
        receipt.update(verify(args.app, args.manifest, args.arch, receipt))
        receipt['status'] = 'passed'
    except Exception as error:
        receipt['error'] = str(error)
    args.receipt.parent.mkdir(parents=True, exist_ok=True)
    args.receipt.write_text(json.dumps(receipt, indent=2, sort_keys=True)+'\n')
    print(json.dumps(receipt, sort_keys=True))
    return 0 if receipt['status'] == 'passed' else 1


if __name__ == '__main__':
    sys.exit(main())
