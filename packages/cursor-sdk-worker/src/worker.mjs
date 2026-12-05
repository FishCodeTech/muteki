#!/usr/bin/env node
import { AsyncLocalStorage } from 'node:async_hooks';
import fs from 'node:fs';
import path from 'node:path';
import readline from 'node:readline';
import { fileURLToPath } from 'node:url';

import { applyCursorSdkPatches } from '../scripts/patch-sdk.mjs';
import { applyOutboundHardening } from './outbound-http.mjs';

const { rawStdout, useHttp1ForAgent } = applyOutboundHardening({ protectStdout: true });

try {
  applyCursorSdkPatches({ checkOnly: true });
} catch {
  try {
    applyCursorSdkPatches({ checkOnly: false });
  } catch (error) {
    console.error('Failed to verify/apply @cursor/sdk patches:', error);
    process.exit(1);
  }
}

const sdkPkg = JSON.parse(
  fs.readFileSync(
    path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../node_modules/@cursor/sdk/package.json'),
    'utf8',
  ),
);

const { Agent, configureCursorSdk, createAgentPlatform } = await import('@cursor/sdk');
const { SqliteLocalAgentStore } = await import('@cursor/sdk/sqlite');

configureCursorSdk({
  local: {
    useHttp1ForAgent,
    workspaceScanCacheTtlMs: 120_000,
  },
});

const STARTUP_PHASE_HOOK = Symbol.for('@cursor/sdk.startupPhase');
const startupPhaseStorage = new AsyncLocalStorage();
if (typeof globalThis[STARTUP_PHASE_HOOK] !== 'function') {
  globalThis[STARTUP_PHASE_HOOK] = (phase) => {
    if (typeof phase === 'string') {
      startupPhaseStorage.getStore()?.(phase);
    }
  };
}

const CLOSE_GRACE_MS = 3_000;

let writeQueue = Promise.resolve();
let shuttingDown = false;

function writeFrame(frame) {
  const line = `${JSON.stringify(frame)}\n`;
  writeQueue = writeQueue
    .then(
      () =>
        new Promise((resolve) => {
          const ok = rawStdout(line, () => resolve());
          if (ok) resolve();
        }),
    )
    .catch(() => {});
}

function sendResponse(id, result) {
  writeFrame({ type: 'response', id, ok: true, result });
}

function sendErrorResponse(id, method, cause) {
  writeFrame({
    type: 'response',
    id,
    ok: false,
    error: serializeError(method, cause),
  });
}

function sendEvent(sessionId, event, payload, turnId) {
  writeFrame({
    type: 'event',
    sessionId,
    ...(turnId === undefined ? {} : { turnId }),
    event,
    payload,
  });
}

function serializeError(method, cause) {
  const err = cause instanceof Error ? cause : new Error(String(cause ?? 'Unknown Cursor SDK error'));
  const code = typeof err.code === 'string' && err.code ? err.code : undefined;
  const status = typeof err.status === 'number' ? err.status : undefined;
  const name = typeof err.name === 'string' && err.name ? err.name : 'Error';
  const isRetryable = typeof err.isRetryable === 'boolean' ? err.isRetryable : false;
  const rawMessage = typeof err.message === 'string' && err.message.trim() ? err.message.trim() : name;
  return {
    method,
    name,
    message: rawMessage,
    ...(code === undefined ? {} : { code }),
    ...(status === undefined ? {} : { status }),
    isRetryable,
  };
}

function isCancellationError(cause) {
  let current = cause;
  const seen = new Set();
  while (typeof current === 'object' && current !== null && !seen.has(current)) {
    if (current.name === 'AbortError') return true;
    seen.add(current);
    current = current.cause;
  }
  return false;
}

function isActiveRunConflict(cause) {
  return cause instanceof Error && /already has active run/i.test(cause.message);
}

const workspaceStores = new Map();
const storeSerial = new Map();

