import assert from 'node:assert/strict';
import fs from 'node:fs';
import { createRequire } from 'node:module';
import path from 'node:path';
import vm from 'node:vm';
import { fileURLToPath } from 'node:url';

const frontendRoot = fileURLToPath(new URL('../', import.meta.url));
const repoRoot = path.resolve(frontendRoot, '../..');
const req = createRequire(path.join(frontendRoot, 'package.json'));
const ts = req('typescript');
const fc = req('fast-check');

const numRuns = Math.max(20, Number.parseInt(process.env.MUTEKI_FASTCHECK_RUNS || '100', 10) || 100);
const moduleCache = new Map();

function resolveTsFile(baseDir, specifier) {
  let target;
  if (specifier.startsWith('@/')) {
    target = path.join(frontendRoot, specifier.slice(2));
  } else if (specifier === '@muteki/ui/engines/shiki') {
    target = path.join(repoRoot, 'packages/muteki-ui/src/engines/shiki.ts');
  } else if (specifier.startsWith('.')) {
    target = path.resolve(baseDir, specifier);
  } else {
    return null;
  }
  const candidates = [
    target,
    `${target}.ts`,
    `${target}.tsx`,
    `${target}.js`,
    path.join(target, 'index.ts'),
    path.join(target, 'index.tsx'),
  ];
  for (const candidate of candidates) {
    if (fs.existsSync(candidate) && fs.statSync(candidate).isFile()) return candidate;
  }
  throw new Error(`Cannot resolve TypeScript module "${specifier}" from "${baseDir}"`);
}

function loadTsModule(filePath, extraGlobals = null, cache = moduleCache) {
  const canonical = path.resolve(filePath);
  if (cache.has(canonical)) return cache.get(canonical).exports;
  const mod = { exports: {} };
  cache.set(canonical, mod);
  const source = fs.readFileSync(canonical, 'utf8');
  const transpiled = ts.transpileModule(source, {
    fileName: canonical,
    compilerOptions: {
      module: ts.ModuleKind.CommonJS,
      target: ts.ScriptTarget.ES2022,
      esModuleInterop: true,
      isolatedModules: true,
    },
  }).outputText;

  const localRequire = (specifier) => {
    const resolved = resolveTsFile(path.dirname(canonical), specifier);
    if (resolved) return loadTsModule(resolved, extraGlobals, cache);
    return req(specifier);
  };
  const context = {
    module: mod,
    exports: mod.exports,
    require: localRequire,
    __filename: canonical,
    __dirname: path.dirname(canonical),
    console,
    process,
    Date,
    Math,
    JSON,
    Number,
    String,
    Boolean,
    Array,
    Object,
    Map,
    Set,
    WeakMap,
    RegExp,
    Error,
    URL,
    URLSearchParams,
    TextEncoder,
    TextDecoder,
    Uint8Array,
    Uint32Array,
    DataView,
    ArrayBuffer,
    setTimeout,
    clearTimeout,
    setInterval,
    clearInterval,
    queueMicrotask,
    AbortController,
    AbortSignal,
    Event,
    CustomEvent,
    crypto: globalThis.crypto,
    performance: globalThis.performance,
    structuredClone: globalThis.structuredClone,
    ...(extraGlobals || {}),
  };
  vm.runInNewContext(transpiled, context, { filename: canonical });
  return mod.exports;
}

function runProp(name, arbitrary, predicate) {
  fc.assert(fc.property(arbitrary, predicate), { numRuns });
  console.log(`PASS  [frontend-mem-prop] ${name} (${numRuns} runs)`);
}

const {
  HAST_CACHE_LIMITS,
  createBoundedTextCache,
} = loadTsModule(path.join(frontendRoot, 'components/chat/markdown/hastCache.ts'));

const {
  SHIKI_CACHE_MAX_CHARS,
  SHIKI_CACHE_MAX_ENTRIES,
  createShikiTokenCache,
} = loadTsModule(path.join(repoRoot, 'packages/muteki-ui/src/engines/shiki.ts'));

