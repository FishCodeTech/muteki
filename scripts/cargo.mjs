#!/usr/bin/env node
import { spawnSync } from 'node:child_process';
import { availableParallelism, totalmem } from 'node:os';
import { fileURLToPath } from 'node:url';
import path from 'node:path';

const root = fileURLToPath(new URL('../', import.meta.url));
const argv = process.argv.slice(2);
const separator = argv.indexOf('--');
const cargoArgs = separator < 0 ? argv : argv.slice(0, separator);
const env = { ...process.env };
if (!env.CARGO_BUILD_JOBS && !cargoArgs.some(arg => arg.startsWith('-j') || arg === '--jobs' || arg.startsWith('--jobs='))) {
  env.CARGO_BUILD_JOBS = String(Math.max(1, Math.min(availableParallelism(), Math.floor(totalmem() / (3 * 1024 ** 3)))));
}

const builds = ['build', 'b', 'check', 'c', 'run', 'r', 'rustc', 'test', 't', 'clippy'].includes(cargoArgs[0]);
function maintainCache() {
  const result = spawnSync('python3', [path.join(root, 'scripts/prune-build-cache.py'), '--apply', '--', ...cargoArgs], {
    cwd: root, env, stdio: 'inherit',
  });
  if (result.error || result.status !== 0) console.error('Build cache maintenance failed:', result.error?.message ?? result.status);
}

if (builds) maintainCache();
const result = spawnSync('cargo', argv, { cwd: root, env, stdio: 'inherit' });
if (result.error) console.error(result.error.message);
if (builds) maintainCache();
process.exit(result.status ?? 1);