async function withStoreLock(key, fn) {
  const prev = storeSerial.get(key) ?? Promise.resolve();
  const next = prev.then(fn, fn);
  storeSerial.set(key, next.catch(() => {}));
  return await next;
}

async function acquireWorkspaceStore(workspaceRef) {
  const key = path.resolve(workspaceRef);
  return await withStoreLock(key, async () => {
    const existing = workspaceStores.get(key);
    if (existing) {
      existing.users += 1;
      return existing;
    }
    const opened = await SqliteLocalAgentStore.open({ workspaceRef: key });
    const store = Object.assign(opened, { persistRunEvents: false });
    const lease = { key, store, users: 1 };
    workspaceStores.set(key, lease);
    return lease;
  });
}

async function releaseWorkspaceStore(lease) {
  if (!lease) return;
  await withStoreLock(lease.key, async () => {
    lease.users -= 1;
    if (lease.users > 0) return;
    if (workspaceStores.get(lease.key) === lease) {
      workspaceStores.delete(lease.key);
    }
    try {
      await lease.store.dispose();
    } catch {}
  });
}

let sandboxPrimePromise = null;

async function ensureSandboxSupportPrimed(apiKey, cwd) {
  if (sandboxPrimePromise !== null) {
    await sandboxPrimePromise;
    return;
  }
  sandboxPrimePromise = (async () => {
    try {
      const platform = await createAgentPlatform(cwd ? { workspaceRef: cwd } : {});
      const release = await platform.prewarmLocalWorkspace({
        ...(apiKey ? { apiKey } : {}),
        local: {
          ...(cwd ? { cwd } : {}),
          settingSources: [],
          sandboxOptions: { enabled: true },
        },
      });
      await release();
    } catch {}
  })();
  await sandboxPrimePromise;
}

function buildModelSelection(model) {
  if (!model || typeof model.id !== 'string' || !model.id.trim()) {
    return undefined;
  }
  const rawId = model.id.trim();
  const id = rawId === 'auto' ? 'default' : rawId;
  const params = Array.isArray(model.params)
    ? model.params
        .filter((p) => p && typeof p.id === 'string' && typeof p.value === 'string')
        .map((p) => ({ id: p.id.trim(), value: String(p.value) }))
    : [];
  return {
    id,
    ...(params.length > 0 ? { params } : {}),
    ...(model.maxMode === true ? { maxMode: true } : {}),
  };
}

function buildMcpServers(input) {
  if (!input || typeof input !== 'object' || Array.isArray(input)) {
    return undefined;
  }
  const out = {};
  for (const [name, cfg] of Object.entries(input)) {
    if (!cfg || typeof cfg !== 'object') continue;
    if (cfg.type === 'http' || cfg.type === 'sse' || typeof cfg.url === 'string') {
      out[name] = {
        type: cfg.type === 'sse' ? 'sse' : 'http',
        url: String(cfg.url),
        ...(cfg.headers && typeof cfg.headers === 'object' ? { headers: cfg.headers } : {}),
      };
    } else if (typeof cfg.command === 'string' && cfg.command.trim()) {
      out[name] = {
        type: 'stdio',
        command: cfg.command,
        ...(Array.isArray(cfg.args) ? { args: cfg.args.map(String) } : {}),
        ...(cfg.env && typeof cfg.env === 'object' ? { env: cfg.env } : {}),
        ...(typeof cfg.cwd === 'string' && cfg.cwd ? { cwd: cfg.cwd } : {}),
      };
    }
  }
  return Object.keys(out).length > 0 ? out : undefined;
}

const sessions = new Map();
const openingSessions = new Set();
const pendingClosedSessions = new Set();
let nextSessionSeq = 1;

function withTimeout(promise, ms, fallback = undefined) {
  return Promise.race([
    promise,
    new Promise((resolve) => {
      setTimeout(() => resolve(fallback), ms).unref();
    }),
  ]);
}

