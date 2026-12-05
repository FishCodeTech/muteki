#!/usr/bin/env node
import { createHash } from 'node:crypto';
import { spawnSync } from 'node:child_process';
import { chmod, copyFile, cp, lstat, mkdir, open, readdir, readFile, rename, rm, writeFile, access } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import { buildFrontend, cargo, cursorSdkWorker, ensureCursorSdkWorker } from './build-steps.mjs';
const root = fileURLToPath(new URL('../', import.meta.url));
const args = new Set();
const values = {};
for (const arg of process.argv.slice(2)) {
  const [key, value] = arg.split(/=(.*)/s, 2);
  if (['--version', '--output', '--identity', '--profile'].includes(key) && value) values[key] = value;
  else if (['--skip-build', '--debug', '--zip', '--adhoc', '--help'].includes(arg)) args.add(arg);
  else throw new Error(`Unknown argument ${arg}. Use --help.`);
}
function listCodeSignIdentities() {
  const result = spawnSync('security', ['find-identity', '-v', '-p', 'codesigning'], { encoding: 'utf8' });
  if (result.status !== 0) return [];
  return [...(result.stdout || '').matchAll(/"([^"]+)"/g)].map((match) => match[1]);
}
function resolveSignIdentity() {
  if (args.has('--adhoc')) return '-';
  const requested = values['--identity'] || process.env.MUTEKI_CODESIGN_IDENTITY;
  if (requested === '-' || requested === 'adhoc') return '-';
  if (requested) return requested;
  const identities = listCodeSignIdentities();
  const preferred = [
    'Developer ID Application: Yuqi Jia (H53Q22J4T3)',
    'Apple Development: Yuqi Jia (8WHTQ2AHNT)',
  ];
  for (const name of preferred) {
    if (identities.includes(name)) return name;
  }
  const developerId = identities.find((name) => name.startsWith('Developer ID Application:'));
  if (developerId) return developerId;
  const appleDev = identities.find((name) => name.startsWith('Apple Development:'));
  if (appleDev) return appleDev;
  return '-';
}
if (args.has('--help')) {
  console.log(`Usage: node scripts/package-macos.mjs [--skip-build] [--profile=release|local|debug] [--debug] [--version=X.Y.Z] [--output=PATH/Muteki.app] [--zip] [--identity=NAME] [--adhoc]
Writes dist/Muteki.app with the NSH host, Rust backend and static Vite frontend.
Default signing uses a stable local codesign identity (Developer ID / Apple Development) so macOS
permission grants survive rebuilds. Pass --adhoc or MUTEKI_CODESIGN_IDENTITY=- for ad-hoc.
Does not notarize, publish, or upload.
--skip-build   uses existing workspace binaries and frontend build.
--profile      Cargo profile to build and package (default release, used for published zips).
               local = incremental, no LTO: much faster rebuilds for local installs.
--debug        same as --profile=debug.
Rust and the Vite build run in parallel; an unchanged frontend reuses its last build
(MUTEKI_FRONTEND_REBUILD=1 forces it).
--version      sets CFBundleShortVersionString (default: crates/desktop version), e.g. for an update candidate.
--output       writes the bundle elsewhere; the name must stay Muteki.app.
--zip          writes Muteki-<version>-<arch>.zip next to the bundle.
--identity     codesign identity name (overrides MUTEKI_CODESIGN_IDENTITY and auto-detect).
--adhoc        force ad-hoc signature (resets TCC on every rebuild).`);
  process.exit(0);
}
if (process.platform !== 'darwin') throw new Error('macOS packaging requires macOS (Xcode actool).');
function run(command, arguments_, env = process.env) {
  const result = spawnSync(command, arguments_, { cwd: root, stdio: 'inherit', env });
  if (result.error) throw result.error;
  if (result.status !== 0) throw new Error(`${command} failed (${result.status ?? result.signal})`);
}
const frontend = path.join(root, 'apps/frontend');
const frontendDist = process.env.MUTEKI_FRONTEND_OUT_DIR || 'dist';
if (!/^[a-zA-Z0-9._-]+$/.test(frontendDist) || frontendDist === '.' || frontendDist === '..') {
  throw new Error('MUTEKI_FRONTEND_OUT_DIR must be a local directory name.');
}
const profile = values['--profile'] || (args.has('--debug') ? 'debug' : 'release');
if (!['release', 'local', 'debug'].includes(profile)) throw new Error(`Unknown --profile ${profile}; use release, local or debug.`);
const cargoProfile = profile === 'debug' ? [] : ['--profile', profile];
const signIdentity = resolveSignIdentity();
const officialPackage = profile === 'release' || args.has('--zip');
if (officialPackage && (!signIdentity.startsWith('Developer ID Application:') || !signIdentity.endsWith('(H53Q22J4T3)'))) {
  throw new Error('Release packages require Developer ID Application for Team H53Q22J4T3. Use --profile=local without --zip for local ad-hoc builds.');
}

