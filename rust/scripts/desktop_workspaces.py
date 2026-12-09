"""The web workspaces the desktop ships, shared by the manifest builder and the bundle checker."""

import json
import pathlib

# The workspace builds the desktop measures and ships. stage-desktop.py copies these paths.
# The Rust runtime serves them as static files; no Node backend or workspace package ships.
ARTIFACTS = {'frontend': 'apps/web/dist'}
# The replacement UI's static build. stage-desktop.py ships it when it was built.
REPLACEMENT_UI = 'apps/ui/dist'


def shipped_workspaces(web):
    """The workspace directories under web that hold a measured build."""
    return {web.joinpath(*pathlib.PurePosixPath(path).parts[:2]) for path in ARTIFACTS.values()}


def workspace_parents(web):
    """The directories that the workspace patterns in web/package.json name, such as web/apps."""
    parents = set()
    for pattern in json.loads((web / 'package.json').read_text()).get('workspaces', []):
        parent = pattern.removesuffix('/*')
        if not pattern.endswith('/*') or '*' in parent:
            raise ValueError('Unsupported workspace pattern: ' + pattern)
        parents.add(web / parent)
    return parents
