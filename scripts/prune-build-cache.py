#!/usr/bin/env python3
"""Maintain Cargo intermediates. Preview by default; --apply performs the cleanup."""
import argparse
from contextlib import ExitStack
import fcntl
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time

GIB = 1024**3
INTERMEDIATES = ('deps', 'build', '.fingerprint', 'incremental')
OWNER = 'muteki-worktree.json'
MANAGED_LAYOUT = 'build.build-dir="{cargo-cache-home}/muteki/worktrees/{workspace-path-hash}/build"'


def cargo_layout(workspace, cargo_args):
    options = argparse.ArgumentParser(add_help=False, allow_abbrev=False)
    options.add_argument('--target-dir')
    options.add_argument('--manifest-path')
    options.add_argument('--config', action='append', default=[])
    opts, _ = options.parse_known_args(cargo_args)
    cmd = ['cargo', 'metadata', '--no-deps', '--offline', '--format-version=1']
    if opts.manifest_path:
        cmd += ['--manifest-path', opts.manifest_path]
    for config in opts.config:
        cmd += ['--config', config]
    env = os.environ.copy()
    env.pop('CARGO_MAKEFLAGS', None)
    if opts.target_dir:
        env['CARGO_TARGET_DIR'] = opts.target_dir
    data = json.loads(subprocess.check_output(cmd, cwd=workspace, env=env))
    target = Path(data['target_directory'])
    return Path(data['workspace_root']).resolve(), target.resolve(), Path(data.get('build_directory', target)).resolve()


def git(workspace, *args):
    env = os.environ.copy()
    if any(name.startswith('GIT_') for name in env):
        for key in subprocess.check_output(['git', 'rev-parse', '--local-env-vars'], text=True).splitlines():
            env.pop(key, None)
    return subprocess.check_output(['git', '-C', workspace, *args], env=env)


def git_worktrees(workspace):
    common = Path(os.fsdecode(git(workspace, 'rev-parse', '--path-format=absolute', '--git-common-dir')).rstrip('\n')).resolve()
    trees = git(workspace, 'worktree', 'list', '--porcelain', '-z').split(b'\0')
    return common, {Path(os.fsdecode(t[9:])).resolve() for t in trees if t.startswith(b'worktree ')}


def managed(build, pool):
    return build.name == 'build' and build.is_relative_to(pool) and build == build.resolve()


def profiles(root):
    if not root or not root.is_dir() or root != root.resolve():
        return set()
    return {lock.parent.relative_to(root)
            for pattern in ('*/.cargo*lock', '*/*/.cargo*lock') for lock in root.glob(pattern)
            if lock.name in ('.cargo-lock', '.cargo-build-lock', '.cargo-artifact-lock')
            and lock == lock.resolve()}


def lock_profiles(stack, build, target, apply):
    idle = []
    busy = False
    for relative in sorted(profiles(build)):
        profile = build / relative
        may_remove = apply and any((profile / name).is_dir() for name in INTERMEDIATES)
        pairs = [(profile, '.cargo-build-lock')]
        if target is not None:
            pairs.extend((target / relative, name) for name in ('.cargo-lock', '.cargo-artifact-lock'))
        with ExitStack() as locks:
            try:
                for directory, name in pairs:
                    if not directory.exists():
                        continue
                    path = directory / name
                    if path != path.resolve():
                        raise ValueError(f'Unexpected symlink in Cargo lock path: {path}')
                    if not may_remove and not path.exists():
                        continue
                    lock = locks.enter_context(path.open('a+b' if may_remove else 'rb'))
                    fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                print('Cargo profile busy; skipped:', profile)
                busy = True
                continue
            stack.enter_context(locks.pop_all())
            idle.append(profile)
    return idle, busy


def allocated(path):
    return int(subprocess.check_output(['du', '-sk', path]).split(None, 1)[0]) * 1024


def prune_incremental(build, target, args):
    with ExitStack() as stack:
        idle, _ = lock_profiles(stack, build, target, args.apply)
        entries = []
        protected = 0
        for profile in idle:
            incremental = profile / 'incremental'
            if incremental.is_symlink() or not incremental.is_dir():
                continue
            for crate in incremental.iterdir():
                if crate.is_symlink() or not crate.is_dir():
                    continue
                size = sum(p.lstat().st_blocks * 512 for p in crate.rglob('*') if not p.is_symlink())
                if any(p.name.endswith('-working') for p in crate.iterdir()):
                    protected += size
                else:
                    entries.append((crate.stat().st_mtime, size, crate))
        total = initial = protected + sum(size for _, size, _ in entries)
        cutoff = time.time() - args.max_days * 86400
        for modified, size, crate in sorted(entries):
            if modified >= cutoff and total <= args.max_gib * GIB:
                continue
            print('Remove' if args.apply else 'Would remove', crate, f'{size/GIB:.2f} GiB')
            if args.apply:
                shutil.rmtree(crate)
            total -= size
        print(f'Idle incremental cache: {initial/GIB:.2f} -> {total/GIB:.2f} GiB'
              + ('' if args.apply else ' (preview)'))
        if total > args.max_gib * GIB:
            print('Unfinished working sessions are protected.')


