"use client";

import { useSyncExternalStore } from "react";
import {
  conversationStorageKey,
  conversationStorageScope,
  subscribeConversationStorageScope,
} from "./conversationStorageScope";

export const MAX_PANES = 6;
export const PRIMARY_PANE_ID = "pane-primary";

export type PaneAxis = "horizontal" | "vertical";
export type PanePlacement = "left" | "right" | "top" | "bottom";
export type PaneDropPlacement = PanePlacement | "center";
export type PaneDirection = "left" | "right" | "up" | "down";

export type PaneLayoutPreset =
  | "single"
  | "columns"
  | "one_beside_two"
  | "grid"
  | "spread_agents";

export type PaneLeaf = {
  kind: "leaf";
  id: string;
  threadId: string;
  search?: string;
};

export type PaneSplit = {
  kind: "split";
  id: string;
  axis: PaneAxis;
  ratio: number;
  first: PaneNode;
  second: PaneNode;
};

export type PaneNode = PaneLeaf | PaneSplit;

export interface PaneLayoutState {
  root: PaneNode;
  activePaneId: string;
  zoomedPaneId: string | null;
}

export interface PaneTarget {
  threadId: string;
  search: string;
}

const STORAGE_BASE = "muteki.chat.panes.v1";
const HISTORY_KEY = "mutekiPanes";
const RATIO_MIN = 0.05;
const RATIO_MAX = 0.95;

export function listPaneLeaves(node: PaneNode): PaneLeaf[] {
  if (node.kind === "leaf") return [node];
  return [...listPaneLeaves(node.first), ...listPaneLeaves(node.second)];
}

export function countPanes(node: PaneNode): number {
  if (node.kind === "leaf") return 1;
  return countPanes(node.first) + countPanes(node.second);
}

export function findPaneLeaf(node: PaneNode, paneId: string): PaneLeaf | null {
  if (node.kind === "leaf") return node.id === paneId ? node : null;
  return findPaneLeaf(node.first, paneId) || findPaneLeaf(node.second, paneId);
}

export function paneDraftId(search = ""): string {
  return new URLSearchParams(search).get("draft") || "";
}

export function paneContentKey(target: { threadId: string; search?: string }): string {
  if (target.threadId) return `thread:${target.threadId}`;
  const draft = paneDraftId(target.search);
  return draft ? `draft:${draft}` : "";
}

function paneTarget(leaf: PaneLeaf): PaneTarget {
  return { threadId: leaf.threadId, search: leaf.search || "" };
}

function sameTarget(leaf: PaneLeaf, target: PaneTarget): boolean {
  return leaf.threadId === target.threadId && (leaf.search || "") === target.search;
}

function withTarget(leaf: PaneLeaf, target: PaneTarget): PaneLeaf {
  return target.search ? { ...leaf, threadId: target.threadId, search: target.search } : { kind: "leaf", id: leaf.id, threadId: target.threadId };
}

function mapLeaves(node: PaneNode, fn: (leaf: PaneLeaf) => PaneLeaf): PaneNode {
  if (node.kind === "leaf") return fn(node);
  const first = mapLeaves(node.first, fn);
  const second = mapLeaves(node.second, fn);
  return first === node.first && second === node.second ? node : { ...node, first, second };
}

export function removePaneLeaf(node: PaneNode, targetPaneId: string): PaneNode | null {
  if (node.kind === "leaf") return node.id === targetPaneId ? null : node;
  const first = removePaneLeaf(node.first, targetPaneId);
  const second = removePaneLeaf(node.second, targetPaneId);
  if (!first && !second) return null;
  if (!first) return second;
  if (!second) return first;
  return first === node.first && second === node.second ? node : { ...node, first, second };
}

export function insertPaneLeaf(
  node: PaneNode,
  targetPaneId: string,
  placement: PanePlacement,
  created: PaneLeaf,
  makeSplit: (axis: PaneAxis, first: PaneNode, second: PaneNode) => PaneSplit,
): PaneNode {
  const axis: PaneAxis = placement === "left" || placement === "right" ? "horizontal" : "vertical";
  const before = placement === "left" || placement === "top";
  const visit = (current: PaneNode): PaneNode => {
    if (current.kind === "leaf") {
      if (current.id !== targetPaneId) return current;
      return before ? makeSplit(axis, created, current) : makeSplit(axis, current, created);
    }
    const first = visit(current.first);
    const second = visit(current.second);
    return first === current.first && second === current.second ? current : { ...current, first, second };
  };
  return visit(node);
}

