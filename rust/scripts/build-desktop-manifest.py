import argparse
import hashlib
import json
import pathlib
import re
import os
import shutil
import stat
import subprocess
import sys

from desktop_workspaces import ARTIFACTS, shipped_workspaces, workspace_parents

parser = argparse.ArgumentParser()
parser.add_argument('--web', type=pathlib.Path)
parser.add_argument('--node', type=pathlib.Path)
parser.add_argument('--output', type=pathlib.Path, required=True)
parser.add_argument('--commit')
parser.add_argument('--package-root', type=pathlib.Path)
parser.add_argument('--compile-only', action='store_true',
                    help='write an input for desktop compile and unit tests that release verification rejects')
args = parser.parse_args()
if args.compile_only:
    if any(value is not None for value in (args.web, args.node, args.commit, args.package_root)):
        parser.error('--compile-only takes only --output')
    args.output.parent.mkdir(parents=True, exist_ok=True)
    # The compatibility crate embeds the file during compilation. Required
    # inventory fields are absent, so a release cannot use this input to start.
    with args.output.open('x', encoding='utf-8') as output:
        output.write(json.dumps({'compile_only': True}) + '\n')
    sys.exit(0)
if args.web is None or args.node is None or args.commit is None:
    parser.error('--web, --node and --commit are required for a measured manifest')
if not re.fullmatch(r"[0-9a-f]{40}", args.commit):
    parser.error("--commit must be a full lowercase Git commit")
web = args.web.resolve(strict=True)
package_root = (args.package_root or web).resolve(strict=True)
web_path = web.relative_to(package_root).as_posix()

SHIPPED_WORKSPACES = shipped_workspaces(web)
WORKSPACE_PARENTS = workspace_parents(web)

COMMUNITY_MANIFEST_SLUG = re.compile(r'[a-z0-9][a-z0-9._-]{0,63}')
RESERVED_COMMUNITY_MANIFEST_SLUGS = frozenset({'kit-catalog', 'registry-index'})


def digest(path):
    return hashlib.file_digest(path.open('rb'), 'sha256').hexdigest()

def inventory(root):
    root = root.resolve(strict=True)
    files = {}
    for path in sorted(root.rglob('*')):
        if path.is_file():
            if not path.resolve(strict=True).is_relative_to(root):
                raise ValueError('Artifact escapes its root')
            files[path.relative_to(root).as_posix()] = digest(path)
    if not files:
        raise ValueError('Empty artifact root')
    return files

def is_link(path):
    """A symbolic link or a Windows junction.

    npm creates workspace links as junctions on Windows. pathlib's is_symlink()
    is false for a junction, but Rust's FileType::is_symlink() is true, so
    pp-compat's release verifier counts it as a link. Both treat the two kinds
    the same way: record the link, check its target, and follow the target.
    """
    return path.is_symlink() or is_junction(path)

def is_junction(path):
    # Path.is_junction() needs Python 3.12; the Rust image's python3 is older.
    if os.name != 'nt':
        return False
    try:
        return os.lstat(path).st_reparse_tag == stat.IO_REPARSE_TAG_MOUNT_POINT
    except FileNotFoundError:
        return False

def link_target(path, target):
    """The recorded target: a relative path from the link's directory.

    A symbolic link records its own text, which must be relative because staging
    and packaging recreate the link from it. Windows stores a junction's target
    as an absolute path, so a junction records its resolved target relative to
    its directory. pp-compat resolves the recorded target from the link's
    directory and requires the link to resolve to the same place.
    """
    if is_junction(path):
        return pathlib.PurePath(os.path.relpath(target, path.parent)).as_posix()
    link = os.readlink(path)
    # A non-empty anchor also catches Windows forms that is_absolute() allows
    # and pp-compat refuses: a leading backslash, or a drive with no root.
    if pathlib.PurePath(link).anchor:
        raise ValueError('Dependency link must be relative')
    return link