const {
  MAX_TOOL_PROGRESS_CHARS,
  appendBoundedToolOutput,
  buildConversationTurnChangesMap,
  buildConversationTurnFold,
  buildConversationTurnRetryMap,
  buildConversationTurnRuntimeMap,
  buildConversationTurnTimingMap,
  truncateToolOutput,
} = loadTsModule(path.join(frontendRoot, 'components/conversation/conversationEventViews.ts'));

const {
  CONVERSATION_VIEW_MAX_ARTIFACTS,
  CONVERSATION_VIEW_MAX_MESSAGES,
  CONVERSATION_VIEW_MAX_TURNS,
  mergeConversationView,
  patchContextWindowFromEvents,
} = loadTsModule(path.join(frontendRoot, 'lib/useConversation.ts'));

const {
  MAX_TASK_RECEIPTS,
  compactReceiptSnapshot,
  trimTaskReceipts,
} = loadTsModule(path.join(frontendRoot, 'lib/task-center.ts'));

const {
  hasThreadsListMeaningfulChange,
} = loadTsModule(path.join(frontendRoot, 'lib/conversationInbox.ts'));

const {
  readWorktreeChangesEntry,
  requestWorktreeChanges,
  resetWorktreeChangesStore,
  worktreeChangesCacheKey,
} = loadTsModule(path.join(frontendRoot, 'lib/threadWorktreeChangesStore.ts'));

const { emptyDeck } = loadTsModule(path.join(frontendRoot, 'lib/run-events/state.ts'));
const { reduce } = loadTsModule(path.join(frontendRoot, 'lib/run-events/reduce.ts'));
const { EventType } = loadTsModule(path.join(frontendRoot, 'lib/run-events/types.ts'));
const { classifyHitlRequest } = loadTsModule(path.join(frontendRoot, 'lib/run-events/hitl.ts'));

runProp(
  'hastCache_enforces_entry_and_total_char_budgets_with_lru',
  fc.record({
    maxEntries: fc.integer({ min: 2, max: 16 }),
    maxTotalChars: fc.integer({ min: 50, max: 400 }),
    maxEntryChars: fc.integer({ min: 20, max: 250 }),
    ops: fc.array(
      fc.oneof(
        fc.record({
          kind: fc.constant('set'),
          key: fc.stringMatching(/^k[0-9]{1,2}$/),
          chars: fc.integer({ min: 0, max: 500 }),
        }),
        fc.record({
          kind: fc.constant('get'),
          key: fc.stringMatching(/^k[0-9]{1,2}$/),
        }),
      ),
      { minLength: 1, maxLength: 80 },
    ),
  }),
  ({ maxEntries, maxTotalChars, maxEntryChars, ops }) => {
    const cache = createBoundedTextCache({ maxEntries, maxTotalChars, maxEntryChars });
    const expectedWeights = new Map();
    for (const op of ops) {
      if (op.kind === 'get') {
        const val = cache.get(op.key);
        if (expectedWeights.has(op.key)) {
          assert.notEqual(val, undefined);
          const weight = expectedWeights.get(op.key);
          expectedWeights.delete(op.key);
          expectedWeights.set(op.key, weight);
        } else {
          assert.equal(val, undefined);
        }
      } else {
        const inserted = cache.set(op.key, { id: op.key, chars: op.chars }, op.chars);
        const oversized = op.chars > maxEntryChars || op.chars > maxTotalChars;
        assert.equal(inserted, !oversized);
        if (!oversized) {
          expectedWeights.delete(op.key);
          let sum = 0;
          for (const w of expectedWeights.values()) sum += w;
          while (expectedWeights.size > 0 && (expectedWeights.size >= maxEntries || sum + op.chars > maxTotalChars)) {
            const oldest = expectedWeights.keys().next().value;
            sum -= expectedWeights.get(oldest);
            expectedWeights.delete(oldest);
          }
          expectedWeights.set(op.key, op.chars);
        }
      }
      assert.ok(cache.size <= maxEntries);
      assert.ok(cache.totalChars <= maxTotalChars);
      assert.ok(cache.totalChars >= 0);
      assert.equal(cache.size, expectedWeights.size);
      let expectedTotal = 0;
      for (const w of expectedWeights.values()) expectedTotal += w;
      assert.equal(cache.totalChars, expectedTotal);
    }
    assert.ok(HAST_CACHE_LIMITS.maxEntries <= 120);
    assert.ok(HAST_CACHE_LIMITS.maxTotalChars <= 4_000_000);
  },
);

