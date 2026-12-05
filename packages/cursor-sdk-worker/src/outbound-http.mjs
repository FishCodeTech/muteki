import fs from 'node:fs';
import { createRequire } from 'node:module';
import net from 'node:net';
import os from 'node:os';
import path from 'node:path';

const CURSOR_SHELL_SPAWN_MARKERS = [
  'dump_zsh_state',
  'dump_bash_state',
  '__CURSOR_SANDBOX_ENV_RESTORE',
];

const PROXY_ENV_KEYS = [
  'HTTPS_PROXY',
  'https_proxy',
  'HTTP_PROXY',
  'http_proxy',
  'ALL_PROXY',
  'all_proxy',
];

let rawStdoutWriteCache = null;

export function protectStdoutForNdjson() {
  if (rawStdoutWriteCache !== null) {
    return rawStdoutWriteCache;
  }
  const rawWrite = process.stdout.write.bind(process.stdout);
  const stderrWrite = process.stderr.write.bind(process.stderr);
  process.stdout.on('error', () => {});
  process.stderr.on('error', () => {});
  process.stdout.write = stderrWrite;
  console.log = console.error;
  console.info = console.error;
  console.debug = console.error;
  console.warn = console.error;
  rawStdoutWriteCache = rawWrite;
  return rawWrite;
}

export function extendConnectionAttemptTimeout() {
  if (
    typeof net.getDefaultAutoSelectFamilyAttemptTimeout === 'function' &&
    typeof net.setDefaultAutoSelectFamilyAttemptTimeout === 'function'
  ) {
    net.setDefaultAutoSelectFamilyAttemptTimeout(
      Math.max(net.getDefaultAutoSelectFamilyAttemptTimeout(), 1000),
    );
  }
}

export function ignoreMacosTypeOfServiceEinval(
  platform = process.platform,
  socketPrototype = net.Socket.prototype,
) {
  if (platform !== 'darwin') {
    return;
  }
  const setTypeOfService = socketPrototype?.setTypeOfService;
  if (typeof setTypeOfService !== 'function') {
    return;
  }
  socketPrototype.setTypeOfService = function patchedSetTypeOfService(...args) {
    try {
      return setTypeOfService.apply(this, args);
    } catch (error) {
      if (error instanceof Error && 'code' in error && error.code === 'EINVAL') {
        return this;
      }
      throw error;
    }
  };
}

export function keepOutboundFetchOnHttp1() {
  const undiciMajor = Number.parseInt(process.versions.undici ?? '', 10);
  if (!Number.isFinite(undiciMajor) || undiciMajor < 8) {
    return false;
  }
  try {
    const req = createRequire(import.meta.url);
    const undici = req('undici');
    if (!undici || typeof undici.setGlobalDispatcher !== 'function') {
      return false;
    }
    const currentName = undici.getGlobalDispatcher?.()?.constructor?.name;
    if (currentName === 'EnvHttpProxyAgent' && typeof undici.EnvHttpProxyAgent === 'function') {
      undici.setGlobalDispatcher(
        new undici.EnvHttpProxyAgent({
          allowH2: false,
          clientFactory: (origin) => new undici.Pool(origin, { allowH2: false }),
        }),
      );
      return true;
    }
    if (typeof undici.Agent === 'function') {
      undici.setGlobalDispatcher(new undici.Agent({ allowH2: false }));
      return true;
    }
  } catch {}
  return false;
}

function hasProxyEnv(env) {
  return PROXY_ENV_KEYS.some((key) => {
    const val = env[key];
    return typeof val === 'string' && val.trim().length > 0;
  });
}

function parseBoolEnv(raw) {
  if (typeof raw !== 'string') {
    return undefined;
  }
  const normalized = raw.trim().toLowerCase();
  if (['1', 'true', 'yes', 'on'].includes(normalized)) {
    return true;
  }
  if (['0', 'false', 'no', 'off'].includes(normalized)) {
    return false;
  }
  return undefined;
}

export function resolveUseHttp1ForAgent(env = process.env) {
  const explicit = parseBoolEnv(env.MUTEKI_CURSOR_USE_HTTP1);
  if (explicit !== undefined) {
    return explicit;
  }
  const homeDir = env.HOME?.trim() || os.homedir();
  const configDir = env.CURSOR_CONFIG_DIR?.trim()
    ? env.CURSOR_CONFIG_DIR.trim()
    : env.XDG_CONFIG_HOME?.trim()
      ? path.join(env.XDG_CONFIG_HOME.trim(), 'cursor')
      : path.join(homeDir, '.cursor');
  const configPath = path.join(configDir, 'cli-config.json');
  try {
    const raw = fs.readFileSync(configPath, 'utf8');
    const parsed = JSON.parse(raw);
    if (typeof parsed?.network?.useHttp1ForAgent === 'boolean') {
      if (parsed.network.useHttp1ForAgent) {
        return true;
      }
    }
  } catch {}
  if (hasProxyEnv(env) || env.NODE_USE_ENV_PROXY === '1') {
    return true;
  }
  return false;
}

function isCursorShellSpawnFailure(reason) {
  if (typeof reason !== 'object' || reason === null) {
    return false;
  }
  const syscall = reason.syscall;
  const code = reason.code;
  const spawnargs = reason.spawnargs;
  if (typeof syscall !== 'string' || !syscall.startsWith('spawn') || typeof code !== 'string') {
    return false;
  }
  if (!Array.isArray(spawnargs)) {
    return false;
  }
  return spawnargs.some(
    (arg) =>
      typeof arg === 'string' &&
      CURSOR_SHELL_SPAWN_MARKERS.some((marker) => arg.includes(marker)),
  );
}

function isCursorClosedStreamWrite(reason) {
  if (!(reason instanceof Error)) {
    return false;
  }
  if (reason.name === 'WriteIterableClosedError') {
    return true;
  }
  return (
    reason.name === 'ConnectError' &&
    reason.cause instanceof Error &&
    reason.cause.code === 'ERR_STREAM_WRITE_AFTER_END'
  );
}

function isCursorStallAbort(reason) {
  return (
    reason instanceof Error &&
    reason.name === 'AbortError' &&
    typeof reason.stack === 'string' &&
    /^\s+at (?:\S+\.)?onStall\b/m.test(reason.stack)
  );
}

let rejectionGuardInstalled = false;

export function installUnhandledRejectionGuard() {
  if (rejectionGuardInstalled) {
    return;
  }
  rejectionGuardInstalled = true;
  process.on('unhandledRejection', (reason) => {
    if (isCursorShellSpawnFailure(reason)) {
      console.error('Cursor shell spawn failed; worker staying alive:', reason);
      return;
    }
    if (isCursorClosedStreamWrite(reason)) {
      console.error('Cursor SDK wrote to a closed stream; worker staying alive.');
      return;
    }
    if (isCursorStallAbort(reason)) {
      console.error('Cursor SDK aborted a stalled request; worker staying alive.');
      return;
    }
    if (process.listenerCount('unhandledRejection') > 1) {
      return;
    }
    console.error('Unhandled rejection in cursor-sdk-worker:', reason);
    process.exit(1);
  });
}

export function applyOutboundHardening({ protectStdout = true } = {}) {
  const rawStdout = protectStdout ? protectStdoutForNdjson() : process.stdout.write.bind(process.stdout);
  extendConnectionAttemptTimeout();
  ignoreMacosTypeOfServiceEinval();
  keepOutboundFetchOnHttp1();
  installUnhandledRejectionGuard();
  return { rawStdout, useHttp1ForAgent: resolveUseHttp1ForAgent() };
}