def dependencies():
    roots = []
    files = {}
    links = {}
    unshipped_links = []
    pending = []
    visited = set()
    search = {web / 'node_modules', web / 'apps/node_modules', web / 'packages/node_modules'}
    ancestor = web.parent
    while ancestor.is_relative_to(package_root):
        search.add(ancestor / 'node_modules')
        if ancestor == package_root:
            break
        ancestor = ancestor.parent
    # Only shipped workspaces are resolver roots. Shipped code never resolves modules
    # from another workspace's node_modules, and a source checkout keeps tool caches
    # there, such as Vitest's apps/ui/node_modules/.vite.
    for workspace in sorted(SHIPPED_WORKSPACES):
        for directory in [workspace, workspace / 'dist', workspace / 'dist/current']:
            search.add(directory / 'node_modules')
    for directory in sorted(search):
        roots.append(directory.relative_to(package_root).as_posix())
        # The walk resolves a root, so a link here would get no link record.
        # pp-compat refuses it too. Check the entry itself before exists(),
        # which follows it, so a dangling root link is refused, not skipped.
        if is_link(directory):
            raise ValueError('Dependency root is a link')
        if not directory.exists():
            continue
        pending.append(directory)
    while pending:
        directory = pending.pop().resolve(strict=True)
        if not directory.is_relative_to(package_root):
            raise ValueError('Dependency root escapes package root')
        if directory in visited:
            continue
        visited.add(directory)
        for path in directory.iterdir():
            relative = path.relative_to(package_root).as_posix()
            if is_link(path):
                target = path.resolve(strict=True)
                if not target.is_relative_to(package_root):
                    raise ValueError('Dependency link escapes package root')
                links[relative] = link_target(path, target)
                if target.parent in WORKSPACE_PARENTS and target not in SHIPPED_WORKSPACES:
                    # A workspace link the desktop does not ship, such as
                    # node_modules/@print-partner/ui in a source checkout. Record the link
                    # but not its target, as stage_dependencies.py leaves it out of a stage.
                    unshipped_links.append(relative)
                elif target.is_file():
                    files[target.relative_to(package_root).as_posix()] = digest(target)
                elif target.is_dir():
                    pending.append(target)
                else:
                    raise ValueError('Dependency link target is not a file or directory')
            elif path.is_file():
                files[relative] = digest(path)
            elif path.is_dir():
                pending.append(path)
            else:
                raise ValueError('Dependency entry is not a file or directory')
    if not files or not roots:
        raise ValueError('Runtime dependencies unavailable')
    return {'web_path': web_path, 'roots': sorted(roots), 'files': files, 'links': links,
            'unshipped_links': sorted(unshipped_links)}


def _strip_yaml_comment(line):
    quote = None
    i = 0
    while i < len(line):
        ch = line[i]
        if quote is None:
            if ch == '#':
                return line[:i]
            if ch in ("'", '"'):
                quote = ch
        elif ch == quote:
            if quote == "'" and line[i + 1:i + 2] == "'":
                i += 1
            else:
                quote = None
        elif quote == '"' and ch == '\\':
            i += 1
        i += 1
    return line


def _parse_yaml_scalar(raw):
    value = raw.strip()
    if len(value) >= 2 and value[0] == "'" and value[-1] == "'":
        return value[1:-1].replace("''", "'")
    if len(value) >= 2 and value[0] == '"' and value[-1] == '"':
        return json.loads(value)
    if value in ('null', 'Null', 'NULL', '~', ''):
        return None
    if value in ('true', 'True', 'TRUE'):
        return True
    if value in ('false', 'False', 'FALSE'):
        return False
    return value


def _split_yaml_kv(text):
    if ':' not in text:
        raise ValueError(f'Unsupported registry index YAML line: {text!r}')
    key, rest = text.split(':', 1)
    if rest and not rest[0].isspace():
        raise ValueError(f'Unsupported registry index YAML line: {text!r}')
    return key.strip(), _parse_yaml_scalar(rest)