runProp(
  'shikiCache_enforces_entry_and_total_char_budgets_with_lru',
  fc.record({
    maxEntries: fc.integer({ min: 2, max: 12 }),
    maxTotalChars: fc.integer({ min: 40, max: 300 }),
    ops: fc.array(
      fc.oneof(
        fc.record({
          kind: fc.constant('set'),
          key: fc.stringMatching(/^s[0-9]{1,2}$/),
          chars: fc.integer({ min: 1, max: 400 }),
        }),
        fc.record({
          kind: fc.constant('get'),
          key: fc.stringMatching(/^s[0-9]{1,2}$/),
        }),
      ),
      { minLength: 1, maxLength: 60 },
    ),
  }),
  ({ maxEntries, maxTotalChars, ops }) => {
    const cache = createShikiTokenCache(maxEntries, maxTotalChars);
    for (const op of ops) {
      if (op.kind === 'get') {
        cache.get(op.key);
      } else {
        const inserted = cache.set(op.key, [[{ content: op.key }]], op.chars);
        assert.equal(inserted, op.chars <= maxTotalChars);
      }
      assert.ok(cache.size <= maxEntries);
      assert.ok(cache.totalChars <= maxTotalChars);
      assert.ok(cache.totalChars >= 0);
    }
    assert.ok(SHIKI_CACHE_MAX_ENTRIES <= 80);
    assert.ok(SHIKI_CACHE_MAX_CHARS <= 4_000_000);
  },
);

runProp(
  'toolProgress_outputSummary_stays_bounded_and_preserves_head_and_tail',
  fc.record({
    maxChars: fc.integer({ min: 64, max: 512 }),
    chunks: fc.array(fc.string({ minLength: 1, maxLength: 120 }), { minLength: 1, maxLength: 40 }),
  }),
  ({ maxChars, chunks }) => {
    let acc = '';
    const full = chunks.join('');
    for (const chunk of chunks) {
      acc = appendBoundedToolOutput(acc, chunk, maxChars);
      assert.ok(acc.length <= maxChars, `output exceeded cap: ${acc.length} > ${maxChars}`);
    }
    if (full.length <= maxChars) {
      assert.equal(acc, full);
    } else {
      const marker = '\n… (已省略中间输出) …\n';
      const headChars = Math.floor((maxChars - marker.length) / 3);
      const tailChars = maxChars - marker.length - headChars;
      assert.equal(acc.slice(0, headChars), full.slice(0, headChars));
      assert.equal(acc.slice(-tailChars), full.slice(-tailChars));
      assert.equal(acc.split(marker).length - 1, 1);
    }
    const truncated = truncateToolOutput(full, maxChars);
    assert.ok(truncated.length <= maxChars);

    const events = [
      { event_type: 'core.tool.started', seq: 1, payload: { turn_id: 't1', tool_call_id: 'c1', name: 'bash' } },
      ...chunks.map((chunk, i) => ({
        event_type: 'core.tool.progress',
        seq: i + 2,
        payload: { turn_id: 't1', tool_call_id: 'c1', chunk },
      })),
    ];
    const fold = buildConversationTurnFold(events);
    const toolSegment = fold.segmentsByTurn.t1.find((s) => s.kind === 'tools');
    assert.ok(toolSegment && toolSegment.kind === 'tools');
    assert.ok(toolSegment.tools[0].outputSummary.length <= MAX_TOOL_PROGRESS_CHARS);
  },
);