async function closeSession(sessionId) {
  if (openingSessions.has(sessionId)) {
    pendingClosedSessions.add(sessionId);
  }
  const session = sessions.get(sessionId);
  if (!session) {
    return;
  }
  sessions.delete(sessionId);
  session.closed = true;
  if (session.activeRun) {
    session.pendingCancel = true;
    if (session.activeRun.run) {
      await withTimeout(
        session.activeRun.run.cancel().catch(() => {}),
        CLOSE_GRACE_MS,
      );
    }
  }
  try {
    session.agent.close();
  } catch {}
  await releaseWorkspaceStore(session.storeLease);
}

async function closeAllSessions() {
  const ids = [...new Set([...sessions.keys(), ...openingSessions])];
  await Promise.all(ids.map((id) => closeSession(id)));
}

async function handleOpen(params) {
  const sessionId = String(params?.sessionId || `cursor-sess-${nextSessionSeq++}`);
  const operation = params?.operation === 'resume' ? 'resume' : 'create';
  const cwd = typeof params?.cwd === 'string' && params.cwd.trim() ? path.resolve(params.cwd) : process.cwd();
  const extraRoots = Array.isArray(params?.extraRoots)
    ? params.extraRoots.filter((r) => typeof r === 'string' && r.trim()).map((r) => path.resolve(r))
    : [];
  const accessMode = params?.accessMode === 'full-access' ? 'full-access' : 'auto';
  const interactionMode = params?.interactionMode === 'plan' ? 'plan' : 'agent';
  const apiKey = typeof params?.apiKey === 'string' ? params.apiKey.trim() : '';
  const model = buildModelSelection(params?.model);
  const mcpServers = buildMcpServers(params?.mcpServers);
  const threadId = typeof params?.threadId === 'string' ? params.threadId : sessionId;
  const storeCwd =
    typeof params?.storeCwd === 'string' && params.storeCwd.trim()
      ? path.resolve(params.storeCwd)
      : undefined;
  const storeWorkspace = operation === 'resume' && storeCwd ? storeCwd : cwd;

  if (!apiKey) {
    const err = new Error('Cursor API key is required for cursor.sdk');
    err.code = 'unauthenticated';
    err.status = 401;
    throw err;
  }
  if (operation === 'resume' && (!params?.agentId || typeof params.agentId !== 'string')) {
    const err = new Error('agentId is required to resume a cursor.sdk session');
    err.code = 'configuration_error';
    throw err;
  }

  openingSessions.add(sessionId);
  let storeLease = null;
  let agent = null;
  try {
    if (accessMode === 'full-access') {
      await ensureSandboxSupportPrimed(apiKey, cwd);
    }
    storeLease = await acquireWorkspaceStore(storeWorkspace);
    const enablePlugins = ['1', 'true', 'yes', 'on'].includes(
      (process.env.MUTEKI_CURSOR_ENABLE_PLUGINS ?? '').trim().toLowerCase(),
    );
    const settingSources =
      accessMode === 'full-access'
        ? (enablePlugins ? ['project', 'user', 'team', 'mdm', 'plugins'] : ['project', 'user', 'team', 'mdm'])
        : (enablePlugins ? ['user', 'team', 'mdm', 'plugins'] : ['user', 'team', 'mdm']);
    const localOptions = {
      cwd,
      ...(extraRoots.length > 0 ? { dirs: [cwd, ...extraRoots] } : {}),
      store: storeLease.store,
      autoReview: accessMode === 'auto',
      sandboxOptions: { enabled: accessMode === 'auto' },
      settingSources,
      enableAgentRetries: true,
      onConnectionStateChange: (state) => {
        const live = sessions.get(sessionId);
        if (!live || live.closed) return;
        sendEvent(sessionId, 'connectionState', state, live.activeRun?.turnId);
      },
    };
    const agentOptions = {
      apiKey,
      name: `Muteki ${threadId}`,
      mode: interactionMode,
      ...(model === undefined ? {} : { model }),
      ...(mcpServers === undefined ? {} : { mcpServers }),
      local: localOptions,
    };

    if (operation === 'resume') {
      if (storeWorkspace !== cwd) {
        const platform = await createAgentPlatform({
          workspaceRef: storeWorkspace,
          localStore: storeLease.store,
        });
        agent = await platform.resumeAgent(params.agentId, agentOptions);
      } else {
        agent = await Agent.resume(params.agentId, agentOptions);
      }
    } else {
      agent = await Agent.create(agentOptions);
    }

    if (pendingClosedSessions.delete(sessionId)) {
      try {
        agent.close();
      } catch {}
      const aborted = new Error('Cursor session was closed while opening.');
      aborted.name = 'AbortError';
      throw aborted;
    }

    sessions.set(sessionId, {
      sessionId,
      agent,
      apiKey,
      cwd,
      storeWorkspace,
      storeLease,
      model,
      mode: interactionMode,
      mcpServers,
      abandonedRunRecoveryAvailable: operation === 'resume',
      activeRun: null,
      pendingCancel: false,
      closed: false,
    });
    return {
      sessionId,
      agentId: agent.agentId,
      model: agent.model ?? model ?? null,
    };
  } catch (error) {
    pendingClosedSessions.delete(sessionId);
    await releaseWorkspaceStore(storeLease);
    throw error;
  } finally {
    openingSessions.delete(sessionId);
  }
}