def _parse_registry_entries(raw):
    try:
        import yaml  # type: ignore[import-not-found]
    except ModuleNotFoundError:
        yaml = None
    if yaml is not None:
        doc = yaml.safe_load(raw)
        if not isinstance(doc, dict) or not isinstance(doc.get('entries'), list):
            raise ValueError('Manifest registry must contain an entries list')
        return doc['entries']
    return _parse_registry_entries_stdlib(raw)


def _parse_registry_entries_stdlib(raw):
    lines = [
        line
        for line in (_strip_yaml_comment(x).rstrip() for x in raw.splitlines())
        if line.strip()
    ]
    entries, in_entries, item_indent, current = [], False, None, None
    for line in lines:
        indent = len(line) - len(line.lstrip(' '))
        stripped = line.lstrip(' ')
        if not in_entries:
            if stripped == 'entries: []':
                return []
            if stripped == 'entries:':
                in_entries = True
                continue
            raise ValueError(f'Unsupported registry index YAML line: {stripped!r}')
        if stripped.startswith('- ') or stripped == '-':
            if item_indent is None:
                item_indent = indent
            elif indent != item_indent:
                raise ValueError(f'Unexpected registry indentation: {line!r}')
            current = {}
            entries.append(current)
            rest = stripped[1:].strip()
            if rest:
                k, v = _split_yaml_kv(rest)
                current[k] = v
        elif current is not None and indent > item_indent:
            k, v = _split_yaml_kv(stripped)
            current[k] = v
        else:
            raise ValueError(f'Unsupported registry index YAML line: {line!r}')
    if not in_entries:
        raise ValueError('Manifest registry must contain an entries list')
    return entries


def _find_canonical_manifests_root():
    for candidate in dict.fromkeys((package_root / 'manifests', web.parent / 'manifests')):
        if is_link(candidate):
            raise ValueError('Manifests root cannot be a link')
        if (candidate / 'registry' / 'index.yaml').is_file():
            return candidate
    return None


def _ensure_regular_tree_file(root, relative):
    parts = pathlib.PurePosixPath(relative.replace('\\', '/')).parts
    if not parts or pathlib.PurePath(relative).anchor or any(p in ('', '.', '..') for p in parts):
        raise ValueError(f'Community manifest path must be canonical and relative: {relative!r}')
    current = root
    for part in parts[:-1]:
        current = current / part
        if is_link(current):
            raise ValueError('Community manifest directory cannot contain a link')
    target = current / parts[-1]
    if is_link(target):
        raise ValueError('Community manifest file cannot be a link')
    resolved = target.resolve(strict=True)
    if not resolved.is_relative_to(root) or not resolved.is_file():
        raise ValueError('Community manifest file escapes manifests/community')
    return resolved


def _canonical_manifest_sources(manifests_root):
    registry_path = manifests_root / 'registry' / 'index.yaml'
    if is_link(registry_path):
        raise ValueError('Registry index cannot be a link')
    entries = _parse_registry_entries(registry_path.read_text(encoding='utf-8'))
    community_dir = manifests_root / 'community'
    if is_link(community_dir):
        raise ValueError('Community manifests directory cannot be a link')
    sources = {'registry-index.yaml': registry_path}
    if not entries:
        return sources
    community_root = community_dir.resolve(strict=True)
    for entry in entries:
        if not isinstance(entry, dict):
            raise ValueError('Registry entry must be a mapping')
        slug = entry.get('slug')
        manifest_file = entry.get('manifest_file')
        if (not isinstance(slug, str) or not COMMUNITY_MANIFEST_SLUG.fullmatch(slug)
                or slug in RESERVED_COMMUNITY_MANIFEST_SLUGS):
            raise ValueError(f'Invalid community manifest slug: {slug!r}')
        if f'{slug}.yaml' in sources:
            raise ValueError(f'Duplicate community manifest slug: {slug!r}')
        if not isinstance(manifest_file, str) or not manifest_file:
            raise ValueError(f'Missing manifest_file for community manifest {slug!r}')
        sources[f'{slug}.yaml'] = _ensure_regular_tree_file(community_root, manifest_file)
    return sources