runProp(
  'turnMaps_sorted_option_matches_unsorted_builders',
  fc.array(
    fc.record({
      seq: fc.integer({ min: 1, max: 500 }),
      turnId: fc.constantFrom('t1', 't2', 't3'),
      kind: fc.constantFrom(
        'core.turn.started',
        'core.turn.timing',
        'core.turn.completed',
        'core.turn.retry_scheduled',
        'core.turn.changes_updated',
        'core.thread.runtime_switched',
      ),
      model: fc.constantFrom('gpt-5', 'claude-4', 'gemini-2.5'),
      ms: fc.integer({ min: 10, max: 5000 }),
    }),
    { minLength: 1, maxLength: 40 },
  ),
  (specs) => {
    const seen = new Set();
    const unsorted = [];
    for (const item of specs) {
      if (seen.has(item.seq)) continue;
      seen.add(item.seq);
      unsorted.push({
        event_type: item.kind,
        seq: item.seq,
        occurred_at: new Date(1_760_000_000_000 + item.seq * 1000).toISOString(),
        payload: {
          turn_id: item.turnId,
          model: item.model,
          duration_ms: item.ms,
          tool_ms: item.ms,
          wall_ms: item.ms + 5,
          retry_at: item.seq % 2 === 0 ? '2026-12-03T00:00:00Z' : '',
          completeness: item.seq % 2 === 0 ? 'complete' : 'partial',
        },
      });
    }
    const sorted = [...unsorted].sort((a, b) => a.seq - b.seq);
    assert.deepEqual(
      buildConversationTurnRuntimeMap(sorted, { sorted: true }),
      buildConversationTurnRuntimeMap(unsorted),
    );
    assert.deepEqual(
      buildConversationTurnTimingMap(sorted, { sorted: true }),
      buildConversationTurnTimingMap(unsorted),
    );
    assert.deepEqual(
      buildConversationTurnRetryMap(sorted, { sorted: true }),
      buildConversationTurnRetryMap(unsorted),
    );
    assert.deepEqual(
      buildConversationTurnChangesMap(sorted, { sorted: true }),
      buildConversationTurnChangesMap(unsorted),
    );
  },
);

function makeView(threadId, count, startSeq, options = {}) {
  const messages = [];
  const turns = [];
  const artifacts = [];
  for (let i = 0; i < count; i += 1) {
    const seq = startSeq + i;
    const turnId = `turn-${seq}`;
    turns.push({ turn_id: turnId, seq, kind: 'user', status: 'completed', text: `u-${seq}` });
    messages.push({
      message_id: `msg-${seq}`,
      turn_id: turnId,
      role: i % 2 === 0 ? 'user' : 'assistant',
      text: `text-${seq}`,
      stream_seq: seq,
    });
    artifacts.push({
      artifact_id: `art-${seq}`,
      turn_id: turnId,
      name: `file-${seq}.txt`,
    });
  }
  const oldest = messages[0]?.stream_seq ?? null;
  const newest = messages[messages.length - 1]?.stream_seq ?? null;
  return {
    thread: { thread_id: threadId, title: 'T', mode: 'conversation' },
    runtime: { adapter_id: 'pi', instance_id: 'default' },
    state: {
      status: 'idle',
      current_generation: 1,
      head_stream_seq: newest ?? 0,
      running_turn_id: options.runningTurnId ?? null,
    },
    messages,
    turns,
    artifacts,
    queue: [],
    watermark: newest ?? 0,
    event_watermark: newest ?? 0,
    messages_page: {
      limit: 24,
      oldest_stream_seq: oldest,
      newest_stream_seq: newest,
      oldest_message_id: messages[0]?.message_id ?? null,
      newest_message_id: messages[messages.length - 1]?.message_id ?? null,
      has_more_before: Boolean(options.hasMoreBefore),
      has_more_after: Boolean(options.hasMoreAfter),
      around_message_id: options.aroundMessageId,
    },
  };
}

