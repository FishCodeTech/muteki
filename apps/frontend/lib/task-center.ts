"use client";
import { admitsCommandReceipt, classifyCommandReceipt } from "./commandReceiptState";
import { conversationStorageTransaction } from "./conversationStorageTransaction";
import { conversationStorageKey, conversationStorageScope, subscribeBeforeConversationStorageScope, reportConversationPersistence } from "./conversationStorageScope";

export type TaskState =
  | "accepted"
  | "running"
  | "waiting"
  | "completed"
  | "failed"
  | "conflict"
  | "cancelled";

export interface TaskReceiptRecord {
  commandId: string;
  receiptId?: string;
  label: string;
  domain: string;
  state: TaskState | string;
  aggregate?: { type?: string; id?: string } | null;
  runId?: string | null;
  effectIds?: string[];
  error?: {
    code?: string;
    message?: string;
    recovery_hint?: string;
    correlation_id?: string;
  } | null;
  createdAt: number;
  updatedAt: number;
  rawReceipt?: unknown;
}

type ReceiptLike = {
  command_id?: string;
  receipt_id?: string;
  state?: string;
  aggregate?: { type?: string; id?: string } | null;
  run_id?: string | null;
  effect_ids?: string[];
  error?: TaskReceiptRecord["error"];
};

const TASK_CENTER_EVENT = "muteki:task-receipt";
const TASK_CENTER_STORAGE = "muteki.task-receipts.v1";
export const MAX_TASK_RECEIPTS = 150;
const MAX_RECEIPT_TEXT_CHARS = 1500;
const MAX_RECEIPT_RAW_CHARS = 4096;
const MAX_RECEIPT_SCOPES = 8;

type ReceiptMemory = { rows: Map<string, TaskReceiptRecord>; pending: Map<string, TaskReceiptRecord>; lastRaw: string | null; hydrated: boolean };
const memories = new Map<string, ReceiptMemory>();
function memory(scope: string): ReceiptMemory {
  let state = memories.get(scope);
  if (!state) {
    state = { rows: new Map(), pending: new Map(), lastRaw: null, hydrated: false };
    memories.set(scope, state);
    if (memories.size > MAX_RECEIPT_SCOPES) {
      for (const [candidateScope, candidate] of memories) {
        if (memories.size <= MAX_RECEIPT_SCOPES) break;
        if (candidateScope === scope || candidate.pending.size > 0) continue;
        memories.delete(candidateScope);
      }
    }
  }
  return state;
}

function truncateString(value: unknown, maxChars = MAX_RECEIPT_TEXT_CHARS): string | undefined {
  if (typeof value !== "string") return undefined;
  return value.length <= maxChars ? value : `${value.slice(0, maxChars)}…`;
}

function compactReceiptError(error: TaskReceiptRecord["error"]): TaskReceiptRecord["error"] {
  if (!error || typeof error !== "object") return error ?? null;
  return {
    ...(error.code !== undefined ? { code: truncateString(error.code, 200) } : {}),
    ...(error.message !== undefined ? { message: truncateString(error.message, MAX_RECEIPT_TEXT_CHARS) } : {}),
    ...(error.recovery_hint !== undefined ? { recovery_hint: truncateString(error.recovery_hint, MAX_RECEIPT_TEXT_CHARS) } : {}),
    ...(error.correlation_id !== undefined ? { correlation_id: truncateString(error.correlation_id, 200) } : {}),
  };
}

export function compactReceiptSnapshot(receipt: ReceiptLike): Record<string, unknown> {
  const summary: Record<string, unknown> = {
    command_id: receipt.command_id,
    ...(receipt.receipt_id !== undefined ? { receipt_id: receipt.receipt_id } : {}),
    ...(receipt.state !== undefined ? { state: receipt.state } : {}),
    ...(receipt.aggregate !== undefined ? { aggregate: receipt.aggregate } : {}),
    ...(receipt.run_id !== undefined ? { run_id: receipt.run_id } : {}),
    ...(Array.isArray(receipt.effect_ids) ? { effect_ids: receipt.effect_ids.slice(0, 32) } : {}),
    ...(receipt.error !== undefined ? { error: compactReceiptError(receipt.error) } : {}),
  };
  const extra = receipt as Record<string, unknown>;
  if (typeof extra.event_cursor === "string") summary.event_cursor = truncateString(extra.event_cursor, 256);
  if (typeof extra.deduplicated === "boolean") summary.deduplicated = extra.deduplicated;
  if (extra.output !== undefined) {
    try {
      const serialized = JSON.stringify(extra.output);
      if (serialized && serialized.length <= MAX_RECEIPT_RAW_CHARS) {
        summary.output = JSON.parse(serialized);
      }
    } catch {}
  }
  return summary;
}

