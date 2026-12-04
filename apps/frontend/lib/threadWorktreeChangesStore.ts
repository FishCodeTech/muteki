"use client";

import { useCallback, useEffect, useSyncExternalStore } from "react";
import { fetchWorktreeDiff } from "./conversationDiff";
import { readCacheIdentity, subscribeReadCacheIdentity } from "./readCache";

export type WorktreeChangesState =
  | { phase: "idle" | "loading" }
  | { phase: "ready"; files: number; additions: number; deletions: number; firstPath: string }
  | { phase: "error"; message: string };

interface Entry {
  state: WorktreeChangesState;
  revisions: Map<string, string>;
}

interface InflightFetch {
  controller: AbortController;
  rerun: { threadId: string; revision: string } | null;
}

const IDLE: WorktreeChangesState = { phase: "idle" };
const MAX_WORKTREE_CHANGE_ENTRIES = 64;
const WORKTREE_CHANGES_MIN_INTERVAL_MS = 2000;
const entries = new Map<string, Entry>();
const listeners = new Map<string, Set<() => void>>();
const epochs = new Map<string, number>();
const inflight = new Map<string, InflightFetch>();
const lastFetchedAt = new Map<string, number>();
const pendingTimers = new Map<string, ReturnType<typeof setTimeout>>();

function pruneCache(): void {
  if (entries.size <= MAX_WORKTREE_CHANGE_ENTRIES) return;
  for (const cacheKey of entries.keys()) {
    if (entries.size <= MAX_WORKTREE_CHANGE_ENTRIES) break;
    if (listeners.has(cacheKey) || inflight.has(cacheKey)) continue;
    entries.delete(cacheKey);
    epochs.delete(cacheKey);
    lastFetchedAt.delete(cacheKey);
  }
  while (entries.size > MAX_WORKTREE_CHANGE_ENTRIES) {
    const oldest = entries.keys().next().value;
    if (oldest === undefined) break;
    entries.delete(oldest);
    epochs.delete(oldest);
    lastFetchedAt.delete(oldest);
  }
}

export function worktreeChangesCacheKey(threadId: string, workspacePath?: string): string {
  const normalizedWorkspace = (workspacePath || "").trim();
  if (normalizedWorkspace) return `${readCacheIdentity()}:ws:${normalizedWorkspace}`;
  return threadId ? `${readCacheIdentity()}:th:${threadId}` : "";
}

function emit(cacheKey: string): void {
  const set = listeners.get(cacheKey);
  if (set) for (const listener of set) listener();
}

export function resetWorktreeChangesStore(): void {
  for (const item of inflight.values()) item.controller.abort();
  for (const timer of pendingTimers.values()) clearTimeout(timer);
  entries.clear();
  epochs.clear();
  inflight.clear();
  lastFetchedAt.clear();
  pendingTimers.clear();
  for (const set of listeners.values()) for (const listener of set) listener();
}

subscribeReadCacheIdentity(() => {
  resetWorktreeChangesStore();
});

function subscribe(cacheKey: string, listener: () => void): () => void {
  if (!cacheKey) return () => {};
  let set = listeners.get(cacheKey);
  if (!set) {
    set = new Set();
    listeners.set(cacheKey, set);
  }
  set.add(listener);
  return () => {
    set!.delete(listener);
    if (set!.size === 0) {
      listeners.delete(cacheKey);
      const timer = pendingTimers.get(cacheKey);
      if (timer !== undefined) {
        clearTimeout(timer);
        pendingTimers.delete(cacheKey);
      }
      const running = inflight.get(cacheKey);
      if (running) {
        running.controller.abort();
        inflight.delete(cacheKey);
      }
    }
  };
}

function writeEntry(
  cacheKey: string,
  state: WorktreeChangesState,
  threadId: string,
  revision: string,
): Entry {
  const existing = entries.get(cacheKey);
  const revisions = new Map(existing?.revisions);
  revisions.set(threadId, revision);
  const next: Entry = { state, revisions };
  entries.delete(cacheKey);
  entries.set(cacheKey, next);
  pruneCache();
  return next;
}