runProp(
  'mergeConversationView_evicts_at_live_tail_and_preserves_history_navigation',
  fc.record({
    batches: fc.integer({ min: 3, max: 18 }),
    stepSize: fc.integer({ min: 1, max: 5 }),
    windowSize: fc.integer({ min: 6, max: 12 }),
    maxMessages: fc.integer({ min: 8, max: 24 }),
    maxTurns: fc.integer({ min: 6, max: 20 }),
    maxArtifacts: fc.integer({ min: 6, max: 20 }),
  }),
  ({ batches, stepSize, windowSize, maxMessages, maxTurns, maxArtifacts }) => {
    let view = makeView('th-1', windowSize, 1);
    let total = windowSize;
    for (let b = 0; b < batches; b += 1) {
      total += stepSize;
      const startSeq = Math.max(1, total - windowSize + 1);
      const count = total - startSeq + 1;
      const next = makeView('th-1', count, startSeq, {
        hasMoreBefore: startSeq > 1,
        runningTurnId: `turn-${total}`,
      });
      view = mergeConversationView(view, next, { maxMessages, maxTurns, maxArtifacts });
      assert.ok(view.messages.length <= maxMessages);
      assert.ok(view.artifacts.length <= maxArtifacts);
      assert.equal(view.messages[view.messages.length - 1].stream_seq, total);
      assert.equal(view.messages_page.has_more_after, false);
      if (total > maxMessages) {
        assert.equal(view.messages_page.has_more_before, true);
        assert.equal(view.messages_page.oldest_stream_seq, view.messages[0].stream_seq);
        assert.equal(view.messages_page.oldest_message_id, view.messages[0].message_id);
      }
      const turnIds = new Set(view.turns.map((t) => t.turn_id));
      for (const msg of view.messages) {
        if (msg.turn_id) assert.equal(turnIds.has(msg.turn_id), true);
      }
      assert.equal(turnIds.has(`turn-${total}`), true);
    }

    const aroundPrev = makeView('th-1', 25, 1, { hasMoreAfter: true, aroundMessageId: 'msg-10' });
    const tipNext = makeView('th-1', 10, 40, { hasMoreBefore: true });
    const aroundMerged = mergeConversationView(aroundPrev, tipNext, { maxMessages: 10, maxTurns: 10, maxArtifacts: 10 });
    assert.equal(aroundMerged.messages_page.has_more_after, true);
    assert.ok(aroundMerged.messages.some((m) => m.message_id === 'msg-10'));
    assert.ok(CONVERSATION_VIEW_MAX_MESSAGES > 0 && CONVERSATION_VIEW_MAX_TURNS > 0 && CONVERSATION_VIEW_MAX_ARTIFACTS > 0);

    const deepPrev = makeView('th-1', 460, 1, { hasMoreBefore: false });
    const deepNext = makeView('th-1', 24, 440, { hasMoreBefore: true });
    const preserved = mergeConversationView(deepPrev, deepNext, { preserveOlderHistory: true });
    assert.equal(preserved.messages.length, 463);
    assert.equal(preserved.messages[0].stream_seq, 1);
    assert.equal(preserved.messages_page.has_more_before, false);
  },
);

runProp(
  'patchContextWindowFromEvents_updates_locally_and_filters_subagents',
  fc.record({
    used: fc.integer({ min: 0, max: 500_000 }),
    limit: fc.integer({ min: 1024, max: 2_000_000 }),
    subagentUsed: fc.integer({ min: 1, max: 100_000 }),
  }),
  ({ used, limit, subagentUsed }) => {
    const initial = {
      total: 100,
      limit: 128_000,
      zones: [{ label: 'system', tokens: 50 }],
      compacted: [],
      compact_status: 'idle',
      source: 'server',
    };
    const events = [
      {
        event_type: 'core.usage.updated',
        seq: 10,
        occurred_at: '2026-12-03T00:00:01Z',
        payload: { turn_id: 'turn-1', usage: { context_used: used, model_context_window: limit } },
      },
      {
        event_type: 'core.usage.updated',
        seq: 11,
        payload: { turn_id: 'turn-1', agent_id: 'child-1', usage: { context_used: subagentUsed, model_context_window: 999 } },
      },
      {
        event_type: 'core.usage.updated',
        seq: 12,
        payload: { turn_id: 'turn-1', usage_scope: 'background', usage: { context_used: subagentUsed } },
      },
      {
        event_type: 'core.usage.updated',
        seq: 13,
        payload: { turn_id: 'turn-other', usage: { context_used: subagentUsed } },
      },
    ];
    const patched = patchContextWindowFromEvents(initial, events, 'turn-1');
    assert.equal(patched.total, used);
    assert.equal(patched.limit, limit);
    assert.deepEqual(patched.zones, initial.zones);
    assert.equal(patched.compact_status, 'idle');
    const idempotent = patchContextWindowFromEvents(patched, [events[0]], 'turn-1');
    assert.equal(idempotent, patched);
  },
);