const binaryDir = path.join(root, '.cache/target', profile);
const destination = path.resolve(values['--output'] || path.join(root, 'dist/Muteki.app'));
if (path.basename(destination) !== 'Muteki.app') throw new Error('--output must end in Muteki.app.');
const dist = path.dirname(destination);
const staging = path.join(dist, '.Muteki.staging.app');
const bundleId = 'tech.fishcode.muteki.desktop';
const arch = process.arch === 'arm64' ? 'arm64' : 'x64';
async function exists(file) {
  return access(file).then(() => true, () => false);
}

async function isMachOFile(filePath) {
  const handle = await open(filePath, 'r');
  try {
    const buf = Buffer.alloc(8);
    const { bytesRead } = await handle.read(buf, 0, 8, 0);
    if (bytesRead < 4) return false;
    const magic = buf.readUInt32BE(0);
    if ([0xfeedface, 0xcefaedfe, 0xfeedfacf, 0xcffaedfe].includes(magic)) return true;
    if (magic === 0xcafebabe && bytesRead >= 8) {
      const nfatArch = buf.readUInt32BE(4);
      return nfatArch >= 1 && nfatArch <= 16;
    }
    if (magic === 0xbebafeca && bytesRead >= 8) {
      const nfatArch = buf.readUInt32LE(4);
      return nfatArch >= 1 && nfatArch <= 16;
    }
    return false;
  } finally {
    await handle.close();
  }
}

async function findMachOBinaries(dir) {
  const results = [];
  async function walk(current) {
    const entries = await readdir(current);
    entries.sort();
    for (const entry of entries) {
      const fullPath = path.join(current, entry);
      const st = await lstat(fullPath);
      if (st.isSymbolicLink()) continue;
      if (st.isDirectory()) {
        await walk(fullPath);
      } else if (st.isFile() && await isMachOFile(fullPath)) {
        results.push(fullPath);
      }
    }
  }
  await walk(dir);
  return results;
}