function runRequest(
  threadId: string,
  cacheKey: string,
  revision: string,
  fetcher: typeof fetchWorktreeDiff = fetchWorktreeDiff,
): void {
  const pendingTimer = pendingTimers.get(cacheKey);
  if (pendingTimer !== undefined) {
    clearTimeout(pendingTimer);
    pendingTimers.delete(cacheKey);
  }
  const active = inflight.get(cacheKey);
  if (active) {
    active.rerun = { threadId, revision };
    const existing = entries.get(cacheKey);
    if (existing) existing.revisions.set(threadId, revision);
    return;
  }
  const epoch = (epochs.get(cacheKey) ?? 0) + 1;
  epochs.set(cacheKey, epoch);
  lastFetchedAt.set(cacheKey, Date.now());
  const controller = new AbortController();
  const handle: InflightFetch = { controller, rerun: null };
  inflight.set(cacheKey, handle);
  const previous = entries.get(cacheKey)?.state;
  writeEntry(cacheKey, previous?.phase === "ready" ? previous : { phase: "loading" }, threadId, revision);
  emit(cacheKey);
  void fetcher(threadId, { summary: true, signal: controller.signal })
    .then((data) => {
      const finished = inflight.get(cacheKey);
      if (finished === handle) inflight.delete(cacheKey);
      if (controller.signal.aborted || epochs.get(cacheKey) !== epoch) return;
      if (!data.is_repo) {
        writeEntry(cacheKey, { phase: "error", message: "不是 Git 仓库" }, threadId, revision);
      } else {
        const paths = Array.from(new Set((data.files || []).map((file) => file.path).filter(Boolean)));
        writeEntry(
          cacheKey,
          {
            phase: "ready",
            files: paths.length,
            additions: data.additions || 0,
            deletions: data.deletions || 0,
            firstPath: paths[0] || "",
          },
          threadId,
          revision,
        );
      }
      emit(cacheKey);
      if (handle.rerun && listeners.has(cacheKey)) {
        const next = handle.rerun;
        handle.rerun = null;
        scheduleThrottledRequest(next.threadId, cacheKey, next.revision, fetcher);
      }
    })
    .catch((error: unknown) => {
      const finished = inflight.get(cacheKey);
      if (finished === handle) inflight.delete(cacheKey);
      if (controller.signal.aborted || epochs.get(cacheKey) !== epoch) return;
      writeEntry(
        cacheKey,
        { phase: "error", message: error instanceof Error ? error.message : "变更读取失败" },
        threadId,
        revision,
      );
      emit(cacheKey);
      if (handle.rerun && listeners.has(cacheKey)) {
        const next = handle.rerun;
        handle.rerun = null;
        scheduleThrottledRequest(next.threadId, cacheKey, next.revision, fetcher);
      }
    });
}

function scheduleThrottledRequest(
  threadId: string,
  cacheKey: string,
  revision: string,
  fetcher: typeof fetchWorktreeDiff = fetchWorktreeDiff,
): boolean {
  if (typeof document !== "undefined" && document.hidden) return false;
  const active = inflight.get(cacheKey);
  if (active) {
    active.rerun = { threadId, revision };
    const existing = entries.get(cacheKey);
    if (existing) existing.revisions.set(threadId, revision);
    return false;
  }
  const lastAt = lastFetchedAt.get(cacheKey) ?? 0;
  const elapsed = Date.now() - lastAt;
  if (lastAt === 0 || elapsed >= WORKTREE_CHANGES_MIN_INTERVAL_MS) {
    runRequest(threadId, cacheKey, revision, fetcher);
    return true;
  }
  const existing = entries.get(cacheKey);
  if (existing) existing.revisions.set(threadId, revision);
  const existingTimer = pendingTimers.get(cacheKey);
  if (existingTimer !== undefined) clearTimeout(existingTimer);
  const timer = setTimeout(() => {
    pendingTimers.delete(cacheKey);
    if (!listeners.has(cacheKey)) return;
    if (typeof document !== "undefined" && document.hidden) return;
    runRequest(threadId, cacheKey, revision, fetcher);
  }, WORKTREE_CHANGES_MIN_INTERVAL_MS - elapsed);
  pendingTimers.set(cacheKey, timer);
  return true;
}

export function requestWorktreeChanges(
  threadId: string,
  cacheKey: string,
  revision: string,
  fetcher: typeof fetchWorktreeDiff = fetchWorktreeDiff,
): boolean {
  if (!cacheKey) return false;
  const existing = entries.get(cacheKey);
  if (existing) {
    const satisfied = existing.revisions.get(threadId);
    if (satisfied === revision) return false;
    if (satisfied === undefined && (existing.state.phase === "ready" || inflight.has(cacheKey))) {
      existing.revisions.set(threadId, revision);
      return false;
    }
  }
  return scheduleThrottledRequest(threadId, cacheKey, revision, fetcher);
}

export function readWorktreeChangesEntry(cacheKey: string): { state: WorktreeChangesState; revisions: ReadonlyMap<string, string> } | undefined {
  return entries.get(cacheKey);
}

export function worktreeChangesRevision(
  view: { state: { running_turn_id?: string | null }; turns: unknown[] },
  gitRevision: number,
): string {
  return `${view.state.running_turn_id || ""}:${view.turns.length}:${gitRevision}`;
}

export function useWorktreeChanges(
  threadId: string,
  enabled: boolean,
  revision: string,
  workspacePath?: string,
): WorktreeChangesState {
  const cacheKey = enabled ? worktreeChangesCacheKey(threadId, workspacePath) : "";
  const getSnapshot = useCallback(() => (cacheKey ? entries.get(cacheKey) : undefined), [cacheKey]);
  const entry = useSyncExternalStore(
    useCallback((listener: () => void) => subscribe(cacheKey, listener), [cacheKey]),
    getSnapshot,
    () => undefined,
  );
  const stale = Boolean(cacheKey) && (!entry || entry.revisions.get(threadId) !== revision);

  useEffect(() => {
    if (!cacheKey || !stale) return;
    requestWorktreeChanges(threadId, cacheKey, revision);
  }, [cacheKey, stale, threadId, revision]);

  return cacheKey ? (entry?.state ?? { phase: "loading" }) : IDLE;
}