runProp(
  'taskCenter_caps_receipts_and_strips_oversized_payloads',
  fc.record({
    count: fc.integer({ min: 1, max: 260 }),
    blobSize: fc.integer({ min: 0, max: 10_000 }),
    errorLen: fc.integer({ min: 0, max: 4000 }),
  }),
  ({ count, blobSize, errorLen }) => {
    const rows = Array.from({ length: count }, (_, idx) => ({
      commandId: `cmd-${String(idx).padStart(4, '0')}`,
      label: `op-${idx}`,
      domain: 'conversation',
      state: 'completed',
      createdAt: 1000 + idx,
      updatedAt: 2000 + idx,
    }));
    const trimmed = trimTaskReceipts(rows);
    assert.ok(trimmed.length <= MAX_TASK_RECEIPTS);
    if (count > MAX_TASK_RECEIPTS) {
      assert.equal(trimmed.length, MAX_TASK_RECEIPTS);
      assert.equal(trimmed[0].commandId, `cmd-${String(count - MAX_TASK_RECEIPTS).padStart(4, '0')}`);
      assert.equal(trimmed[trimmed.length - 1].commandId, `cmd-${String(count - 1).padStart(4, '0')}`);
    }
    const bigBlob = 'x'.repeat(blobSize);
    const compacted = compactReceiptSnapshot({
      command_id: 'cmd-big',
      state: 'completed',
      output: { data: bigBlob },
      error: { code: 'E_BIG', message: 'e'.repeat(errorLen) },
    });
    if (blobSize > 4096) {
      assert.equal(compacted.output, undefined);
    }
    assert.ok(String(compacted.error.message).length <= 1501);
  },
);

runProp(
  'inbox_list_change_detector_ignores_streaming_chatter_and_detects_structural_changes',
  fc.record({
    seqA: fc.integer({ min: 1, max: 10_000 }),
    seqB: fc.integer({ min: 1, max: 10_000 }),
    unreadChanged: fc.boolean(),
    statusChanged: fc.boolean(),
  }),
  ({ seqA, seqB, unreadChanged, statusChanged }) => {
    const base = [{
      thread_id: 'th-1',
      title: 'Chat',
      mode: 'conversation',
      updated_at: `2026-12-03T00:00:${String(seqA % 60).padStart(2, '0')}Z`,
      state: { status: 'running', running_turn_id: 'turn-1', unread: false, head_stream_seq: seqA, usage: { total_tokens: seqA } },
    }];
    const chatterOnly = [{
      ...base[0],
      updated_at: `2026-12-03T00:01:${String(seqB % 60).padStart(2, '0')}Z`,
      state: { ...base[0].state, head_stream_seq: seqB, usage: { total_tokens: seqB } },
    }];
    assert.equal(hasThreadsListMeaningfulChange(base, chatterOnly), false);
    if (unreadChanged || statusChanged) {
      const meaningful = [{
        ...base[0],
        state: {
          ...base[0].state,
          unread: unreadChanged ? true : base[0].state.unread,
          status: statusChanged ? 'idle' : base[0].state.status,
        },
      }];
      assert.equal(hasThreadsListMeaningfulChange(base, meaningful), true);
    }
  },
);

