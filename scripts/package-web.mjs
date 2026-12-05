#!/usr/bin/env node
import { spawnSync } from 'node:child_process';
import { access, chmod, copyFile, cp, mkdtemp, mkdir, readFile, rm, stat, writeFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import os from 'node:os';
import path from 'node:path';
import { cursorSdkWorker, ensureCursorSdkWorker } from './build-steps.mjs';

const root = fileURLToPath(new URL('../', import.meta.url));
const args = new Set();
const options = {};
for (const arg of process.argv.slice(2)) {
  const [key, value] = arg.split(/=(.*)/s, 2);
  if (['--version', '--output', '--server-bin'].includes(key) && value) options[key] = value;
  else if (['--skip-build', '--debug', '--help'].includes(arg)) args.add(arg);
  else throw new Error(`Unknown argument: ${arg}`);
}
if (args.has('--help')) {
  console.log('Usage: node scripts/package-web.mjs [--skip-build] [--debug] [--version=X.Y.Z] [--output=DIR] [--server-bin=PATH]\nCreates Muteki-Web-<version>-<darwin|linux>-<arm64|amd64>.tar.gz.');
  process.exit(0);
}
if (!['darwin', 'linux'].includes(process.platform) || !['arm64', 'x64'].includes(process.arch)) {
  throw new Error(`Unsupported Web release target: ${process.platform}/${process.arch}`);
}

function run(command, argv, cwd = root, env = process.env) {
  const result = spawnSync(command, argv, { cwd, env, stdio: 'inherit' });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(`${command} failed (${result.status ?? result.signal})`);
}
function gitRef() {
  if (process.env.MUTEKI_RELEASE_GIT_REF) return process.env.MUTEKI_RELEASE_GIT_REF;
  for (const argv of [['describe', '--tags', '--exact-match'], ['symbolic-ref', '--short', 'HEAD']]) {
    const result = spawnSync('git', argv, { cwd: root, encoding: 'utf8' });
    if (result.status === 0 && result.stdout.trim()) return result.stdout.trim();
  }
  return process.env.GITHUB_REF_NAME || 'working-tree';
}

const manifest = await readFile(path.join(root, 'crates/server/Cargo.toml'), 'utf8');
const crateVersion = /^version\s*=\s*"([^"]+)"/m.exec(manifest)?.[1];
const version = options['--version'] || crateVersion;
if (!/^\d+\.\d+\.\d+$/.test(version || '')) throw new Error(`Invalid Web release version: ${version}`);
const platform = process.platform;
const arch = process.arch === 'x64' ? 'amd64' : 'arm64';
const profile = args.has('--debug') ? 'debug' : 'release';
const target = path.resolve(process.env.CARGO_TARGET_DIR || path.join(root, '.cache/target'));
const serverBin = path.resolve(options['--server-bin'] || path.join(target, profile, 'muteki-server'));
const frontend = path.join(root, 'apps/frontend');
const distDir = path.join(frontend, 'dist');
const output = path.resolve(options['--output'] || path.join(root, 'dist/web-releases'));
const name = `Muteki-Web-${version}-${platform}-${arch}.tar.gz`;
const wrapper = `muteki-web-${version}`;

if (!args.has('--skip-build')) {
  run('cargo', ['build', '-p', 'muteki-server', ...(profile === 'release' ? ['--release'] : [])], root,
    { ...process.env, CARGO_TARGET_DIR: target });
  run('npm', ['--prefix', 'apps/frontend', 'run', 'build']);
  await ensureCursorSdkWorker();
}
async function exists(file) {
  return access(file).then(() => true, () => false);
}

for (const file of [
  serverBin,
  path.join(distDir, 'index.html'),
  path.join(distDir, 'assets'),
  path.join(cursorSdkWorker, 'src/worker.mjs'),
  path.join(cursorSdkWorker, 'node_modules/@cursor/sdk/.muteki-patched.json'),
]) {
  await access(file);
}

const temporary = await mkdtemp(path.join(os.tmpdir(), 'muteki-web-package-'));
try {
  const bundle = path.join(temporary, wrapper);
  const bin = path.join(bundle, 'bin');
  const web = path.join(bundle, 'frontend');
  await mkdir(bin, { recursive: true });
  await cp(distDir, web, { recursive: true, dereference: true });
  await rm(path.join(web, 'muteki-build-inputs.sha256'), { force: true });
  await copyFile(serverBin, path.join(bin, 'muteki-server'));
  await chmod(path.join(bin, 'muteki-server'), 0o755);
  const workerBundle = path.join(bundle, 'runtime/cursor-sdk-worker');
  await mkdir(workerBundle, { recursive: true });
  await copyFile(path.join(cursorSdkWorker, 'package.json'), path.join(workerBundle, 'package.json'));
  for (const dirName of ['src', 'scripts', 'node_modules']) {
    await cp(path.join(cursorSdkWorker, dirName), path.join(workerBundle, dirName), { recursive: true, dereference: false });
  }
  for (const forbidden of ['bin/node', 'launcher.mjs', 'web-gateway.mjs', 'frontend/node_modules', 'frontend/.next', 'frontend/server.js']) {
    if (await exists(path.join(bundle, forbidden))) {
      throw new Error(`Unexpected legacy artifact in Web release bundle: ${forbidden}`);
    }
  }
  await copyFile(path.join(root,'docker-compose.release.yml'),path.join(bundle,'docker-compose.release.yml'));
  await writeFile(path.join(bundle, 'release.json'), JSON.stringify({
    schema_version: 1, version, platform, arch, git_ref: gitRef(), built_at: new Date().toISOString(),
  }, null, 2) + '\n');
  await mkdir(output, { recursive: true });
  const asset = path.join(output, name);
  await rm(asset, { force: true });
  run('tar', ['-czf', asset, '-C', temporary, wrapper], root, { ...process.env, COPYFILE_DISABLE: '1' });
  console.log(JSON.stringify({ asset, bytes: (await stat(asset)).size }));
} finally {
  await rm(temporary, { recursive: true, force: true });
}
