import os
import shutil
import stat
import sys


def is_junction(path):
    """A Windows junction. npm makes workspace links as junctions on Windows,
    and pathlib's is_symlink() is false for one (Path.is_junction() needs
    Python 3.12)."""
    if os.name != 'nt':
        return False
    try:
        return os.lstat(path).st_reparse_tag == stat.IO_REPARSE_TAG_MOUNT_POINT
    except FileNotFoundError:
        return False


def link_text(path):
    """The link's target relative to its directory. A junction stores an
    absolute target, so it is resolved and made relative; the stage then
    holds relative links that build-desktop-manifest.py records as they are."""
    if is_junction(path):
        return os.path.relpath(os.path.realpath(path), path.parent)
    return os.readlink(path)


def link_directory(link, target):
    """Create link pointing at the relative directory target. On Windows a
    directory symlink needs Developer Mode or an elevated prompt; without
    either it becomes a junction to the same directory (GRE-1680)."""
    if sys.platform != 'win32':
        link.symlink_to(target)
        return
    try:
        link.symlink_to(target, target_is_directory=True)
    except OSError:
        import _winapi
        _winapi.CreateJunction(os.path.normpath(link.parent / target), str(link))


def stage_locked_dependencies(source, web, lock):
    """Copy the lockfile's production packages from source into the staged web tree.

    Run this after the desktop artifacts are staged. A workspace link is staged
    only when its target is already in the stage, so a workspace the desktop
    bundle does not ship (such as apps/ui) leaves no dangling link. Returns the
    skipped link names.
    """
    skipped = []
    for name, package in lock['packages'].items():
        if 'node_modules/' not in name or package.get('dev'):
            continue
        original = source / name
        target = web / name
        if original.is_symlink() or is_junction(original):
            link = link_text(original)
            if package.get('link') and not os.path.exists(os.path.normpath(target.parent / link)):
                skipped.append(name)
                continue
            target.parent.mkdir(parents=True, exist_ok=True)
            link_directory(target, link)
        elif original.is_dir() and not target.exists():
            shutil.copytree(original, target, symlinks=True, ignore=shutil.ignore_patterns('node_modules'))
        elif not original.exists() and not package.get('optional'):
            raise ValueError('Locked runtime dependency missing: '+name)
    return skipped