def open_paths():
    result = subprocess.check_output(['lsof', '-nP', '-F0n'])
    return {Path(os.fsdecode(v[1:])).resolve() for record in result.split(b'\0')
            if (v := record.lstrip(b'\n')).startswith(b'n/')}


def retire(build, target, apply):
    with ExitStack() as stack:
        idle, busy = lock_profiles(stack, build, target, apply)
        groups = [[p for n in INTERMEDIATES if (p := profile / n).is_dir() and not p.is_symlink()]
                  for profile in idle]
        if not any(groups):
            return not busy
        opened = open_paths()
        for paths in groups:
            if any(p == path or path in p.parents for p in opened for path in paths):
                print('Open files; skipped:', paths[0].parent)
                busy = True
                continue
            for path in paths:
                print('Remove' if apply else 'Would remove', path, f'{allocated(path)/GIB:.2f} GiB', flush=True)
                if apply:
                    shutil.rmtree(path)
        return not busy


def register_worktree(build, workspace, common):
    marker = build.parent / OWNER
    record = {'workspace': str(workspace), 'common': str(common)}
    if marker.exists():
        if json.loads(marker.read_bytes()) != record:
            raise ValueError(f'Conflicting Cargo cache owner: {marker}')
        return
    if cargo_layout(workspace, ['--config', MANAGED_LAYOUT])[2] != build:
        return
    marker.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.NamedTemporaryFile(mode='w', dir=marker.parent, delete=False) as tmp:
        json.dump(record, tmp)
    os.replace(tmp.name, marker)


def reap_removed(pool, common, live, apply):
    for directory, dirs, files in os.walk(pool):
        dirs[:] = [d for d in dirs if d != 'build']
        if OWNER not in files:
            continue
        marker = Path(directory) / OWNER
        build = marker.parent / 'build'
        if marker.is_symlink() or not managed(build, pool):
            continue
        try:
            record = json.loads(marker.read_bytes())
        except FileNotFoundError:
            continue
        workspace = Path(record['workspace'])
        if record['common'] != str(common) or workspace in live or os.path.lexists(workspace):
            continue
        if retire(build, None, apply) and apply:
            marker.unlink(missing_ok=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--apply', action='store_true')
    parser.add_argument('--max-gib', type=float, default=6)
    parser.add_argument('--max-days', type=float, default=3)
    parser.add_argument('--retire-worktree', type=Path, metavar='PATH',
                        help='retire intermediates of this registered checkout, including pre-split Cargo output')
    parser.add_argument('--register-build', type=Path, help=argparse.SUPPRESS)
    parser.add_argument('cargo_args', nargs=argparse.REMAINDER, help=argparse.SUPPRESS)
    args = parser.parse_args()
    if not 0 <= args.max_gib < float('inf') or not 0 <= args.max_days < float('inf'):
        parser.error('limits must be finite nonnegative numbers')
    root = Path(__file__).resolve().parent.parent
    cwd = args.retire_worktree.resolve() if args.retire_worktree else root
    cargo_args = args.cargo_args[1:] if args.cargo_args[:1] == ['--'] else args.cargo_args
    home = Path(os.environ.get('CARGO_HOME') or Path.home() / '.cargo')
    pool = (home if home.is_absolute() else cwd / home).resolve() / 'muteki' / 'worktrees'
    if args.register_build:
        common, live = git_worktrees(root)
        if root in live and managed(args.register_build, pool):
            register_worktree(args.register_build, root, common)
        return 0
    workspace, target, build = cargo_layout(cwd, cargo_args)
    if args.retire_worktree:
        _, live = git_worktrees(root)
        if workspace != args.retire_worktree.resolve() or workspace not in live:
            parser.error('retirement requires a registered worktree of this repository')
        legacy = workspace / '.cache' / 'target'
        if legacy.resolve() != legacy or git(workspace, 'ls-files', '-z', '--', legacy):
            parser.error(f'Cannot retire a linked or tracked target: {legacy}')
        if build != legacy and not managed(build, pool):
            parser.error(f'Refusing to retire a custom or shared build directory: {build}')
        if build != legacy:
            _, _, expected = cargo_layout(workspace, ['--config', MANAGED_LAYOUT])
            if build != expected:
                parser.error(f'Build directory is not dedicated to this worktree: {build}')
        clean = retire(legacy, legacy, args.apply)
        if build != legacy:
            clean = retire(build, target, args.apply) and clean
        return int(args.apply and not clean)
    if (workspace / '.git').exists() and managed(build, pool):
        common, live = git_worktrees(workspace)
        if args.apply and workspace in live:
            register_worktree(build, workspace, common)
        reap_removed(pool, common, live, args.apply)
    prune_incremental(build, target, args)
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
