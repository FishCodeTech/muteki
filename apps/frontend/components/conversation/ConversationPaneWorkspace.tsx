"use client";

import React, { useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { cn } from "@/lib/cn";
import { setPaneResizing } from "@/lib/paneResize";
import {
  countPanes,
  listPaneLeaves,
  MAX_PANES,
  paneContentKey,
  PRIMARY_PANE_ID,
  usePaneLayout,
  type PaneLayoutStore,
  type PaneLeaf,
  type PaneLayoutPreset,
  type PaneNode,
  type PaneSplit,
  type PaneTarget,
} from "@/lib/paneLayoutStore";
import {
  Button,
  IconButton,
  Input,
  Menu,
  MenuItem,
  MenuSeparator,
  MenuSub,
  Tooltip,
} from "@muteki/ui";
import { Icon } from "@muteki/ui";

export interface PaneThreadOption {
  thread_id: string;
  title?: string;
  project_name?: string;
  updated_at?: string;
}

export interface PaneChildContext {
  store: PaneLayoutStore;
  paneId: string;
  isActive: boolean;
  isPrimary: boolean;
  isZoomed: boolean;
  paneCount: number;
  onFocus: () => void;
  onClose: () => void;
  onReplace: () => void;
  onSelectThread: (threadId: string) => void;
}

export const PANE_MIN_WIDTH = 340;
export const PANE_MIN_HEIGHT = 220;
const SEPARATOR = 3;
const HALF = SEPARATOR / 2;

export function focusPane(workspace: string, paneId: string) {
  if (typeof window === "undefined") return;
  window.requestAnimationFrame(() => {
    const scope = document.querySelector<HTMLElement>(`[data-pane-workspace="${CSS.escape(workspace)}"]`);
    const pane = scope?.querySelector<HTMLElement>(`[data-pane-id="${CSS.escape(paneId)}"]`);
    if (!pane) return;
    if (pane.contains(document.activeElement) && document.activeElement !== pane) return;
    const target = pane.querySelector<HTMLElement>("[data-c34-composer]")
      || pane.querySelector<HTMLElement>("[data-pane-picker-input]")
      || pane.querySelector<HTMLElement>("main");
    (target || pane).focus({ preventScroll: true });
  });
}

function usePaneLayoutItems({
  store,
  paneId,
  delegatedThreadIds = [],
  onPromote,
}: {
  store: PaneLayoutStore;
  paneId: string;
  delegatedThreadIds?: string[];
  onPromote?: (target: PaneTarget) => void;
}) {
  const layout = usePaneLayout(store);
  const paneCount = countPanes(layout.root);
  const canSplit = paneCount < MAX_PANES;
  const isZoomed = layout.zoomedPaneId === paneId;
  const isPrimary = store.isPrimaryPane(paneId);

  const apply = (preset: PaneLayoutPreset) => {
    store.applyPreset(preset, delegatedThreadIds);
    focusPane(store.workspace, store.getSnapshot().activePaneId);
  };
  const splitHere = (axis: "horizontal" | "vertical") => {
    const created = store.splitPane(paneId, axis);
    if (created) focusPane(store.workspace, created);
  };

  const items = (
    <>
      <MenuItem icon="split" shortcut={"⌘\\"} disabled={!canSplit} onSelect={() => splitHere("horizontal")}>
        向右分屏
      </MenuItem>
      <MenuItem icon="panelBottom" shortcut={"⌘⇧\\"} disabled={!canSplit} onSelect={() => splitHere("vertical")}>
        向下分屏
      </MenuItem>
      {paneCount > 1 ? (
        <>
          <MenuItem
            icon={isZoomed ? "minimize" : "maximize"}
            shortcut="⌘⇧Z"
            onSelect={() => { store.toggleZoomPane(paneId); focusPane(store.workspace, paneId); }}
          >
            {isZoomed ? "还原窗格" : "放大当前窗格"}
          </MenuItem>
          {!isPrimary ? (
            <MenuItem
              icon="x"
              onSelect={() => {
                const next = store.closePane(paneId);
                if (next) focusPane(store.workspace, next);
              }}
            >
              关闭当前窗格
            </MenuItem>
          ) : null}
          <MenuItem
            icon="panel"
            onSelect={() => {
              const promoted = store.closeOtherPanes(paneId);
              if (promoted) onPromote?.(promoted);
              focusPane(store.workspace, PRIMARY_PANE_ID);
            }}
          >
            关闭其他窗格
          </MenuItem>
        </>
      ) : null}
      <MenuSeparator />
      <MenuItem icon="panel" onSelect={() => apply("single")}>
        单窗格
      </MenuItem>
      <MenuItem icon="columns" onSelect={() => apply("columns")}>
        双列并排
      </MenuItem>
      <MenuItem icon="panel" onSelect={() => apply("one_beside_two")}>
        左一右二
      </MenuItem>
      <MenuItem icon="grid" onSelect={() => apply("grid")}>
        四宫格
      </MenuItem>
      <MenuItem
        icon="user"
        disabled={delegatedThreadIds.length === 0}
        onSelect={() => apply("spread_agents")}
      >
        平铺委派线程{delegatedThreadIds.length > 0 ? ` (${delegatedThreadIds.length})` : "（无可打开的线程）"}
      </MenuItem>
    </>
  );
  return { paneCount, items };
}

export function PaneLayoutSubmenu(props: {
  store: PaneLayoutStore;
  paneId: string;
  delegatedThreadIds?: string[];
  onPromote?: (target: PaneTarget) => void;
}) {
  const { paneCount, items } = usePaneLayoutItems(props);
  return (
    <MenuSub icon="columns" label={paneCount > 1 ? `分屏与布局（${paneCount}/${MAX_PANES}）` : "分屏与布局"}>
      {items}
    </MenuSub>
  );
}

export function PaneLayoutMenu({
  store,
  paneId,
  delegatedThreadIds = [],
  compact = false,
  onPromote,
}: {
  store: PaneLayoutStore;
  paneId: string;
  delegatedThreadIds?: string[];
  compact?: boolean;
  onPromote?: (target: PaneTarget) => void;
}) {
  const { paneCount, items } = usePaneLayoutItems({ store, paneId, delegatedThreadIds, onPromote });

  return (
    <Menu
      trigger={(
        <IconButton
          icon="columns"
          label={paneCount > 1 ? `分屏布局（${paneCount}/${MAX_PANES}）` : "分屏与布局"}
          active={paneCount > 1}
          size={compact ? "xs" : "sm"}
          data-testid={`pane-layout-menu-${paneId}`}
        />
      )}
    >
      {items}
    </Menu>
  );
}

function WaitingPanePicker({
  paneId,
  threads,
  openIn,
  onSelectThread,
  onClose,
}: {
  paneId: string;
  threads: PaneThreadOption[];
  openIn: (threadId: string) => string | null;
  onSelectThread: (threadId: string) => void;
  onClose: () => void;
}) {
  const [query, setQuery] = useState("");
  const [cursor, setCursor] = useState(0);
  const [feedback, setFeedback] = useState("");
  const listId = useId();
  const filtered = useMemo(() => {
    const q = query.trim().toLowerCase();
    const list = threads.filter((t) => t.thread_id);
    if (!q) return list.slice(0, 24);
    return list
      .filter((t) =>
        (t.title || "").toLowerCase().includes(q) ||
        (t.project_name || "").toLowerCase().includes(q) ||
        t.thread_id.toLowerCase().includes(q),
      )
      .slice(0, 24);
  }, [query, threads]);
  const selected = filtered.length ? Math.min(cursor, filtered.length - 1) : -1;
  const optionId = (index: number) => `${listId}-option-${index}`;

  useEffect(() => {
    if (selected < 0) return;
    document.getElementById(optionId(selected))?.scrollIntoView({ block: "nearest" });
  });

  const choose = (index: number) => {
    const item = filtered[index];
    if (!item) {
      setFeedback(query.trim() ? `没有与「${query.trim()}」匹配的对话` : "暂无可选对话");
      return;
    }
    onSelectThread(item.thread_id);
  };

  return (
    <div
      className="flex h-full min-h-0 flex-col bg-cx-bg"
      data-testid={`waiting-pane-${paneId}`}
    >
      <div className="flex h-11 shrink-0 items-center justify-between gap-2 border-b border-cx-border px-3">
        <div className="flex min-w-0 items-center gap-2 text-cx-sm font-medium text-cx-fg">
          <Icon name="columns" size={14} className="shrink-0 text-cx-fg-3" />
          <span className="truncate">选择要在该窗格打开的对话</span>
        </div>
        <Tooltip content="关闭此窗格">
          <IconButton icon="x" label="关闭此窗格" size="xs" onClick={onClose} data-testid={`pane-close-${paneId}`} />
        </Tooltip>
      </div>
      <div className="flex min-h-0 flex-1 flex-col items-center justify-center overflow-y-auto p-4">
        <div className="w-full max-w-md rounded-xl ring-1 ring-cx-ring bg-cx-elevated p-4 shadow-cx-sm">
          <Input
            value={query}
            onChange={(e) => { setQuery(e.target.value); setCursor(0); setFeedback(""); }}
            onKeyDown={(e) => {
              if (e.nativeEvent.isComposing) return;
              if (e.key === "ArrowDown" || e.key === "ArrowUp") {
                e.preventDefault();
                if (!filtered.length) return;
                const step = e.key === "ArrowDown" ? 1 : -1;
                setCursor((selected + step + filtered.length) % filtered.length);
              } else if (e.key === "Home" && filtered.length && !query) {
                e.preventDefault();
                setCursor(0);
              } else if (e.key === "End" && filtered.length && !query) {
                e.preventDefault();
                setCursor(filtered.length - 1);
              } else if (e.key === "Enter") {
                e.preventDefault();
                choose(selected);
              }
            }}
            placeholder="搜索对话标题或 ID，或在左侧栏点击任意对话…"
            aria-label="搜索对话"
            role="combobox"
            aria-expanded="true"
            aria-controls={listId}
            aria-autocomplete="list"
            aria-activedescendant={selected >= 0 ? optionId(selected) : undefined}
            data-pane-picker-input=""
            className="mb-3"
            autoFocus
          />
          <p className="sr-only" aria-live="polite">{feedback || (query.trim() ? `${filtered.length} 个结果` : "")}</p>
          {feedback ? <p className="mb-2 text-cx-xs text-cx-warning" data-testid={`waiting-pane-feedback-${paneId}`}>{feedback}</p> : null}
          <div id={listId} role="listbox" aria-label="可打开的对话" className="max-h-64 space-y-1 overflow-y-auto">
            {filtered.length === 0 ? (
              <p className="py-6 text-center text-cx-xs text-cx-fg-4">
                {query.trim() ? "没有匹配的对话，请换个关键词或在左侧栏点击对话" : "暂无可选对话，请直接在左侧栏点击任意对话"}
              </p>
            ) : (
              filtered.map((item, index) => {
                const openElsewhere = openIn(item.thread_id);
                return (
                  <button
                    key={item.thread_id}
                    id={optionId(index)}
                    type="button"
                    role="option"
                    tabIndex={-1}
                    aria-selected={index === selected}
                    onMouseMove={() => { if (index !== selected) setCursor(index); }}
                    onClick={() => choose(index)}
                    className={cn(
                      "flex w-full items-center justify-between gap-2 rounded-lg px-2.5 py-2 text-left text-cx-sm text-cx-fg transition-colors hover:bg-cx-hover",
                      index === selected && "bg-cx-hover ring-1 ring-inset ring-cx-accent/40",
                    )}
                  >
                    <span className="min-w-0 truncate font-medium">
                      {item.title || item.thread_id}
                    </span>
                    <span className="flex shrink-0 items-center gap-1">
                      {openElsewhere ? (
                        <span className="rounded bg-cx-accent/15 px-1.5 py-0.5 text-cx-2xs text-cx-accent">已在其他窗格</span>
                      ) : null}
                      {item.project_name ? (
                        <span className="rounded bg-cx-hover px-1.5 py-0.5 text-cx-2xs text-cx-fg-3">
                          {item.project_name}
                        </span>
                      ) : null}
                    </span>
                  </button>
                );
              })
            )}
          </div>
        </div>
      </div>
    </div>
  );
}

type Rect = { x: number; y: number; w: number; h: number };
type Edges = { left: boolean; right: boolean; top: boolean; bottom: boolean };
type LeafBox = { leaf: PaneLeaf; rect: Rect; edges: Edges };
type SeparatorBox = { split: PaneSplit; rect: Rect; ratio: number; min: number; max: number };

function minExtent(node: PaneNode, axis: "horizontal" | "vertical"): number {
  if (node.kind === "leaf") return axis === "horizontal" ? PANE_MIN_WIDTH : PANE_MIN_HEIGHT;
  const first = minExtent(node.first, axis);
  const second = minExtent(node.second, axis);
  return node.axis === axis ? first + second + SEPARATOR : Math.max(first, second);
}

function ratioBounds(split: PaneSplit, totalPx: number): { min: number; max: number } {
  const first = minExtent(split.first, split.axis);
  const second = minExtent(split.second, split.axis);
  if (totalPx <= 0) return { min: 0.05, max: 0.95 };
  if (totalPx < first + second) {
    const fixed = first / (first + second);
    return { min: fixed, max: fixed };
  }
  return { min: first / totalPx, max: 1 - second / totalPx };
}

function computeLayout(root: PaneNode, size: { width: number; height: number }) {
  const leaves: LeafBox[] = [];
  const separators: SeparatorBox[] = [];
  const visit = (node: PaneNode, rect: Rect, edges: Edges) => {
    if (node.kind === "leaf") {
      leaves.push({ leaf: node, rect, edges });
      return;
    }
    const horizontal = node.axis === "horizontal";
    const total = horizontal ? rect.w * size.width : rect.h * size.height;
    const bounds = ratioBounds(node, total);
    const ratio = Math.min(bounds.max, Math.max(bounds.min, node.ratio));
    separators.push({ split: node, rect, ratio, ...bounds });
    if (horizontal) {
      visit(node.first, { ...rect, w: rect.w * ratio }, { ...edges, right: true });
      visit(node.second, { ...rect, x: rect.x + rect.w * ratio, w: rect.w * (1 - ratio) }, { ...edges, left: true });
    } else {
      visit(node.first, { ...rect, h: rect.h * ratio }, { ...edges, bottom: true });
      visit(node.second, { ...rect, y: rect.y + rect.h * ratio, h: rect.h * (1 - ratio) }, { ...edges, top: true });
    }
  };
  visit(root, { x: 0, y: 0, w: 1, h: 1 }, { left: false, right: false, top: false, bottom: false });
  return { leaves, separators };
}

const pct = (value: number) => `${(value * 100).toFixed(4)}%`;

function boxStyle(rect: Rect, edges: Edges): React.CSSProperties {
  const l = edges.left ? HALF : 0;
  const r = edges.right ? HALF : 0;
  const t = edges.top ? HALF : 0;
  const b = edges.bottom ? HALF : 0;
  return {
    left: `calc(${pct(rect.x)} + ${l}px)`,
    top: `calc(${pct(rect.y)} + ${t}px)`,
    width: `calc(${pct(rect.w)} - ${l + r}px)`,
    height: `calc(${pct(rect.h)} - ${t + b}px)`,
  };
}

function leafOrder(id: string): number {
  if (id === PRIMARY_PANE_ID) return -1;
  const match = /-(\d+)$/.exec(id);
  return match ? Number(match[1]) : Number.MAX_SAFE_INTEGER;
}

function PaneSeparator({
  box,
  store,
  workspaceRef,
  size,
}: {
  box: SeparatorBox;
  store: PaneLayoutStore;
  workspaceRef: React.RefObject<HTMLDivElement | null>;
  size: { width: number; height: number };
}) {
  const { split, rect, ratio, min, max } = box;
  const horizontal = split.axis === "horizontal";
  const set = (next: number) => store.setSplitRatio(split.id, Math.min(max, Math.max(min, next)));

  const onPointerDown = (event: React.PointerEvent<HTMLDivElement>) => {
    if (event.button !== 0) return;
    event.preventDefault();
    const workspace = workspaceRef.current;
    if (!workspace) return;
    const bounds = workspace.getBoundingClientRect();
    const start = horizontal ? bounds.left + rect.x * bounds.width : bounds.top + rect.y * bounds.height;
    const total = horizontal ? rect.w * bounds.width : rect.h * bounds.height;
    if (total <= 0) return;
    const handle = event.currentTarget;
    handle.setPointerCapture(event.pointerId);
    setPaneResizing(true);
    const onMove = (move: PointerEvent) => set(((horizontal ? move.clientX : move.clientY) - start) / total);
    const onUp = () => {
      handle.removeEventListener("pointermove", onMove);
      handle.removeEventListener("pointerup", onUp);
      handle.removeEventListener("pointercancel", onUp);
      setPaneResizing(false);
      store.flush();
    };
    handle.addEventListener("pointermove", onMove);
    handle.addEventListener("pointerup", onUp);
    handle.addEventListener("pointercancel", onUp);
  };

  const onKeyDown = (event: React.KeyboardEvent<HTMLDivElement>) => {
    const step = event.shiftKey ? 0.1 : 0.02;
    const back = horizontal ? "ArrowLeft" : "ArrowUp";
    const forward = horizontal ? "ArrowRight" : "ArrowDown";
    let next: number | null = null;
    if (event.key === back) next = ratio - step;
    else if (event.key === forward) next = ratio + step;
    else if (event.key === "Home") next = min;
    else if (event.key === "End") next = max;
    else if (event.key === "Enter") next = 0.5;
    if (next === null) return;
    event.preventDefault();
    set(next);
  };

  const position = horizontal
    ? { left: `calc(${pct(rect.x + rect.w * ratio)} - ${HALF}px)`, top: pct(rect.y), width: SEPARATOR, height: pct(rect.h) }
    : { top: `calc(${pct(rect.y + rect.h * ratio)} - ${HALF}px)`, left: pct(rect.x), height: SEPARATOR, width: pct(rect.w) };
  const now = Math.round(ratio * 100);
  const fixed = min === max;
  return (
    <div
      role="separator"
      tabIndex={0}
      aria-orientation={horizontal ? "vertical" : "horizontal"}
      aria-label={horizontal ? "调整左右窗格宽度" : "调整上下窗格高度"}
      aria-valuemin={Math.round(min * 100)}
      aria-valuemax={Math.round(max * 100)}
      aria-valuenow={now}
      aria-valuetext={horizontal ? `左侧 ${now}%，右侧 ${100 - now}%` : `上方 ${now}%，下方 ${100 - now}%`}
      aria-disabled={fixed || undefined}
      title={size.width ? "拖动或用方向键调整，回车恢复均分" : undefined}
      data-testid={`pane-separator-${split.id}`}
      onPointerDown={onPointerDown}
      onDoubleClick={() => set(0.5)}
      onKeyDown={onKeyDown}
      className={cn(
        "absolute z-20 bg-cx-border outline-none transition-colors hover:bg-cx-accent/60 focus-visible:bg-cx-accent",
        "after:absolute after:content-['']",
        horizontal ? "cursor-col-resize after:inset-y-0 after:-left-1 after:-right-1" : "cursor-row-resize after:inset-x-0 after:-top-1 after:-bottom-1",
      )}
      style={position}
    />
  );
}

export function ConversationPaneWorkspace({
  store,
  primaryPane,
  threads,
  renderSecondaryPane,
}: {
  store: PaneLayoutStore;
  primaryPane: ReactNode;
  threads: PaneThreadOption[];
  renderSecondaryPane: (leaf: PaneLeaf, ctx: PaneChildContext) => ReactNode;
}) {
  const layout = usePaneLayout(store);
  const paneCount = countPanes(layout.root);
  const workspaceRef = useRef<HTMLDivElement | null>(null);
  const [size, setSize] = useState({ width: 0, height: 0 });

  useLayoutEffect(() => {
    const node = workspaceRef.current;
    if (!node) return;
    const measure = () => {
      const { width, height } = node.getBoundingClientRect();
      setSize((previous) => (previous.width === width && previous.height === height ? previous : { width, height }));
    };
    measure();
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver(measure);
    observer.observe(node);
    return () => observer.disconnect();
  }, []);

  const { leaves, separators } = useMemo(() => computeLayout(layout.root, size), [layout.root, size]);
  const ordered = useMemo(() => [...leaves].sort((a, b) => leafOrder(a.leaf.id) - leafOrder(b.leaf.id)), [leaves]);
  const contentPanes = useMemo(() => {
    const map = new Map<string, string>();
    for (const leaf of listPaneLeaves(layout.root)) {
      const key = paneContentKey(leaf);
      if (key) map.set(key, leaf.id);
    }
    return map;
  }, [layout.root]);
  const zoomed = layout.zoomedPaneId;

  useEffect(() => {
    if (!zoomed) return;
    const pane = workspaceRef.current?.querySelector<HTMLElement>(`[data-pane-id="${CSS.escape(zoomed)}"]`);
    if (pane && !pane.contains(document.activeElement)) focusPane(store.workspace, zoomed);
  }, [zoomed, store.workspace]);

  return (
    <div
      ref={workspaceRef}
      className="relative min-h-0 min-w-0 flex-1 overflow-hidden"
      data-testid="conversation-pane-workspace"
      data-pane-workspace={store.workspace}
      data-pane-count={paneCount}
    >
      {ordered.map(({ leaf, rect, edges }) => {
        const isPrimary = leaf.id === PRIMARY_PANE_ID;
        const isActive = layout.activePaneId === leaf.id;
        const isZoomed = zoomed === leaf.id;
        const hidden = Boolean(zoomed && !isZoomed);
        const split = paneCount > 1;
        const close = () => {
          const next = store.closePane(leaf.id);
          if (next) focusPane(store.workspace, next);
        };
        const select = (threadId: string) => {
          const shown = store.openInPane(leaf.id, { threadId, search: "" });
          if (shown) focusPane(store.workspace, shown);
        };
        const ctx: PaneChildContext = {
          store,
          paneId: leaf.id,
          isActive,
          isPrimary,
          isZoomed,
          paneCount,
          onFocus: () => store.setActivePane(leaf.id),
          onClose: close,
          onReplace: () => { store.openInPane(leaf.id, { threadId: "", search: "" }); focusPane(store.workspace, leaf.id); },
          onSelectThread: select,
        };
        const content = isPrimary
          ? primaryPane
          : paneContentKey(leaf)
            ? renderSecondaryPane(leaf, ctx)
            : (
              <WaitingPanePicker
                paneId={leaf.id}
                threads={threads}
                openIn={(threadId) => {
                  const pane = contentPanes.get(paneContentKey({ threadId }));
                  return pane && pane !== leaf.id ? pane : null;
                }}
                onSelectThread={select}
                onClose={close}
              />
            );
        return (
          <section
            key={leaf.id}
            data-pane-id={leaf.id}
            data-pane-active={isActive ? "true" : "false"}
            aria-label={split ? (isPrimary ? "主窗格" : "分屏窗格") : undefined}
            aria-current={split && isActive ? "true" : undefined}
            aria-hidden={hidden || undefined}
            inert={hidden || undefined}
            tabIndex={-1}
            onPointerDownCapture={() => store.setActivePane(leaf.id)}
            onFocusCapture={() => store.setActivePane(leaf.id)}
            className={cn(
              "absolute flex min-h-0 min-w-0 flex-col overflow-hidden bg-cx-bg outline-none",
              split && isActive && !isZoomed && "ring-1 ring-inset ring-cx-accent/55",
              isZoomed && "z-30",
              hidden && "invisible",
            )}
            style={isZoomed || !split ? { left: 0, top: 0, width: "100%", height: "100%" } : boxStyle(rect, edges)}
          >
            {split && isActive && !isZoomed ? (
              <span aria-hidden="true" className="pointer-events-none absolute inset-x-0 top-0 z-40 h-0.5 bg-cx-accent/70" />
            ) : null}
            {isZoomed ? (
              <div className="flex h-8 shrink-0 items-center justify-between border-b border-cx-border bg-cx-elevated px-3 text-cx-xs text-cx-fg-2">
                <span>已放大当前窗格</span>
                <Button
                  size="xs"
                  variant="ghost"
                  icon="minimize"
                  data-testid={`pane-unzoom-${leaf.id}`}
                  onClick={() => { const previous = store.unzoom(); if (previous) focusPane(store.workspace, previous); }}
                >
                  还原 (Esc)
                </Button>
              </div>
            ) : null}
            {content}
          </section>
        );
      })}
      {!zoomed ? separators.map((box) => (
        <PaneSeparator key={box.split.id} box={box} store={store} workspaceRef={workspaceRef} size={size} />
      )) : null}
    </div>
  );
}
