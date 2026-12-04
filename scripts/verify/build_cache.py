#!/usr/bin/env python3
"""Exercise worktree cache retirement against real Git, Cargo and sccache."""
from concurrent.futures import ThreadPoolExecutor
import fcntl
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = ('scripts/cargo.mjs', 'scripts/muteki-sccache.sh', 'scripts/prune-build-cache.py')


def main():
    with tempfile.TemporaryDirectory(prefix='mtk-cache-', dir='/tmp') as name:
        tmp = Path(name).resolve()
        main_tree, branch = tmp / 'main', tmp / 'branch'
        env = {k: v for k, v in os.environ.items() if not k.startswith(('CARGO_', 'SCCACHE_', 'RUSTC_', 'GIT_'))}
        env.update(GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM='1')
        env['CARGO_HOME'] = str(tmp / 'cargo')
        conf = tmp / 'sccache.toml'
        conf.touch()
        env['SCCACHE_CONF'] = str(conf)
        home = Path(env['CARGO_HOME']) / 'muteki'

        def run(*cmd, cwd=main_tree, check=True, **overrides):
            return subprocess.run(cmd, cwd=cwd, env={**env, **overrides}, check=check,
                                  stdout=subprocess.PIPE, text=True)

        def compile(tree, native=False):
            command = ['cargo'] if native else ['node', 'scripts/cargo.mjs']
            run(*command, 'build', '--offline', cwd=tree)
            return Path(json.loads(run('cargo', 'metadata', '--no-deps', '--format-version=1',
                                       cwd=tree).stdout)['build_directory'])

        def retire(*args, check=True, **overrides):
            return run('python3', SCRIPTS[2], '--retire-worktree', branch, *args, check=check, **overrides)

        main_tree.mkdir()
        run('git', 'init', '-q', '-b', 'main')
        (main_tree / 'src').mkdir()
        (main_tree / 'Cargo.toml').write_text('[package]\nname="probe"\nversion="0.1.0"\nedition="2021"\n')
        (main_tree / 'src/main.rs').write_text('fn main(){println!("main");}\n')
        (main_tree / '.gitignore').write_text('.cache/\n')
        for rel in ('.cargo/config.toml', *SCRIPTS):
            dest = main_tree / rel
            dest.parent.mkdir(exist_ok=True)
            shutil.copy2(ROOT / rel, dest)
        run('git', 'add', '.')
        run('git', '-c', 'user.name=probe', '-c', 'user.email=probe@localhost',
            '-c', 'commit.gpgsign=false', 'commit', '-qm', 'fixture')
        run('git', 'worktree', 'add', '-qb', 'feature', branch)
        (branch / 'src/main.rs').write_text('fn main(){println!("branch");}\n')
        socket_env = {'SCCACHE_SERVER_UDS': str(home / 'sccache.sock')}
        try:
            with ThreadPoolExecutor(max_workers=2) as pool:
                warm, other = pool.map(compile, (main_tree, branch), (False, True))
            assert warm != other and warm.is_relative_to(home) and other.is_relative_to(home)
            assert json.loads((other.parent / 'muteki-worktree.json').read_bytes())['workspace'] == str(branch)
            stats = json.loads(run('sccache', '--show-stats', '--stats-format', 'json', **socket_env).stdout)
            assert stats['max_cache_size'] == 6 * 1024**3 and str(home / 'sccache') in stats['cache_location']
            for tree, expected in ((main_tree, 'main'), (branch, 'branch')):
                assert run(tree / '.cache/target/debug/probe').stdout.strip() == expected
            deps = other / 'debug/deps'
            assert deps.is_dir() and (warm / 'debug/deps').is_dir()
            retire()
            assert deps.is_dir()
            with (other / 'debug/.cargo-build-lock').open('r+') as locked:
                fcntl.flock(locked, fcntl.LOCK_EX)
                assert retire('--apply', check=False).returncode and deps.is_dir()
            with next(p for p in deps.iterdir() if p.is_file()).open('rb'):
                assert retire('--apply', check=False).returncode and deps.is_dir()
            assert retire('--apply', check=False, CARGO_BUILD_BUILD_DIR=str(warm)).returncode
            legacy = branch / '.cache/target/debug'
            (legacy / 'incremental/old-crate').mkdir(parents=True)
            retire('--apply')
            assert not deps.exists() and not (legacy / 'incremental').exists()
            assert run(legacy / 'probe').stdout.strip() == 'branch' and (warm / 'debug/deps').is_dir()
            compile(branch)
            run('git', 'worktree', 'remove', '--force', branch)
            compile(main_tree)
            assert not deps.exists() and (warm / 'debug/deps').is_dir()
        finally:
            if (home / 'sccache.sock').exists():
                run('sccache', '--stop-server', **socket_env)
    print('Verified shared compiler cache, independent outputs, busy locks/open files, legacy and removed worktrees.')


if __name__ == '__main__':
    main()