export function trimTaskReceipts(
  rows: readonly TaskReceiptRecord[],
  maxEntries = MAX_TASK_RECEIPTS,
): TaskReceiptRecord[] {
  const cap = Math.max(1, maxEntries);
  if (rows.length <= cap) return rows.slice();
  const ordered = rows.slice().sort((a, b) => (
    (b.updatedAt || b.createdAt || 0) - (a.updatedAt || a.createdAt || 0)
    || b.commandId.localeCompare(a.commandId)
  ));
  return ordered.slice(0, cap).sort((a, b) => a.createdAt - b.createdAt || a.commandId.localeCompare(b.commandId));
}

function sameReceiptRecord(previous: TaskReceiptRecord, next: TaskReceiptRecord): boolean {
  if (
    previous.receiptId !== next.receiptId
    || previous.label !== next.label
    || previous.domain !== next.domain
    || previous.state !== next.state
    || previous.runId !== next.runId
    || previous.aggregate?.type !== next.aggregate?.type
    || previous.aggregate?.id !== next.aggregate?.id
    || previous.error?.code !== next.error?.code
    || previous.error?.message !== next.error?.message
    || previous.error?.recovery_hint !== next.error?.recovery_hint
    || previous.error?.correlation_id !== next.error?.correlation_id
  ) return false;
  const prevEffects = previous.effectIds || [];
  const nextEffects = next.effectIds || [];
  if (prevEffects.length !== nextEffects.length) return false;
  for (let i = 0; i < prevEffects.length; i += 1) {
    if (prevEffects[i] !== nextEffects[i]) return false;
  }
  return JSON.stringify(previous.rawReceipt ?? null) === JSON.stringify(next.rawReceipt ?? null);
}

function parseReceipts(raw: string | null): TaskReceiptRecord[] {
  const rows: unknown = JSON.parse(raw || "[]");
  if (!Array.isArray(rows)) throw new Error("task_receipt.storage.invalid: 本地操作回执格式无效");
  return trimTaskReceipts(
    rows.filter((row): row is TaskReceiptRecord => Boolean(row && typeof row.commandId === "string")),
  );
}
export function readTaskReceipts(): TaskReceiptRecord[] {
  const scope = conversationStorageScope();
  if (typeof window === "undefined" || !scope) return [];
  const state = memory(scope);
  try {
    const disk = parseReceipts(window.localStorage.getItem(conversationStorageKey(TASK_CENTER_STORAGE, scope)));
    state.rows = new Map(disk.map((row) => [row.commandId, row]));
    state.hydrated = true;
  } catch (error) {
    reportConversationPersistence("task-receipt", error instanceof Error ? error.message : String(error));
  }
  for (const [id, row] of state.pending) if (admitsCommandReceipt(state.rows.get(id), row)) state.rows.set(id, row);
  const trimmed = trimTaskReceipts(Array.from(state.rows.values()));
  state.rows = new Map(trimmed.map((row) => [row.commandId, row]));
  return trimmed.sort((a, b) => a.createdAt - b.createdAt || a.commandId.localeCompare(b.commandId));
}
export async function flushTaskReceiptStore(): Promise<{ persisted: boolean; error?: string }> {
  if (typeof window === "undefined") return { persisted: true };
  const errors: string[] = [];
  for (const [scope, state] of memories) {
    if (!scope || !state.pending.size) continue;
    try { await conversationStorageTransaction(scope, () => {
      const rows = new Map(parseReceipts(window.localStorage.getItem(conversationStorageKey(TASK_CENTER_STORAGE, scope))).map((row) => [row.commandId, row]));
      for (const [id, row] of state.pending) if (admitsCommandReceipt(rows.get(id), row)) rows.set(id, row);
      const bounded = trimTaskReceipts(Array.from(rows.values()));
      const encoded = JSON.stringify(bounded);
      window.localStorage.setItem(conversationStorageKey(TASK_CENTER_STORAGE, scope), encoded);
      state.rows = new Map(bounded.map((row) => [row.commandId, row]));
      state.lastRaw = encoded;
      state.hydrated = true;
      state.pending.clear();
    }); } catch (error) { errors.push(error instanceof Error ? `${error.name}: ${error.message}` : String(error)); }
  }
  const result = errors.length ? { persisted: false, error: errors.join("\n") } : { persisted: true };
  if (result.error) reportConversationPersistence("task-receipt", result.error);
  return result;
}
function writeTaskReceipts(rows: TaskReceiptRecord[], changed: TaskReceiptRecord, scope: string): void {
  if (!scope) return;
  const state = memory(scope);
  const bounded = trimTaskReceipts(rows);
  state.rows = new Map(bounded.map((row) => [row.commandId, row]));
  state.pending.set(changed.commandId, changed);
  flushTaskReceiptStore();
  window.dispatchEvent(new CustomEvent(TASK_CENTER_EVENT));
}
subscribeBeforeConversationStorageScope(() => { flushTaskReceiptStore(); });