async function recoverAbandonedRunIfAny(session) {
  const runList = [];
  let cursor;
  do {
    const page = await Agent.listRuns(session.agent.agentId, {
      runtime: 'local',
      cwd: session.storeWorkspace,
      store: session.storeLease.store,
      ...(cursor === undefined ? {} : { cursor }),
    });
    for (const item of page.items) {
      if (item.status === 'running') {
        runList.push(item);
      }
    }
    cursor = page.nextCursor;
  } while (cursor !== undefined);
  const latest = runList.at(-1);
  if (!latest) return false;
  await Agent.cancelRun(latest.id, {
    runtime: 'local',
    cwd: session.storeWorkspace,
    store: session.storeLease.store,
  });
  return true;
}

async function handleSend(params) {
  const sessionId = String(params?.sessionId ?? '');
  const session = sessions.get(sessionId);
  if (!session || session.closed) {
    throw new Error(`Cursor SDK session "${sessionId}" is not open.`);
  }
  if (session.activeRun) {
    const err = new Error('Cursor SDK session already has an active run.');
    err.code = 'agent_busy';
    throw err;
  }
  const turnId = String(params?.turnId || `turn-${Date.now()}`);
  const mode = params?.interactionMode === 'plan' ? 'plan' : params?.interactionMode === 'default' ? 'agent' : session.mode;
  session.mode = mode;
  const model = params?.model !== undefined ? buildModelSelection(params.model) : session.model;
  if (model !== undefined) {
    session.model = model;
  }
  const mcpServers = params?.mcpServers !== undefined ? buildMcpServers(params.mcpServers) : session.mcpServers;
  const summarize = params?.summarize === true;
  const resumeTurn = params?.resume === true;
  const rawMessage = params?.message;
  let sdkMessage;
  if (typeof rawMessage === 'string') {
    sdkMessage = rawMessage;
  } else if (rawMessage && typeof rawMessage === 'object') {
    const text = typeof rawMessage.text === 'string' ? rawMessage.text : '';
    const images = Array.isArray(rawMessage.images)
      ? rawMessage.images.filter(
          (img) => img && typeof img.data === 'string' && typeof img.mimeType === 'string',
        )
      : [];
    sdkMessage = images.length > 0 ? { text, images } : text;
  } else {
    sdkMessage = '';
  }

  let callbacksReady = false;
  const pendingUpdates = [];
  let callbackChain = Promise.resolve();
  let callbackFailure = null;
  let runRef = null;

  const dispatchUpdate = (update) => {
    callbackChain = callbackChain
      .then(() => {
        if (callbackFailure !== null || session.closed) return;
        sendEvent(sessionId, 'delta', { update }, turnId);
      })
      .catch((cause) => {
        callbackFailure ??= cause;
      });
    return callbackChain;
  };

  session.pendingCancel = false;
  session.activeRun = { turnId, run: null };

  const startSdkRun = () => {
    if (summarize) {
      return session.agent.summarize();
    }
    const sendOptions = {
      ...(model === undefined ? {} : { model }),
      mode,
      ...(mcpServers === undefined ? {} : { mcpServers }),
      ...(typeof params?.idempotencyKey === 'string' && params.idempotencyKey
        ? { idempotencyKey: params.idempotencyKey }
        : {}),
      onDelta: async ({ update }) => {
        if (!callbacksReady) {
          pendingUpdates.push(update);
          return;
        }
        await dispatchUpdate(update);
      },
    };
    if (resumeTurn) {
      if (typeof session.agent.resumeTurn !== 'function') {
        throw new Error('This Cursor SDK agent cannot resume turns.');
      }
      return session.agent.resumeTurn(sendOptions);
    }
    return session.agent.send(sdkMessage, sendOptions);
  };

  const invokeStart = () =>
    startupPhaseStorage.run((phase) => {
      if (!session.closed && !session.pendingCancel) {
        sendEvent(sessionId, 'startupPhase', { phase }, turnId);
      }
    }, startSdkRun);

  let run;
  try {
    try {
      run = await invokeStart();
    } catch (firstError) {
      if (!resumeTurn && session.abandonedRunRecoveryAvailable && isActiveRunConflict(firstError)) {
        session.abandonedRunRecoveryAvailable = false;
        const recovered = await recoverAbandonedRunIfAny(session);
        if (!recovered) throw firstError;
        run = await invokeStart();
      } else {
        throw firstError;
      }
    }
    session.abandonedRunRecoveryAvailable = false;
    runRef = run;
    if (session.closed || session.pendingCancel) {
      session.pendingCancel = false;
      session.activeRun = null;
      await withTimeout(run.cancel().catch(() => {}), CLOSE_GRACE_MS);
      const aborted = new Error('Cursor run was cancelled while starting.');
      aborted.name = 'AbortError';
      throw aborted;
    }
    session.activeRun = { turnId, run };
  } catch (error) {
    session.activeRun = null;
    session.pendingCancel = false;
    throw error;
  }

  sendEvent(sessionId, 'turnAccepted', { turnId, runId: run.id, agentId: run.agentId }, turnId);
  callbacksReady = true;
  for (const update of pendingUpdates) {
    await dispatchUpdate(update);
  }

  void (async () => {
    try {
      const result = await runRef.wait();
      await callbackChain;
      if (callbackFailure !== null) {
        throw callbackFailure;
      }
      sendEvent(
        sessionId,
        'runDone',
        {
          turnId,
          ok: true,
          result: {
            id: result.id,
            status: result.status,
            result: result.result ?? null,
            error: result.error ?? null,
            model: result.model ?? null,
            durationMs: result.durationMs ?? null,
            usage: result.usage ?? null,
          },
        },
        turnId,
      );
    } catch (error) {
      await callbackChain.catch(() => {});
      sendEvent(
        sessionId,
        'runDone',
        {
          turnId,
          ok: false,
          cancelled: isCancellationError(error),
          error: serializeError('run.wait', error),
        },
        turnId,
      );
    } finally {
      if (session.activeRun?.run === runRef) {
        session.activeRun = null;
      }
    }
  })();

  return { turnId, runId: run.id, agentId: run.agentId };
}