function clampRatio(ratio: number): number {
  if (!Number.isFinite(ratio)) return 0.5;
  return Math.min(RATIO_MAX, Math.max(RATIO_MIN, ratio));
}

function persistableSearch(search = ""): string {
  const params = new URLSearchParams(search);
  params.delete("message");
  return params.toString();
}

type StoredLeaf = { kind: "leaf"; id: string; threadId: string; search?: string };
type StoredSplit = { kind: "split"; id: string; axis: PaneAxis; ratio: number; first: StoredNode; second: StoredNode };
type StoredNode = StoredLeaf | StoredSplit;

function toStored(node: PaneNode): StoredNode {
  if (node.kind === "leaf") {
    const search = persistableSearch(node.search);
    return search ? { kind: "leaf", id: node.id, threadId: node.threadId, search } : { kind: "leaf", id: node.id, threadId: node.threadId };
  }
  return { kind: "split", id: node.id, axis: node.axis, ratio: node.ratio, first: toStored(node.first), second: toStored(node.second) };
}

function parseNode(raw: unknown, ids: Set<string>, depth: number): PaneNode | null {
  if (!raw || typeof raw !== "object" || depth > MAX_PANES) return null;
  const value = raw as Record<string, unknown>;
  const id = typeof value.id === "string" ? value.id.trim() : "";
  if (!id || ids.has(id)) return null;
  ids.add(id);
  if (value.kind === "leaf") {
    const threadId = typeof value.threadId === "string" ? value.threadId : "";
    const search = typeof value.search === "string" ? persistableSearch(value.search) : "";
    return search ? { kind: "leaf", id, threadId, search } : { kind: "leaf", id, threadId };
  }
  if (value.kind !== "split" || (value.axis !== "horizontal" && value.axis !== "vertical")) return null;
  const first = parseNode(value.first, ids, depth + 1);
  const second = parseNode(value.second, ids, depth + 1);
  if (!first || !second) return null;
  return { kind: "split", id, axis: value.axis, ratio: clampRatio(Number(value.ratio)), first, second };
}

export function parsePaneLayout(raw: unknown): PaneLayoutState | null {
  if (!raw || typeof raw !== "object") return null;
  const value = raw as Record<string, unknown>;
  const root = parseNode(value.root, new Set(), 0);
  if (!root) return null;
  const leaves = listPaneLeaves(root);
  if (leaves.length > MAX_PANES || leaves.filter((leaf) => leaf.id === PRIMARY_PANE_ID).length !== 1) return null;
  const seen = new Set<string>();
  const deduped = mapLeaves(root, (leaf) => {
    const key = paneContentKey(leaf);
    if (!key) return leaf;
    if (seen.has(key)) return { kind: "leaf", id: leaf.id, threadId: "" };
    seen.add(key);
    return leaf;
  });
  const active = typeof value.activePaneId === "string" && findPaneLeaf(deduped, value.activePaneId) ? value.activePaneId : PRIMARY_PANE_ID;
  return { root: deduped, activePaneId: active, zoomedPaneId: null };
}

export function serializePaneLayout(layout: PaneLayoutState): string {
  return JSON.stringify({ version: 1, root: toStored(layout.root), activePaneId: layout.activePaneId });
}

export type PaneLayoutStore = ReturnType<typeof createPaneLayoutStore>;

