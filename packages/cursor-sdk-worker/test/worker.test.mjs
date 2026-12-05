import assert from 'node:assert/strict';
import { spawn } from 'node:child_process';
import net from 'node:net';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';

import { applyCursorSdkPatches } from '../scripts/patch-sdk.mjs';
import {
  extendConnectionAttemptTimeout,
  ignoreMacosTypeOfServiceEinval,
  resolveUseHttp1ForAgent,
} from '../src/outbound-http.mjs';

const workerRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const workerEntry = path.join(workerRoot, 'src', 'worker.mjs');

test('patch-sdk script is idempotent and verified on @cursor/sdk@1.5.4', () => {
  const first = applyCursorSdkPatches({ checkOnly: true });
  assert.equal(first.sdkVersion, '1.5.4');
  assert.ok(first.applied.length >= 6);
  for (const entry of first.applied) {
    assert.equal(entry.status, 'already_patched');
  }
});

test('outbound http hardening raises connection timeout, guards macOS EINVAL, and detects proxy HTTP/1', () => {
  extendConnectionAttemptTimeout();
  if (typeof net.getDefaultAutoSelectFamilyAttemptTimeout === 'function') {
    assert.ok(net.getDefaultAutoSelectFamilyAttemptTimeout() >= 1000);
  }

  const fakeProto = {
    setTypeOfService(val) {
      if (val === 999) {
        const err = new Error('EINVAL');
        err.code = 'EINVAL';
        throw err;
      }
      return this;
    },
  };
  ignoreMacosTypeOfServiceEinval('darwin', fakeProto);
  const receiver = { ok: true };
  assert.equal(fakeProto.setTypeOfService.call(receiver, 999), receiver);

  assert.equal(resolveUseHttp1ForAgent({}), false);
  assert.equal(resolveUseHttp1ForAgent({ HTTPS_PROXY: 'http://127.0.0.1:10808' }), true);
  assert.equal(
    resolveUseHttp1ForAgent({
      HTTPS_PROXY: 'http://127.0.0.1:10808',
      MUTEKI_CURSOR_USE_HTTP1: '0',
    }),
    false,
  );
});

test('worker responds to ping, keeps stdout pure NDJSON, rejects unauthenticated open, and exits on shutdown', async () => {
  const child = spawn(process.execPath, [workerEntry], {
    cwd: workerRoot,
    env: { ...process.env },
    stdio: ['pipe', 'pipe', 'pipe'],
  });

  const frames = [];
  let buf = '';
  child.stdout.on('data', (chunk) => {
    buf += chunk.toString('utf8');
    let nl;
    while ((nl = buf.indexOf('\n')) >= 0) {
      const line = buf.slice(0, nl).trim();
      buf = buf.slice(nl + 1);
      if (line) {
        frames.push(JSON.parse(line));
      }
    }
  });

  const rpc = (id, method, params = {}) =>
    new Promise((resolve, reject) => {
      const deadline = setTimeout(() => reject(new Error(`RPC timeout: ${method}`)), 10_000);
      const poll = setInterval(() => {
        const idx = frames.findIndex((f) => f.type === 'response' && f.id === id);
        if (idx >= 0) {
          clearTimeout(deadline);
          clearInterval(poll);
          const [match] = frames.splice(idx, 1);
          resolve(match);
        }
      }, 10);
      child.stdin.write(`${JSON.stringify({ id, method, params })}\n`);
    });

  try {
    const ping = await rpc(1, 'ping');
    assert.equal(ping.ok, true);
    assert.equal(ping.result.sdkVersion, '1.5.4');
    assert.equal(ping.result.activeSessions, 0);

    const openFail = await rpc(2, 'open', { cwd: workerRoot, apiKey: '' });
    assert.equal(openFail.ok, false);
    assert.equal(openFail.error.code, 'unauthenticated');

    const pingAfter = await rpc(3, 'ping');
    assert.equal(pingAfter.ok, true);

    const exitPromise =
      child.exitCode !== null
        ? Promise.resolve(child.exitCode)
        : new Promise((resolve) => child.once('exit', resolve));

    const stop = await rpc(4, 'shutdown');
    assert.equal(stop.ok, true);
    assert.equal(stop.result.shutdown, true);

    const exitCode = await exitPromise;
    assert.equal(exitCode, 0);
  } finally {
    if (child.exitCode === null) {
      child.kill('SIGKILL');
    }
  }
});