async function handleSteer(params) {
  const sessionId = String(params?.sessionId ?? '');
  const session = sessions.get(sessionId);
  if (!session || !session.activeRun?.run) {
    return { outcome: 'revert_to_followup' };
  }
  const run = session.activeRun.run;
  if (typeof run.steer !== 'function') {
    return { outcome: 'revert_to_followup' };
  }
  const res = await run.steer(String(params?.text ?? ''));
  if (typeof res === 'string') {
    return { outcome: res };
  }
  return { outcome: res?.outcome ?? 'revert_to_followup' };
}

async function handleCancel(params) {
  const sessionId = String(params?.sessionId ?? '');
  const session = sessions.get(sessionId);
  if (!session || !session.activeRun) {
    return { cancelled: false };
  }
  const run = session.activeRun.run;
  if (!run) {
    session.pendingCancel = true;
    return { cancelled: true, pending: true };
  }
  try {
    await run.cancel();
  } catch (error) {
    if (!isCancellationError(error)) {
      throw error;
    }
  }
  return { cancelled: true };
}

async function handleSetOptions(params) {
  const sessionId = String(params?.sessionId ?? '');
  const session = sessions.get(sessionId);
  if (!session || session.closed) {
    throw new Error(`Cursor SDK session "${sessionId}" is not open.`);
  }
  if (params?.model !== undefined) {
    const nextModel = buildModelSelection(params.model);
    if (nextModel !== undefined) {
      session.model = nextModel;
    }
  }
  if (params?.interactionMode === 'plan' || params?.interactionMode === 'default' || params?.interactionMode === 'agent') {
    session.mode = params.interactionMode === 'plan' ? 'plan' : 'agent';
  }
  if (params?.mcpServers !== undefined) {
    session.mcpServers = buildMcpServers(params.mcpServers);
  }
  return {
    sessionId,
    model: session.model ?? null,
    mode: session.mode,
  };
}

