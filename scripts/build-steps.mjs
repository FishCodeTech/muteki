import { spawn, spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { access, readdir, readFile, rm, writeFile } from 'node:fs/promises';
import { createRequire } from 'node:module';
import { fileURLToPath } from 'node:url';
import path from 'node:path';

const root = fileURLToPath(new URL('../', import.meta.url));
export const frontend = path.join(root, 'apps/frontend');
export const cursorSdkWorker = path.join(root, 'packages/cursor-sdk-worker');
const mutekiUi = path.join(root, 'packages/muteki-ui');
const stampName = 'muteki-build-inputs.sha256';

async function gitFiles(cwd) {
  const listed = spawnSync('git', ['ls-files', '-z', '--cached', '--others', '--exclude-standard', '--', '.'], { cwd, encoding: 'utf8', maxBuffer: 64 * 1024 * 1024 });
  if (listed.error || listed.status !== 0) return { files: null, reason: `git ls-files failed: ${listed.error?.message || listed.stderr}` };
  return { files: listed.stdout.split('\0').filter(Boolean) };
}

async function inputsHash(outDir, env) {
  const fe = await gitFiles(frontend);
  if (!fe.files) return { hash: null, reason: fe.reason };
  const ui = await gitFiles(mutekiUi);
  if (!ui.files) return { hash: null, reason: ui.reason };
  const files = fe.files.map(file => ['apps/frontend', frontend, file]);
  for (const file of ui.files) files.push(['packages/muteki-ui', mutekiUi, file]);
  for (const entry of await readdir(frontend)) {
    if (entry.startsWith('.env') && !fe.files.includes(entry)) files.push(['apps/frontend', frontend, entry]);
  }
  files.push(['apps/frontend', frontend, 'node_modules/.package-lock.json']);
  files.sort((a, b) => `${a[0]}/${a[2]}`.localeCompare(`${b[0]}/${b[2]}`));
  const hash = createHash('sha256');
  const { uiBuildId } = createRequire(import.meta.url)(path.join(frontend, 'build-info.cjs'));
  const relevantEnv = Object.keys(env).filter(key => key.startsWith('NEXT_PUBLIC_') || key.startsWith('VITE_') || ['MUTEKI_ENABLE_UI_PREVIEW', 'MUTEKI_RELEASE_GIT_REF', 'NODE_ENV'].includes(key)).sort();
  hash.update(JSON.stringify({ outDir, node: process.version, ui: uiBuildId(), env: relevantEnv.map(key => [key, env[key]]) }));
  for (const [scope, base, file] of files) {
    hash.update(`\0${scope}/${file}\0`);
    try { hash.update(await readFile(path.join(base, file))); }
    catch (error) { if (error.code !== 'ENOENT') throw error; hash.update('\0missing'); }
  }
  return { hash: hash.digest('hex') };
}

async function exists(file) {
  return access(file).then(() => true, () => false);
}

export async function buildFrontend({ outDir = 'dist', distDir, env = process.env } = {}) {
  const targetDir = outDir || distDir || 'dist';
  const output = path.join(frontend, targetDir);
  const stamp = path.join(output, stampName);
  const { hash, reason } = await inputsHash(targetDir, env);
  const force = env.MUTEKI_FRONTEND_REBUILD === '1';
  if (hash && !force && await exists(path.join(output, 'index.html')) && await exists(path.join(output, 'assets'))) {
    const previous = await readFile(stamp, 'utf8').catch(() => '');
    if (previous.trim() === hash) {
      console.log(`Frontend unchanged; reusing apps/frontend/${targetDir} (MUTEKI_FRONTEND_REBUILD=1 forces a rebuild).`);
      return;
    }
  }
  if (!hash) console.log(`Frontend build reuse unavailable (${reason}); rebuilding.`);
  await rm(stamp, { force: true });
  await new Promise((resolve, reject) => {
    const child = spawn(process.execPath, [path.join(frontend, 'node_modules/vite/bin/vite.js'), 'build'], { cwd: frontend, env: { ...env, MUTEKI_FRONTEND_OUT_DIR: targetDir }, stdio: 'inherit' });
    child.on('error', reject);
    child.on('exit', (code, signal) => code === 0 ? resolve() : reject(new Error(`Vite frontend build failed (${code ?? signal}).`)));
  });
  if (hash) await writeFile(stamp, `${hash}\n`);
}

export function cargo(arguments_, env = process.env) {
  return new Promise((resolve, reject) => {
    const child = spawn(process.execPath, [path.join(root, 'scripts/cargo.mjs'), ...arguments_], { cwd: root, env, stdio: 'inherit' });
    child.on('error', reject);
    child.on('exit', (code, signal) => code === 0 ? resolve() : reject(new Error(`Rust build failed (${code ?? signal}).`)));
  });
}

function runProcess(command, arguments_, options = {}) {
  return new Promise((resolve, reject) => {
    const child = spawn(command, arguments_, { stdio: 'inherit', ...options });
    child.on('error', reject);
    child.on('exit', (code, signal) => code === 0 ? resolve() : reject(new Error(`${command} ${arguments_.join(' ')} failed (${code ?? signal}).`)));
  });
}

export async function ensureCursorSdkWorker({ env = process.env } = {}) {
  const sdkPkg = path.join(cursorSdkWorker, 'node_modules/@cursor/sdk/package.json');
  const patchMarker = path.join(cursorSdkWorker, 'node_modules/@cursor/sdk/.muteki-patched.json');
  const lockFile = path.join(cursorSdkWorker, 'package-lock.json');
  const lockStamp = path.join(cursorSdkWorker, 'node_modules/.muteki-lock.sha256');
  const patchScript = path.join(cursorSdkWorker, 'scripts/patch-sdk.mjs');
  const npmBin = process.platform === 'win32' ? 'npm.cmd' : 'npm';
  const lockHash = createHash('sha256').update(await readFile(lockFile)).digest('hex');
  const previousLock = await readFile(lockStamp, 'utf8').catch(() => '');
  if (!(await exists(sdkPkg)) || previousLock.trim() !== lockHash) {
    await runProcess(npmBin, ['--prefix', cursorSdkWorker, 'ci', '--no-audit', '--no-fund'], { cwd: root, env });
    await writeFile(lockStamp, `${lockHash}\n`);
    return;
  }
  if (await exists(patchMarker)) {
    const check = spawnSync(process.execPath, [patchScript, '--check'], { cwd: root, env, stdio: 'ignore' });
    if (check.status === 0) return;
  }
  await runProcess(process.execPath, [patchScript], { cwd: root, env });
}