try {
  const crateVersion = /^version\s*=\s*"([^"]+)"/m.exec(await readFile(path.join(root, 'crates/desktop/Cargo.toml'), 'utf8'))?.[1];
  const version = values['--version'] || crateVersion;
  if (!/^\d+\.\d+\.\d+$/.test(version ?? '')) throw new Error(`Invalid bundle version ${version}.`);
  await mkdir(dist, { recursive: true });
  if (!args.has('--skip-build')) {
    const builds = await Promise.allSettled([
      cargo(['build', '-p', 'muteki-desktop', '-p', 'muteki-server', ...cargoProfile], { ...process.env, MACOSX_DEPLOYMENT_TARGET: process.env.MACOSX_DEPLOYMENT_TARGET || '14.0' }),
      buildFrontend({ outDir: frontendDist }),
      ensureCursorSdkWorker(),
    ]);
    const failed = builds.find(build => build.status === 'rejected');
    if (failed) throw failed.reason;
  }
  const builtFrontend = path.join(frontend, frontendDist);
  if (!(await exists(path.join(builtFrontend, 'index.html'))) || !(await exists(path.join(builtFrontend, 'assets')))) {
    throw new Error(`Cannot find built Vite frontend (index.html and assets) under ${builtFrontend}`);
  }
  if (!(await exists(path.join(cursorSdkWorker, 'src/worker.mjs'))) || !(await exists(path.join(cursorSdkWorker, 'node_modules/@cursor/sdk/.muteki-patched.json')))) {
    throw new Error(`Cannot find patched Cursor SDK worker under ${cursorSdkWorker}. Run without --skip-build.`);
  }
  await rm(staging, { recursive: true, force: true });
  const macos = path.join(staging, 'Contents/MacOS');
  const resources = path.join(staging, 'Contents/Resources');
  await mkdir(macos, { recursive: true });
  await mkdir(resources, { recursive: true });
  await copyFile(path.join(binaryDir, 'muteki-desktop'), path.join(macos, 'Muteki'));
  await copyFile(path.join(binaryDir, 'muteki-server'), path.join(macos, 'muteki-server'));
  await chmod(path.join(macos, 'Muteki'), 0o755);
  await chmod(path.join(macos, 'muteki-server'), 0o755);
  await cp(builtFrontend, path.join(resources, 'frontend'), { recursive: true, dereference: true });
  await rm(path.join(resources, 'frontend/muteki-build-inputs.sha256'), { force: true });
  for (const forbidden of ['frontend/node_modules', 'frontend/.next', 'frontend/server.js', 'node']) {
    if (await exists(path.join(resources, forbidden))) {
      throw new Error(`Unexpected legacy artifact in bundle resources: ${forbidden}`);
    }
  }
  const licenses = path.join(resources, 'licenses');
  await mkdir(licenses, { recursive: true });
  await copyFile(path.join(root, 'LICENSE'), path.join(licenses, 'Muteki-LICENSE'));
  await copyFile(path.join(frontend, 'THIRD_PARTY_NOTICES.md'), path.join(licenses, 'Frontend-THIRD_PARTY_NOTICES.md'));
  for (const name of ['LICENSE-APACHE']) await copyFile(path.join(root, 'vendor/upstream-nsh', name), path.join(licenses, `NSH-${name}`));
  const icon = path.join(root, 'assets/Muteki.icon');
  const iconFiles = ['icon.json', 'Assets/wu.svg', 'Assets/wu-dark.svg'];
  const iconHash = createHash('sha256');
  for (const file of iconFiles) iconHash.update(await readFile(path.join(icon, file)));
  const cachedIcon = path.join(root, '.cache/icons', iconHash.digest('hex'));
  if (!(await access(path.join(cachedIcon, 'Assets.car')).then(() => true, () => false))) {
    const partial = `${cachedIcon}.${process.pid}.partial`;
    await mkdir(partial, { recursive: true });
    run('xcrun', ['actool', icon, '--compile', partial, '--app-icon', 'Muteki', '--include-all-app-icons', '--platform', 'macosx', '--target-device', 'mac', '--minimum-deployment-target', '14.0', '--output-partial-info-plist', path.join(partial, 'icon-info.plist'), '--errors', '--warnings']);
    await rm(cachedIcon, { recursive: true, force: true });
    await rename(partial, cachedIcon);
  }
  for (const file of ['Assets.car', 'Muteki.icns']) await copyFile(path.join(cachedIcon, file), path.join(resources, file));
  await writeFile(path.join(staging, 'Contents/Info.plist'), `<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleName</key><string>Muteki</string>
<key>CFBundleDisplayName</key><string>Muteki</string>
<key>CFBundleIdentifier</key><string>${bundleId}</string>
<key>CFBundleExecutable</key><string>Muteki</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleDevelopmentRegion</key><string>zh-Hans</string>
<key>CFBundleLocalizations</key><array><string>zh-Hans</string><string>en</string></array>
<key>CFBundleShortVersionString</key><string>${version}</string>
<key>CFBundleVersion</key><string>${version}</string>
<key>CFBundleIconFile</key><string>Muteki</string>
<key>CFBundleIconName</key><string>Muteki</string>
<key>LSMinimumSystemVersion</key><string>14.0</string>
<key>NSHighResolutionCapable</key><true/>
<key>NSAppTransportSecurity</key><dict><key>NSAllowsLocalNetworking</key><true/></dict>
<key>NSPrincipalClass</key><string>NSApplication</string>
<key>CFBundleURLTypes</key><array><dict>
<key>CFBundleURLName</key><string>${bundleId}</string>
<key>CFBundleURLSchemes</key><array><string>muteki</string></array>
</dict></array>
<key>NSMicrophoneUsageDescription</key><string>Muteki 需要访问麦克风以进行语音输入。</string>
<key>NSSpeechRecognitionUsageDescription</key><string>Muteki 需要语音识别权限以将您的语音转换为文字。</string>
</dict></plist>
`);
  run('plutil', ['-lint', path.join(staging, 'Contents/Info.plist')]);
  await mkdir(path.join(resources, 'runtime'), { recursive: true });
  const workerBundle = path.join(resources, 'runtime/cursor-sdk-worker');
  await mkdir(workerBundle, { recursive: true });
  await copyFile(path.join(cursorSdkWorker, 'package.json'), path.join(workerBundle, 'package.json'));
  for (const dirName of ['src', 'scripts', 'node_modules']) {
    await cp(path.join(cursorSdkWorker, dirName), path.join(workerBundle, dirName), { recursive: true, dereference: false });
  }
  await writeFile(path.join(resources, 'runtime/manifest.json'), `${JSON.stringify({ platform: 'darwin', arch, version }, null, 2)}\n`);
  const signArgs = ['--force', '--sign', signIdentity, '--timestamp=none'];
  for (const machOFile of await findMachOBinaries(workerBundle)) {
    run('codesign', [...signArgs, machOFile]);
  }
  run('codesign', [...signArgs, '--identifier', `${bundleId}.server`, path.join(macos, 'muteki-server')]);
  run('codesign', [...signArgs, '--identifier', bundleId, staging]);
  run('codesign', ['--verify', '--deep', '--strict', staging]);
  if (officialPackage) {
    run('codesign', ['--verify', '--strict', '-R=' + (await readFile(path.join(root, 'assets/macos-release.requirement'), 'utf8')), staging]);
  }

  await rm(destination, { recursive: true, force: true });
  await rename(staging, destination);
  const signLabel = signIdentity === '-' ? 'ad-hoc' : signIdentity;
  console.log(`Packaged macOS app ${version} signed as ${signLabel}: ${destination}`);
  if (args.has('--zip')) {
    const zip = path.join(dist, `Muteki-${version}-${arch}.zip`);
    await rm(zip, { force: true });
    await rm(`${zip}.sha512`, { force: true });
    run('ditto', ['-c', '-k', '--norsrc', '--noextattr', '--noacl', '--keepParent', destination, zip]);
    console.log(`Release asset: ${zip}`);
  }
  console.log(`Launch: open ${destination.startsWith(root) ? path.relative(root, destination) : destination}`);
} catch (error) {
  console.error(`macOS package failed: ${error.message}`);
  process.exitCode = 1;
}