runProp(
  'hitlRequests_cap_never_drops_pending_even_past_100',
  fc.record({
    pendingCount: fc.integer({ min: 95, max: 115 }),
    resolvedCount: fc.integer({ min: 1, max: 20 }),
  }),
  ({ pendingCount, resolvedCount }) => {
    let deck = emptyDeck('run-hitl-cap');
    let seq = 1;
    for (let i = 0; i < resolvedCount; i += 1) {
      const id = `res-${i}`;
      deck = reduce(deck, {
        event_type: EventType.HITL_REQUEST,
        seq: seq++,
        ts: 1_800_000_000 + seq,
        run_id: 'run-hitl-cap',
        solver_id: null,
        payload: { request_id: id, need: `resolved ${i}` },
      });
      deck = reduce(deck, {
        event_type: EventType.HITL_RESOLVED,
        seq: seq++,
        ts: 1_800_000_000 + seq,
        run_id: 'run-hitl-cap',
        solver_id: null,
        payload: { request_id: id, status: 'resolved' },
      });
    }
    for (let i = 0; i < pendingCount; i += 1) {
      deck = reduce(deck, {
        event_type: EventType.HITL_REQUEST,
        seq: seq++,
        ts: 1_800_000_000 + seq,
        run_id: 'run-hitl-cap',
        solver_id: null,
        payload: { request_id: `pend-${i}`, need: `pending ${i}` },
      });
    }
    const pendingInDeck = deck.hitlRequests.filter((r) => classifyHitlRequest(r) === 'pending');
    assert.equal(pendingInDeck.length, pendingCount);
    if (pendingCount >= 100) {
      assert.equal(deck.hitlRequests.length, pendingCount);
    } else {
      assert.ok(deck.hitlRequests.length <= 100);
    }
  },
);

await (async () => {
  resetWorktreeChangesStore();
  const sharedKey = worktreeChangesCacheKey('thread-a', '/repo/shared');
  assert.equal(sharedKey, worktreeChangesCacheKey('thread-b', '/repo/shared'));
  let fetchCount = 0;
  let abortedCount = 0;
  let resolveFetch = null;
  const fetcher = (_threadId, options) => {
    fetchCount += 1;
    options?.signal?.addEventListener('abort', () => { abortedCount += 1; });
    return new Promise((resolve) => {
      resolveFetch = () => resolve({
        is_repo: true,
        files: [{ path: 'src/index.ts' }],
        additions: 3,
        deletions: 1,
      });
    });
  };
  assert.equal(requestWorktreeChanges('thread-a', sharedKey, 'run-a:1:1', fetcher), true);
  assert.equal(fetchCount, 1);
  assert.equal(requestWorktreeChanges('thread-b', sharedKey, 'run-b:9:4', fetcher), false);
  assert.equal(fetchCount, 1);
  assert.equal(abortedCount, 0);
  resolveFetch();
  await new Promise((resolve) => setTimeout(resolve, 10));
  const settled = readWorktreeChangesEntry(sharedKey);
  assert.equal(settled?.state.phase, 'ready');
  assert.equal(settled?.revisions.get('thread-a'), 'run-a:1:1');
  assert.equal(settled?.revisions.get('thread-b'), 'run-b:9:4');
  assert.equal(requestWorktreeChanges('thread-a', sharedKey, 'run-a:1:1', fetcher), false);
  assert.equal(requestWorktreeChanges('thread-b', sharedKey, 'run-b:9:4', fetcher), false);
  assert.equal(fetchCount, 1);
  resetWorktreeChangesStore();
  console.log('PASS  [frontend-mem-prop] worktreeChangesStore_shared_workspace_coalesces_without_refetch_loop');
})();

(() => {
  let getItemCalled = 0;
  const dispatched = [];
  const fakeWindow = {
    localStorage: {
      getItem() {
        getItemCalled += 1;
        throw new Error('SecurityError');
      },
      setItem() {
        throw new Error('SecurityError');
      },
    },
    addEventListener() {},
    removeEventListener() {},
    dispatchEvent(ev) {
      dispatched.push(ev);
      return true;
    },
  };
  const isolated = loadTsModule(
    path.join(frontendRoot, 'lib/task-center.ts'),
    { window: fakeWindow },
    new Map(),
  );
  assert.doesNotThrow(() => {
    isolated.recordTaskReceipt({ command_id: 'cmd-sec-1', state: 'accepted' }, 'test', 'platform', 'scope-sec');
  });
  assert.ok(getItemCalled >= 1);
  assert.ok(dispatched.length >= 1);
  console.log('PASS  [frontend-mem-prop] taskCenter_handles_storage_security_error_gracefully');
})();

console.log('ALL FRONTEND MEMORY PROPERTY SUITES PASSED');