export function createPaneLayoutStore(workspace: string, options: { persist?: boolean } = {}) {
  const persist = options.persist !== false;
  let seq = 1;
  const nextId = (prefix: string) => {
    seq += 1;
    return `${prefix}-${seq}`;
  };
  const newLeaf = (target: PaneTarget = { threadId: "", search: "" }): PaneLeaf => withTarget({ kind: "leaf", id: nextId("pane"), threadId: "" }, target);
  const split = (axis: PaneAxis, first: PaneNode, second: PaneNode, ratio = 0.5): PaneSplit => ({ kind: "split", id: nextId("split"), axis, ratio, first, second });

  let state: PaneLayoutState = {
    root: { kind: "leaf", id: PRIMARY_PANE_ID, threadId: "" },
    activePaneId: PRIMARY_PANE_ID,
    zoomedPaneId: null,
  };
  const listeners = new Set<() => void>();
  let hydratedScope: string | null = null;
  let writeTimer: ReturnType<typeof setTimeout> | null = null;
  let windowHooked = false;

  const storageKey = (scope: string) => conversationStorageKey(`${STORAGE_BASE}:${workspace}`, scope);

  const bumpSeq = (root: PaneNode) => {
    const visit = (node: PaneNode) => {
      const match = /-(\d+)$/.exec(node.id);
      if (match) seq = Math.max(seq, Number(match[1]));
      if (node.kind === "split") { visit(node.first); visit(node.second); }
    };
    visit(root);
  };

  const flush = () => {
    if (writeTimer !== null) clearTimeout(writeTimer);
    writeTimer = null;
    if (!persist || hydratedScope === null || typeof window === "undefined") return;
    try {
      window.localStorage.setItem(storageKey(hydratedScope), serializePaneLayout(state));
    } catch (error) {
      console.warn("muteki.panes.persist_failed", error);
    }
  };

  const scheduleWrite = () => {
    if (!persist || typeof window === "undefined") return;
    if (writeTimer !== null) clearTimeout(writeTimer);
    writeTimer = setTimeout(flush, 150);
  };

  const notify = () => {
    for (const listener of [...listeners]) listener();
  };

  const emit = (next: PaneLayoutState) => {
    if (next === state) return;
    state = next;
    scheduleWrite();
    notify();
  };

  const restoreHistory = (event: PopStateEvent) => {
    const raw = (event.state as Record<string, unknown> | null)?.[`${HISTORY_KEY}:${workspace}`];
    if (raw && typeof raw === "object") store.restoreTargets(raw as Record<string, PaneTarget>);
  };

  const hookWindow = () => {
    if (windowHooked || typeof window === "undefined") return;
    windowHooked = true;
    window.addEventListener("pagehide", flush);
    window.addEventListener("beforeunload", flush);
    window.addEventListener("muteki:before-close", flush);
    window.addEventListener("popstate", restoreHistory);
    subscribeConversationStorageScope(() => {
      flush();
      hydrate();
      notify();
    });
  };

  function hydrate() {
    if (!persist || typeof window === "undefined") return;
    hookWindow();
    const scope = conversationStorageScope();
    if (hydratedScope === scope) return;
    const firstLoad = hydratedScope === null;
    hydratedScope = scope;
    let loaded: PaneLayoutState | null = null;
    try {
      const raw = window.localStorage.getItem(storageKey(scope));
      loaded = raw ? parsePaneLayout(JSON.parse(raw)) : null;
    } catch {
      loaded = null;
    }
    const currentPrimary = findPaneLeaf(state.root, PRIMARY_PANE_ID);
    const base = loaded || {
      root: { kind: "leaf", id: PRIMARY_PANE_ID, threadId: "" } as PaneNode,
      activePaneId: PRIMARY_PANE_ID,
      zoomedPaneId: null,
    };
    bumpSeq(base.root);
    state = firstLoad || !currentPrimary
      ? base
      : { ...base, root: mapLeaves(base.root, (leaf) => (leaf.id === PRIMARY_PANE_ID ? withTarget(leaf, paneTarget(currentPrimary)) : leaf)) };
  }

  const leaves = () => listPaneLeaves(state.root);
  const leafShowing = (key: string, exceptId?: string) => (key ? leaves().find((leaf) => leaf.id !== exceptId && paneContentKey(leaf) === key) ?? null : null);

  const store = {
    workspace,

    getSnapshot(): PaneLayoutState {
      hydrate();
      return state;
    },

    subscribe(listener: () => void): () => void {
      hydrate();
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },

    isPrimaryPane(paneId: string): boolean {
      return paneId === PRIMARY_PANE_ID;
    },

    leaf(paneId: string): PaneLeaf | null {
      hydrate();
      return findPaneLeaf(state.root, paneId);
    },

    activeLeaf(): PaneLeaf {
      hydrate();
      return findPaneLeaf(state.root, state.activePaneId) || (findPaneLeaf(state.root, PRIMARY_PANE_ID) as PaneLeaf);
    },

    paneShowing(target: { threadId: string; search?: string }, exceptId?: string): string | null {
      hydrate();
      return leafShowing(paneContentKey(target), exceptId)?.id ?? null;
    },

    setPrimaryTarget(threadId: string, draftId = "") {
      hydrate();
      const target: PaneTarget = { threadId, search: !threadId && draftId ? `draft=${encodeURIComponent(draftId)}` : "" };
      const primary = findPaneLeaf(state.root, PRIMARY_PANE_ID);
      if (!primary || sameTarget(primary, target)) return;
      const previous = paneTarget(primary);
      const duplicate = leafShowing(paneContentKey(target), PRIMARY_PANE_ID);
      emit({
        ...state,
        root: mapLeaves(state.root, (leaf) => {
          if (leaf.id === PRIMARY_PANE_ID) return withTarget(leaf, target);
          if (duplicate && leaf.id === duplicate.id) return withTarget(leaf, previous);
          return leaf;
        }),
      });
    },

    setPrimaryThread(threadId: string) {
      store.setPrimaryTarget(threadId);
    },

    setActivePane(paneId: string) {
      hydrate();
      if (state.activePaneId === paneId) return;
      if (!findPaneLeaf(state.root, paneId)) return;
      emit({ ...state, activePaneId: paneId });
    },

    openInPane(paneId: string, target: PaneTarget): string | null {
      hydrate();
      const leaf = findPaneLeaf(state.root, paneId);
      if (!leaf || leaf.id === PRIMARY_PANE_ID) return null;
      const existing = leafShowing(paneContentKey(target), paneId);
      if (existing) {
        if (state.activePaneId !== existing.id) emit({ ...state, activePaneId: existing.id });
        return existing.id;
      }
      if (sameTarget(leaf, target) && state.activePaneId === paneId) return paneId;
      emit({
        ...state,
        activePaneId: paneId,
        root: mapLeaves(state.root, (item) => (item.id === paneId ? withTarget(item, target) : item)),
      });
      return paneId;
    },

    setPaneThread(paneId: string, threadId: string): string | null {
      return store.openInPane(paneId, { threadId, search: "" });
    },

    splitPaneAt(paneId: string, placement: PanePlacement, target?: PaneTarget): string | null {
      hydrate();
      if (countPanes(state.root) >= MAX_PANES) return null;
      if (target) {
        const existing = leafShowing(paneContentKey(target));
        if (existing) {
          store.setActivePane(existing.id);
          return existing.id;
        }
      }
      const targetId = findPaneLeaf(state.root, paneId) ? paneId : state.activePaneId;
      const created = newLeaf(target);
      const nextRoot = insertPaneLeaf(
        state.root,
        targetId,
        placement,
        created,
        (axis, first, second) => split(axis, first, second),
      );
      emit({ root: nextRoot, activePaneId: created.id, zoomedPaneId: null });
      return created.id;
    },

    splitPane(paneId: string, axis: PaneAxis, target?: PaneTarget): string | null {
      return store.splitPaneAt(paneId, axis === "horizontal" ? "right" : "bottom", target);
    },

    movePane(sourcePaneId: string, targetPaneId: string, placement: PanePlacement): boolean {
      hydrate();
      if (sourcePaneId === targetPaneId || countPanes(state.root) < 2) return false;
      const source = findPaneLeaf(state.root, sourcePaneId);
      if (!source || !findPaneLeaf(state.root, targetPaneId)) return false;
      const without = removePaneLeaf(state.root, sourcePaneId);
      if (!without || !findPaneLeaf(without, targetPaneId)) return false;
      const nextRoot = insertPaneLeaf(
        without,
        targetPaneId,
        placement,
        source,
        (axis, first, second) => split(axis, first, second),
      );
      emit({ root: nextRoot, activePaneId: source.id, zoomedPaneId: null });
      return true;
    },

    swapPaneTargets(
      firstPaneId: string,
      secondPaneId: string,
      options: { follow?: boolean } = {},
    ): { promotedPrimary: PaneTarget | null } | null {
      hydrate();
      if (firstPaneId === secondPaneId) return null;
      const first = findPaneLeaf(state.root, firstPaneId);
      const second = findPaneLeaf(state.root, secondPaneId);
      if (!first || !second) return null;
      const firstTarget = paneTarget(first);
      const secondTarget = paneTarget(second);
      const nextRoot = mapLeaves(state.root, (leaf) => {
        if (leaf.id === first.id) return withTarget(leaf, secondTarget);
        if (leaf.id === second.id) return withTarget(leaf, firstTarget);
        return leaf;
      });
      const nextActive = options.follow ? second.id : first.id;
      emit({ ...state, root: nextRoot, activePaneId: nextActive, zoomedPaneId: null });
      const promotedPrimary = first.id === PRIMARY_PANE_ID
        ? secondTarget
        : second.id === PRIMARY_PANE_ID
          ? firstTarget
          : null;
      return { promotedPrimary };
    },

    closePane(paneId: string): string | null {
      hydrate();
      if (paneId === PRIMARY_PANE_ID || countPanes(state.root) <= 1) return null;
      const before = leaves();
      const index = before.findIndex((leaf) => leaf.id === paneId);
      if (index < 0) return null;
      const nextRoot = removePaneLeaf(state.root, paneId);
      if (!nextRoot) return null;
      const after = listPaneLeaves(nextRoot);
      const nextActive = state.activePaneId !== paneId && findPaneLeaf(nextRoot, state.activePaneId)
        ? state.activePaneId
        : (after[Math.max(0, index - 1)] || after[0]).id;
      emit({
        root: nextRoot,
        activePaneId: nextActive,
        zoomedPaneId: after.length <= 1 || state.zoomedPaneId === paneId ? null : state.zoomedPaneId,
      });
      return nextActive;
    },

    closeOtherPanes(keepPaneId: string): PaneTarget | null {
      hydrate();
      const kept = findPaneLeaf(state.root, keepPaneId);
      const primary = findPaneLeaf(state.root, PRIMARY_PANE_ID) as PaneLeaf;
      const promoted = kept && kept.id !== PRIMARY_PANE_ID ? paneTarget(kept) : null;
      emit({
        root: promoted ? withTarget(primary, promoted) : primary,
        activePaneId: PRIMARY_PANE_ID,
        zoomedPaneId: null,
      });
      return promoted;
    },

    toggleZoomPane(paneId?: string) {
      hydrate();
      if (countPanes(state.root) <= 1) return;
      const target = paneId && findPaneLeaf(state.root, paneId) ? paneId : state.activePaneId;
      emit({ ...state, activePaneId: target, zoomedPaneId: state.zoomedPaneId === target ? null : target });
    },

    unzoom(): string | null {
      hydrate();
      const zoomed = state.zoomedPaneId;
      if (!zoomed) return null;
      emit({ ...state, zoomedPaneId: null, activePaneId: zoomed });
      return zoomed;
    },

    focusDirection(dir: "prev" | "next"): string | null {
      hydrate();
      const all = leaves();
      if (all.length <= 1) return null;
      const idx = all.findIndex((leaf) => leaf.id === state.activePaneId);
      const current = idx >= 0 ? idx : 0;
      const nextIdx = dir === "next" ? (current + 1) % all.length : (current - 1 + all.length) % all.length;
      const next = all[nextIdx].id;
      emit({ ...state, activePaneId: next, zoomedPaneId: state.zoomedPaneId ? next : null });
      return next;
    },

    setSplitRatio(splitId: string, ratio: number) {
      hydrate();
      const clamped = clampRatio(ratio);
      const update = (node: PaneNode): PaneNode => {
        if (node.kind === "leaf") return node;
        if (node.id === splitId) return node.ratio === clamped ? node : { ...node, ratio: clamped };
        const first = update(node.first);
        const second = update(node.second);
        return first === node.first && second === node.second ? node : { ...node, first, second };
      };
      const root = update(state.root);
      if (root !== state.root) emit({ ...state, root });
    },

    applyPreset(preset: PaneLayoutPreset, delegatedThreadIds: string[] = []) {
      hydrate();
      const primary = findPaneLeaf(state.root, PRIMARY_PANE_ID) as PaneLeaf;
      const secondary = leaves().filter((leaf) => leaf.id !== PRIMARY_PANE_ID);
      const filled = secondary.filter((leaf) => paneContentKey(leaf));
      const empty = secondary.filter((leaf) => !paneContentKey(leaf));
      const pool = [...filled, ...empty];
      const take = () => pool.shift() ?? newLeaf();

      let root: PaneNode = primary;
      if (preset === "columns") {
        root = split("horizontal", primary, take());
      } else if (preset === "one_beside_two") {
        const top = take();
        root = split("horizontal", primary, split("vertical", top, take()));
      } else if (preset === "grid") {
        const right = take();
        const bottomLeft = take();
        root = split("horizontal", split("vertical", primary, right), split("vertical", bottomLeft, take()));
      } else if (preset === "spread_agents") {
        const primaryKey = paneContentKey(primary);
        const agents = [...new Set(delegatedThreadIds.filter(Boolean))]
          .filter((id) => paneContentKey({ threadId: id }) !== primaryKey)
          .slice(0, MAX_PANES - 1);
        if (!agents.length) {
          root = split("horizontal", primary, take());
        } else {
          const spare = [...empty];
          const panes = agents.map((threadId) => secondary.find((leaf) => leaf.threadId === threadId)
            ?? (spare.length ? withTarget(spare.shift() as PaneLeaf, { threadId, search: "" }) : newLeaf({ threadId, search: "" })));
          let right: PaneNode = panes[panes.length - 1];
          for (let i = panes.length - 2; i >= 0; i -= 1) right = split("vertical", panes[i], right, 1 / (panes.length - i));
          root = split("horizontal", primary, right);
        }
      }
      emit({
        root,
        activePaneId: findPaneLeaf(root, state.activePaneId) ? state.activePaneId : PRIMARY_PANE_ID,
        zoomedPaneId: null,
      });
    },

    targets(): Record<string, PaneTarget> {
      hydrate();
      const out: Record<string, PaneTarget> = {};
      for (const leaf of leaves()) if (leaf.id !== PRIMARY_PANE_ID) out[leaf.id] = paneTarget(leaf);
      return out;
    },

    restoreTargets(targets: Record<string, PaneTarget>) {
      hydrate();
      const primaryKey = paneContentKey(findPaneLeaf(state.root, PRIMARY_PANE_ID) as PaneLeaf);
      const used = new Set<string>(primaryKey ? [primaryKey] : []);
      const root = mapLeaves(state.root, (leaf) => {
        if (leaf.id === PRIMARY_PANE_ID) return leaf;
        const raw = targets[leaf.id];
        const target = raw ? { threadId: String(raw.threadId || ""), search: String(raw.search || "") } : paneTarget(leaf);
        const key = paneContentKey(target);
        if (key && used.has(key)) return sameTarget(leaf, { threadId: "", search: "" }) ? leaf : withTarget(leaf, { threadId: "", search: "" });
        if (key) used.add(key);
        return sameTarget(leaf, target) ? leaf : withTarget(leaf, target);
      });
      if (root !== state.root) emit({ ...state, root });
    },

    recordNavigation(apply: () => void) {
      hydrate();
      const before = store.targets();
      apply();
      const after = store.targets();
      if (JSON.stringify(before) === JSON.stringify(after) || typeof window === "undefined") return;
      const key = `${HISTORY_KEY}:${workspace}`;
      const current = window.history.state && typeof window.history.state === "object" ? window.history.state as Record<string, unknown> : {};
      window.history.replaceState({ ...current, [key]: before }, "");
      window.history.pushState({ [key]: after }, "");
    },

    flush,
  };
  return store;
}

const stores = new Map<string, PaneLayoutStore>();

export function paneLayoutStoreFor(workspace = "chat"): PaneLayoutStore {
  let store = stores.get(workspace);
  if (!store) {
    store = createPaneLayoutStore(workspace);
    stores.set(workspace, store);
  }
  return store;
}

export const paneLayoutStore = paneLayoutStoreFor("chat");

export function usePaneLayout(store: PaneLayoutStore = paneLayoutStore): PaneLayoutState {
  return useSyncExternalStore(store.subscribe, store.getSnapshot, store.getSnapshot);
}