def community_manifests():
    dist_dir = web / 'dist'
    staged = dist_dir / 'manifests'
    if is_link(dist_dir) or is_link(staged):
        raise ValueError('Community manifests stage directory cannot be a link')
    manifests_root = _find_canonical_manifests_root()
    if manifests_root is None:
        if not staged.exists():
            return {}
        entries = list(staged.rglob('*'))
        if any(is_link(path) for path in entries):
            raise ValueError('Community manifests cannot contain a link')
        return inventory(staged) if any(path.is_file() for path in entries) else {}
    sources = _canonical_manifest_sources(manifests_root)
    staged.mkdir(parents=True, exist_ok=True)
    for existing in list(staged.iterdir()):
        if existing.name not in sources:
            if existing.is_dir() and not is_link(existing):
                shutil.rmtree(existing)
            else:
                existing.unlink()
    for name, source_path in sources.items():
        target = staged / name
        data = source_path.read_bytes()
        if is_link(target):
            target.unlink()
        if not target.is_file() or target.read_bytes() != data:
            target.write_bytes(data)
    return inventory(staged)


metadata = ['package.json', 'package-lock.json', 'apps/server/package.json',
            'packages/contracts/package.json', 'packages/domain/package.json']
# Full source installs link rust-client; the Docker partial install does not.
# Build the replacement only where its workspace dependencies are available.
replacement = web / 'apps/ui'
if ((web / 'node_modules/@print-partner/rust-client/package.json').is_file()
        and (replacement / 'package.json').is_file()):
    npm = 'npm.cmd' if os.name == 'nt' else 'npm'
    subprocess.run([npm, '--prefix', str(web), 'run', 'build', '--workspace', '@print-partner/ui'],
                   check=True, env={**os.environ, 'PATH': str(args.node.resolve().parent)
                                    + os.pathsep + os.environ.get('PATH', '')})
frontend = web / ARTIFACTS['frontend']
desktop = json.loads((frontend / 'desktop-build.json').read_text())
if desktop['mode'] != 'desktop' or desktop['service_worker'] is not False:
    raise ValueError('Expected desktop frontend build')
version = json.loads((web / 'package.json').read_text())['version']
if desktop['version'] != version:
    raise ValueError('Frontend version mismatch')
subprocess.run([sys.executable, str(pathlib.Path(__file__).with_name('precompress-spa.py')),
                str(frontend), '--boundary', str(web)], check=True, stdout=subprocess.DEVNULL)
backend = inventory(web / ARTIFACTS['backend'])
if 'desktop-resolution.js' not in backend:
    raise ValueError('Measured desktop resolution preload missing')
manifest = {
    'schema': 1,
    'runtime_version': version + '-web',
    'commit': args.commit,
    'node_version': subprocess.check_output([str(args.node), '--version'], text=True).strip(),
    'node_sha256': digest(args.node),
    'frontend': inventory(frontend),
    'replacement_frontend': inventory(replacement / 'dist') if (replacement / 'dist').exists() else {},
    'backend': backend,
    'community_manifests': community_manifests(),
    'contracts': inventory(web / ARTIFACTS['contracts']),
    'domain': inventory(web / ARTIFACTS['domain']),
    'metadata': {name: digest(web / name) for name in metadata},
    'dependencies': dependencies(),
}
encoded = (json.dumps(manifest, sort_keys=True, separators=(',', ':')) + '\n').encode()
args.output.parent.mkdir(parents=True, exist_ok=True)
args.output.write_bytes(encoded)
print(json.dumps({
    'manifest_sha256': hashlib.sha256(encoded).hexdigest(),
    'measured_files': sum(
        len(manifest[key])
        for key in (
            'frontend', 'replacement_frontend', 'backend', 'community_manifests',
            'contracts', 'domain', 'metadata',
        )
    ) + 1,
    'dependency_files': len(manifest['dependencies']['files']),
    'dependency_links': len(manifest['dependencies']['links']),
    'node_version': manifest['node_version'],
}))