export function recordTaskReceipt(
  receipt: ReceiptLike,
  label: string,
  domain = "platform",
  ownerScope?: string,
): void {
  const commandId = String(receipt.command_id || "").trim();
  if (!commandId || typeof window === "undefined") return;
  if (domain === "conversation" && ownerScope === undefined) {
    reportConversationPersistence("task-receipt", "task_receipt.scope_unverified: 操作已返回原回执；缓存调用缺少请求发起时的工作台身份，未把它写入当前工作台");
    return;
  }
  const scope = ownerScope ?? conversationStorageScope();
  if (!scope) return;
  const now = Date.now();
  const state = memory(scope);
  try {
    const rawStored = window.localStorage.getItem(conversationStorageKey(TASK_CENTER_STORAGE, scope));
    if (!state.hydrated || rawStored !== state.lastRaw) {
      state.rows = new Map(parseReceipts(rawStored).map((row) => [row.commandId, row]));
      state.lastRaw = rawStored;
      state.hydrated = true;
    }
  } catch (error) { reportConversationPersistence("task-receipt", error instanceof Error ? error.message : String(error)); }
  for (const [id, pending] of state.pending) if (admitsCommandReceipt(state.rows.get(id), pending)) state.rows.set(id, pending);
  const previous = state.rows.get(commandId);
  if (previous && !admitsCommandReceipt(previous, receipt)) return;
  const rawReceipt = compactReceiptSnapshot(receipt);
  const next: TaskReceiptRecord = {
    commandId,
    receiptId: receipt.receipt_id || previous?.receiptId,
    label: label || previous?.label || commandId,
    domain: domain || previous?.domain || "platform",
    state: classifyCommandReceipt(receipt) === "unknown" ? "unknown" : receipt.state || previous?.state || "accepted",
    aggregate: receipt.aggregate === undefined ? previous?.aggregate : receipt.aggregate,
    runId: receipt.run_id === undefined ? previous?.runId : receipt.run_id,
    effectIds: receipt.effect_ids ? receipt.effect_ids.slice(0, 32) : (previous?.effectIds || []),
    error: receipt.error === undefined ? previous?.error : compactReceiptError(receipt.error),
    createdAt: previous?.createdAt || now,
    updatedAt: now,
    rawReceipt,
  };
  if (previous && sameReceiptRecord(previous, next)) {
    if (state.pending.has(commandId)) flushTaskReceiptStore();
    return;
  }
  state.rows.set(commandId, next);
  writeTaskReceipts(Array.from(state.rows.values()), next, scope);
}