async function handleRequest(frame) {
  const id = frame?.id;
  const method = String(frame?.method ?? '');
  const params = frame?.params ?? {};

  if (shuttingDown && !['close', 'shutdown', 'ping'].includes(method)) {
    sendErrorResponse(id, method, new Error('Cursor SDK worker is shutting down.'));
    return;
  }

  try {
    switch (method) {
      case 'ping':
        sendResponse(id, {
          ok: true,
          pid: process.pid,
          nodeVersion: process.version,
          sdkVersion: sdkPkg.version,
          useHttp1ForAgent,
          activeSessions: sessions.size,
        });
        return;
      case 'open':
        sendResponse(id, await handleOpen(params));
        return;
      case 'send':
      case 'summarize':
        sendResponse(id, await handleSend({ ...params, ...(method === 'summarize' ? { summarize: true } : {}) }));
        return;
      case 'steer':
        sendResponse(id, await handleSteer(params));
        return;
      case 'cancel':
        sendResponse(id, await handleCancel(params));
        return;
      case 'setOptions':
        sendResponse(id, await handleSetOptions(params));
        return;
      case 'close':
        await closeSession(String(params?.sessionId ?? ''));
        sendResponse(id, { closed: true });
        return;
      case 'shutdown':
        shuttingDown = true;
        await closeAllSessions();
        sendResponse(id, { shutdown: true });
        await writeQueue;
        process.exit(0);
        return;
      default: {
        const err = new Error(`Unsupported worker method "${method}"`);
        err.code = 'unsupported_method';
        throw err;
      }
    }
  } catch (error) {
    sendErrorResponse(id, method, error);
  }
}

const shutdownOnce = async () => {
  if (shuttingDown) return;
  shuttingDown = true;
  await closeAllSessions();
  await writeQueue;
  process.exit(0);
};

process.on('SIGTERM', () => void shutdownOnce());
process.on('SIGINT', () => void shutdownOnce());

const rl = readline.createInterface({
  input: process.stdin,
  crlfDelay: Infinity,
});

rl.on('line', (line) => {
  const trimmed = line.trim();
  if (!trimmed) return;
  let frame;
  try {
    frame = JSON.parse(trimmed);
  } catch (error) {
    console.error('Invalid JSON frame on cursor-sdk-worker stdin:', error);
    return;
  }
  void handleRequest(frame);
});

rl.on('close', () => {
  void shutdownOnce();
});
