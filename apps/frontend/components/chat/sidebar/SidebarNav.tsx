"use client";

import React, { memo, useCallback, useEffect, useId, useMemo, useRef, useState } from "react";
import { AnimatePresence, motion } from "motion/react";
import { cn } from "@/lib/cn";
import { copyToClipboard } from "@/lib/clipboard";
import { resolveAppUrl } from "@/lib/appOrigin";
import { Icon } from "@muteki/ui";
import { useDesktopChrome } from "@/components/DesktopConnection";
import {
  Collapse,
  EASE_OUT,
  EmptyState,
  IconButton,
  Menu,
  MenuItem,
  MenuLabel,
  MenuScope,
  MenuSeparator,
  MenuSub,
  Popover,
  ScrollArea,
  splitShortcut,
  handleMenuKeyDown,
  shouldUseNativeContextMenu,
  toast,
  useReducedMotion,
  type Placement,
} from "@muteki/ui";
import {
  FolderHeader,
  ROW_SELECTOR,
  SectionLabel,
  SkeletonRows,
  ThreadRow,
  rowClockLabel,
  type RowDragHandlers,
} from "./rows";
import type { NavItem, NavSection, SidebarNavProps, SidebarSortMode } from "./types";
import { ThreadHoverCard } from "./ThreadHoverCard";
import { SnoozeDialog } from "./SnoozeDialog";
import { createDragGhost, type DragGhost } from "./dragGhost";
import { formatWakeTime, snoozePresets } from "@/lib/sidebarInbox";
import { useShortcutBindings } from "@/lib/shortcutBindings";
import { cancelPaneDrag, commitPaneDrag, setHoveredSidebarThread, updatePaneDrag } from "@/lib/paneDragChannel";
import { displayThreadTitle } from "./title";

const COLLAPSED_SECTIONS_KEY = "muteki.sidebar.collapsed-sections.v1";
const HOVER_CARD_DELAY_MS = 450;
const JUMP_HINT_DELAY_MS = 250;
const DRAG_SCROLL_EDGE = 40;
const DRAG_SCROLL_MAX_SPEED = 14;
const isMacPlatform = () => typeof navigator !== "undefined" && /Mac|iPhone|iPad/.test(navigator.platform || navigator.userAgent);

type MenuTarget =
  | { kind: "item"; item: NavItem; section: NavSection }
  | { kind: "bulk"; ids: string[] }
  | { kind: "folder"; section: NavSection; sectionKey: string }
  | { kind: "pinned"; section: NavSection };

interface OpenMenu {
  key: string;
  target: MenuTarget;
  point: { x: number; y: number } | null;
  placement: Placement;
  returnFocus: HTMLElement | null;
}

type PointerDragState = {
  kind: "item" | "section";
  sourceId: string;
  sectionKey: string;
  label: string;
  startIndex: number;
  startX: number;
  startY: number;
  active: boolean;
  captureTarget?: HTMLElement;
  pointerId?: number;
  reorder?: (sourceId: string, targetId: string) => void;
  crossDrop?: (targetSectionKey: string, targetItemId: string | null) => void;
};

type DragSource = Omit<PointerDragState, "startX" | "startY" | "active" | "captureTarget" | "pointerId">;

function useStableHandler<Args extends unknown[], Result>(handler: (...args: Args) => Result): (...args: Args) => Result {
  const ref = useRef(handler);
  ref.current = handler;
  return useCallback((...args: Args) => ref.current(...args), []);
}

function useStableDragHandlers(handlers: RowDragHandlers): RowDragHandlers {
  const ref = useRef(handlers);
  ref.current = handlers;
  return useMemo<RowDragHandlers>(() => ({
    onPointerDown: (event) => ref.current.onPointerDown(event),
    onPointerMove: (event) => ref.current.onPointerMove(event),
    onPointerUp: (event) => ref.current.onPointerUp(event),
    onPointerCancel: () => ref.current.onPointerCancel(),
  }), []);
}

const SORT_LABEL: Record<SidebarSortMode, string> = {
  priority: "优先级",
  updated: "最近更新",
  manual: "手动排序",
};

const SORT_DESCRIPTION: Record<SidebarSortMode, string> = {
  priority: "运行中与待处理的对话靠前",
  updated: "按最后活动时间分组",
  manual: "拖拽或 ⌥↑ / ⌥↓ 调整顺序",
};

function sameElementDeps(a: readonly unknown[], b: readonly unknown[]): boolean {
  return a.length === b.length && a.every((value, index) => Object.is(value, b[index]));
}

function collapsedStorageKey(namespace?: string): string {
  return namespace ? `${COLLAPSED_SECTIONS_KEY}.${namespace}` : COLLAPSED_SECTIONS_KEY;
}

function readCollapsed(namespace?: string): Set<string> {
  try {
    const saved = JSON.parse(localStorage.getItem(collapsedStorageKey(namespace)) || "[]");
    return new Set(Array.isArray(saved) ? saved.filter((id): id is string => typeof id === "string") : []);
  } catch {
    return new Set();
  }
}

function persistCollapsed(ids: Set<string>, namespace?: string): void {
  try {
    localStorage.setItem(collapsedStorageKey(namespace), JSON.stringify([...ids]));
  } catch {
  }
}

function sectionKeyOf(section: NavSection): string {
  return section.id || section.title;
}

function absoluteHref(href: string): string {
  try {
    return resolveAppUrl(href).toString();
  } catch {
    return href;
  }
}

export const SidebarNav = memo(function SidebarNav({
  labels,
  storageNamespace,
  projectFilter,
  bulkActions,
  sections,
  activitySections = [],
  activityView = false,
  activityBadge = 0,
  onToggleActivityView,
  activityOptions,
  activeId,
  onSelect,
  onNewChat,
  onCreateFolder,
  onDeleteEmptyFolders,
  emptyFolderCount = 0,
  onOpenSearch,
  sortMode = "updated",
  onSortChange,
  groupMode = "project",
  onGroupChange,
  className = "",
  loading = false,
  paneWorkspace,
  paneMap,
  onOpenInSplit,
  canOpenInSplit = true,
}: SidebarNavProps) {
  const paneWorkspaceRef = useRef(paneWorkspace);
  paneWorkspaceRef.current = paneWorkspace;
  const instanceId = useId();
  const listId = `${instanceId}-list`;
  const projectsId = `${instanceId}-projects`;
  const desktop = useDesktopChrome()?.native === true;
  const shortcuts = useShortcutBindings();
  const reduced = useReducedMotion();
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [collapsedIds, setCollapsedIds] = useState<Set<string>>(() => new Set());
  const [projectsCollapsed, setProjectsCollapsed] = useState(false);
  const [emptyProjectsOpen, setEmptyProjectsOpen] = useState(false);
  const [expandedPreviewIds, setExpandedPreviewIds] = useState<Set<string>>(() => new Set());
  const [menu, setMenu] = useState<OpenMenu | null>(null);
  const [draggedItem, setDraggedItem] = useState<{ sectionKey: string; itemId: string } | null>(null);
  const [dragOverItem, setDragOverItem] = useState<{ sectionKey: string; itemId: string } | null>(null);
  const [draggedSection, setDraggedSection] = useState<string | null>(null);
  const [dragOverSection, setDragOverSection] = useState<string | null>(null);
  const [liveMessage, setLiveMessage] = useState("");
  const [selectedIds, setSelectedIds] = useState<Set<string>>(() => new Set());
  const selectionAnchorRef = useRef<string | null>(null);
  const [renamingId, setRenamingId] = useState<string | null>(null);
  const [hoverCard, setHoverCard] = useState<{ item: NavItem; element: HTMLElement } | null>(null);
  const hoverCardRef = useRef(hoverCard);
  hoverCardRef.current = hoverCard;
  const hoverTimerRef = useRef<number | undefined>(undefined);
  const [jumpHints, setJumpHints] = useState<Map<string, number> | null>(null);
  const [snoozeDialog, setSnoozeDialog] = useState<{ ids: string[]; subject: string; apply: (until: number) => void } | null>(null);
  const [pageLimits, setPageLimits] = useState<Record<string, number>>({});

  const listRef = useRef<HTMLDivElement>(null);
  const searchRef = useRef<HTMLButtonElement>(null);
  const menuAnchorRef = useRef<HTMLElement | null>(null);
  const lastMenuRef = useRef<OpenMenu | null>(null);
  const didDragRef = useRef(false);
  const cancelClickCleanupRef = useRef<(() => void) | null>(null);
  const dragListenersCleanupRef = useRef<(() => void) | null>(null);
  const pointerDragRef = useRef<PointerDragState | null>(null);
  const dragGhostRef = useRef<DragGhost | null>(null);
  const dragFrameRef = useRef({ id: 0, x: 0, y: 0, moved: false, scrollSpeed: 0 });
  const renderDragFrame = useRef<() => boolean>(() => false);
  const dragMoveStepRef = useRef<(event: PointerEvent) => void>(() => {});
  const dragUpStepRef = useRef<(event: PointerEvent) => void>(() => {});

  useEffect(() => {
    setCollapsedIds(readCollapsed(storageNamespace));
  }, [storageNamespace]);

  useEffect(() => {
    const timer = window.setInterval(() => setNowMs(Date.now()), 30_000);
    return () => window.clearInterval(timer);
  }, []);

  useEffect(() => {
    if (!onToggleActivityView) return;
    const onShortcut = (event: KeyboardEvent) => {
      if (event.altKey && (event.metaKey || event.ctrlKey) && event.code === "KeyU") {
        event.preventDefault();
        onToggleActivityView();
      }
    };
    window.addEventListener("keydown", onShortcut);
    return () => window.removeEventListener("keydown", onShortcut);
  }, [onToggleActivityView]);

  const markAllRead = activityOptions?.unreadCount ? activityOptions.onMarkAllRead : undefined;
  useEffect(() => {
    if (!markAllRead) return;
    const onShortcut = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || !event.shiftKey || event.altKey || event.metaKey || event.ctrlKey) return;
      if (event.defaultPrevented) return;
      event.preventDefault();
      markAllRead();
    };
    window.addEventListener("keydown", onShortcut);
    return () => window.removeEventListener("keydown", onShortcut);
  }, [markAllRead]);

  const toggleSection = useCallback((key: string) => {
    setCollapsedIds((current) => {
      const next = new Set(current);
      if (next.has(key)) next.delete(key);
      else next.add(key);
      persistCollapsed(next, storageNamespace);
      return next;
    });
  }, [storageNamespace]);

  const setSectionCollapsed = useCallback((key: string, value: boolean) => {
    setCollapsedIds((current) => {
      if (current.has(key) === value) return current;
      const next = new Set(current);
      if (value) next.add(key);
      else next.delete(key);
      persistCollapsed(next, storageNamespace);
      return next;
    });
  }, [storageNamespace]);


  useEffect(() => {
    if (menu) lastMenuRef.current = menu;
  }, [menu]);

  const closeMenu = useCallback(() => {
    setMenu((current) => {
      const returnFocus = current?.returnFocus;
      if (returnFocus) {
        window.requestAnimationFrame(() => {
          const active = document.activeElement as HTMLElement | null;
          if (!active || active === document.body || active.closest("[data-cx-layer]")) {
            if (returnFocus.isConnected) returnFocus.focus({ preventScroll: true });
          }
        });
      }
      return null;
    });
  }, []);

  const openMenuFromButton = useCallback((key: string, target: MenuTarget, anchor: HTMLElement, returnFocus: HTMLElement | null) => {
    if (menu?.key === key && !menu.point) {
      closeMenu();
      return;
    }
    menuAnchorRef.current = anchor;
    setMenu({ key, target, point: null, placement: "bottom-end", returnFocus });
  }, [closeMenu, menu]);

  const openMenuAtPoint = useCallback((
    event: React.MouseEvent<HTMLElement>,
    key: string,
    target: MenuTarget,
    returnFocus: HTMLElement | null,
  ) => {
    if (event.defaultPrevented || shouldUseNativeContextMenu(event.target)) return;
    event.preventDefault();
    event.stopPropagation();
    menuAnchorRef.current = null;
    setMenu({ key, target, point: { x: event.clientX, y: event.clientY }, placement: "bottom-start", returnFocus });
  }, []);

  const rowFocusTarget = (wrapper: Element | null): HTMLElement | null => (
    wrapper?.querySelector<HTMLElement>(ROW_SELECTOR) ?? null
  );


  const clearDragState = useCallback((waitForPointerUp = false) => {
    dragListenersCleanupRef.current?.();
    dragListenersCleanupRef.current = null;
    if (paneWorkspaceRef.current) cancelPaneDrag(paneWorkspaceRef.current);
    const activeDrag = pointerDragRef.current;
    pointerDragRef.current = null;
    if (activeDrag?.captureTarget && activeDrag.pointerId !== undefined) {
      try {
        if (activeDrag.captureTarget.hasPointerCapture(activeDrag.pointerId)) {
          activeDrag.captureTarget.releasePointerCapture(activeDrag.pointerId);
        }
      } catch {
      }
    }
    cancelClickCleanupRef.current?.();
    cancelClickCleanupRef.current = null;
    dragGhostRef.current?.cancel();
    dragGhostRef.current = null;
    const frame = dragFrameRef.current;
    if (frame.id) window.cancelAnimationFrame(frame.id);
    frame.id = 0;
    frame.moved = false;
    frame.scrollSpeed = 0;
    delete document.documentElement.dataset.cxSidebarDragging;
    setDraggedItem(null);
    setDragOverItem(null);
    setDraggedSection(null);
    setDragOverSection(null);
    if (waitForPointerUp && didDragRef.current) {
      const finish = () => {
        cancelClickCleanupRef.current = null;
        window.removeEventListener("pointerup", finish, true);
        window.removeEventListener("pointercancel", finish, true);
        window.setTimeout(() => {
          didDragRef.current = false;
        }, 0);
      };
      window.addEventListener("pointerup", finish, true);
      window.addEventListener("pointercancel", finish, true);
      cancelClickCleanupRef.current = () => {
        window.removeEventListener("pointerup", finish, true);
        window.removeEventListener("pointercancel", finish, true);
      };
      return;
    }
    window.setTimeout(() => {
      didDragRef.current = false;
    }, 0);
  }, []);

  useEffect(() => () => clearDragState(), [clearDragState]);

  useEffect(() => {
    if (!draggedItem && !draggedSection) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      event.preventDefault();
      event.stopPropagation();
      clearDragState(true);
      setLiveMessage("已取消拖拽");
    };
    window.addEventListener("keydown", onKey, true);
    return () => window.removeEventListener("keydown", onKey, true);
  }, [clearDragState, draggedItem, draggedSection]);

  const dropTargetAt = (x: number, y: number, kind: PointerDragState["kind"]) => (
    document.elementFromPoint(x, y)?.closest<HTMLElement>(
      kind === "item"
        ? "[data-sidebar-item], [data-cx-folder-header][data-sidebar-section], [data-sidebar-folder-group][data-sidebar-section]"
        : "[data-cx-folder-header][data-sidebar-section]",
    ) ?? null
  );

  const updateDropTarget = (current: PointerDragState, x: number, y: number) => {
    const target = dropTargetAt(x, y, current.kind);
    if (current.kind === "item") {
      const itemId = target?.dataset.sidebarItem || null;
      const targetSection = target?.dataset.sidebarSection;
      const same = targetSection === current.sectionKey;
      const canCross = !same && Boolean(current.crossDrop)
        && Boolean(targetSection && sectionsByKey.get(targetSection)?.onAcceptItem);
      const valid = Boolean(targetSection) && (same ? Boolean(current.reorder && itemId) : canCross);
      setDragOverItem((prev) => {
        if (!valid || !targetSection) return prev === null ? prev : null;
        const nextId = itemId ?? "";
        return prev?.sectionKey === targetSection && prev.itemId === nextId
          ? prev
          : { sectionKey: targetSection, itemId: nextId };
      });
    } else if (target?.dataset.sidebarSection) {
      setDragOverSection(target.dataset.sidebarSection);
    }
  };

  const paintDragFrame = useCallback(function paintDragFrame() {
    const frame = dragFrameRef.current;
    frame.id = 0;
    if (renderDragFrame.current()) {
      frame.id = window.requestAnimationFrame(paintDragFrame);
    }
  }, []);

  renderDragFrame.current = () => {
    const list = listRef.current;
    const current = pointerDragRef.current;
    if (!current?.active) return false;
    const frame = dragFrameRef.current;
    const { x, y, moved } = frame;
    frame.moved = false;
    if (current.kind === "item" && paneWorkspaceRef.current) {
      const hit = updatePaneDrag(paneWorkspaceRef.current, {
        threadId: current.sourceId,
        title: current.label,
        x,
        y,
      });
      if (hit) {
        frame.scrollSpeed = 0;
        setDragOverItem((prev) => (prev === null ? prev : null));
        dragGhostRef.current?.setBadge(hit.label);
        if (moved) dragGhostRef.current?.move(x, y);
        return false;
      }
      dragGhostRef.current?.setBadge(null);
    }
    if (moved) {
      const rect = list?.getBoundingClientRect();
      const start = rect ? rect.top + DRAG_SCROLL_EDGE : y;
      const end = rect ? rect.bottom - DRAG_SCROLL_EDGE : y;
      const depth = y < start ? y - start : y > end ? y - end : 0;
      frame.scrollSpeed = Math.max(-DRAG_SCROLL_MAX_SPEED, Math.min(DRAG_SCROLL_MAX_SPEED, Math.round((depth / DRAG_SCROLL_EDGE) * DRAG_SCROLL_MAX_SPEED)));
    }
    if (list && frame.scrollSpeed) list.scrollTop += frame.scrollSpeed;
    updateDropTarget(current, x, y);
    if (moved) dragGhostRef.current?.move(x, y);
    return Boolean(list && frame.scrollSpeed);
  };

  dragMoveStepRef.current = (event: PointerEvent) => {
    const current = pointerDragRef.current;
    if (!current || (current.pointerId !== undefined && event.pointerId !== current.pointerId)) return;
    if (!current.active) {
      if (Math.hypot(event.clientX - current.startX, event.clientY - current.startY) < 5) return;
      current.active = true;
      didDragRef.current = true;
      if (paneWorkspaceRef.current) setHoveredSidebarThread(paneWorkspaceRef.current, null);
      closeMenu();
      const anchor = current.captureTarget;
      const source = current.kind === "item"
        ? anchor?.closest<HTMLElement>("[data-sidebar-item]")
        : anchor?.closest<HTMLElement>("[data-sidebar-folder-group]")
          ?? anchor?.closest<HTMLElement>("[data-cx-folder-header]");
      if (source) dragGhostRef.current = createDragGhost(source, current.startX, current.startY, reduced);
      document.documentElement.dataset.cxSidebarDragging = "";
      if (current.kind === "item") {
        setDraggedItem({ sectionKey: current.sectionKey, itemId: current.sourceId });
        setLiveMessage(`已拿起对话 ${current.label}，当前位置第 ${current.startIndex + 1} 项`);
      } else {
        setDraggedSection(current.sourceId);
        setLiveMessage(`已拿起项目 ${current.label}`);
      }
    }
    event.preventDefault();
    const frame = dragFrameRef.current;
    frame.x = event.clientX;
    frame.y = event.clientY;
    frame.moved = true;
    if (!frame.id) frame.id = window.requestAnimationFrame(paintDragFrame);
  };

  dragUpStepRef.current = (event: PointerEvent) => {
    const current = pointerDragRef.current;
    if (!current || (current.pointerId !== undefined && event.pointerId !== current.pointerId)) return;
    if (!current.active) {
      clearDragState();
      return;
    }
    event.preventDefault();
    if (current.kind === "item" && paneWorkspaceRef.current) {
      const committed = commitPaneDrag(paneWorkspaceRef.current, {
        threadId: current.sourceId,
        title: current.label,
        x: event.clientX,
        y: event.clientY,
      });
      if (committed?.applied) {
        dragGhostRef.current?.move(event.clientX, event.clientY);
        dragGhostRef.current?.dropInto(committed.landingRect);
        dragGhostRef.current = null;
        if (committed.announcement) setLiveMessage(committed.announcement);
        clearDragState();
        return;
      }
    }
    const target = dropTargetAt(event.clientX, event.clientY, current.kind);
    let moved = false;
    if (current.kind === "item") {
      const targetSection = target?.dataset.sidebarSection;
      const targetId = target?.dataset.sidebarItem || null;
      if (current.reorder && targetSection === current.sectionKey && targetId && targetId !== current.sourceId) {
        current.reorder(current.sourceId, targetId);
        moved = true;
        setLiveMessage(`对话 ${current.label} 已移动到第 ${Number(target?.dataset.sidebarIndex || "0") + 1} 项`);
      } else if (targetSection && targetSection !== current.sectionKey && current.crossDrop
        && sectionsByKey.get(targetSection)?.onAcceptItem) {
        current.crossDrop(targetSection, targetId);
        const blocked = itemsById.get(current.sourceId)?.moveBlockedReason;
        moved = !blocked;
        setLiveMessage(blocked
          ? `对话 ${current.label} 未移动：${blocked}`
          : `对话 ${current.label} 已移动到「${sectionsByKey.get(targetSection)?.title || "新分组"}」`);
      }
    } else {
      const targetId = target?.dataset.sidebarSection;
      if (current.reorder && targetId && targetId !== current.sourceId) {
        current.reorder(current.sourceId, targetId);
        moved = true;
        setLiveMessage(`项目 ${current.label} 已移动到 ${target?.dataset.sidebarLabel || "目标位置"} 之前`);
      }
    }
    dragGhostRef.current?.move(event.clientX, event.clientY);
    if (moved) {
      dragGhostRef.current?.drop();
      dragGhostRef.current = null;
    }
    clearDragState();
  };

  const dragHandlers = (resolve: (element: HTMLElement) => DragSource | null): RowDragHandlers => ({
    onPointerDown: (event) => {
      if (event.button !== 0 || event.pointerType === "touch") return;
      const drag = resolve(event.currentTarget);
      if (!drag) return;
      dragListenersCleanupRef.current?.();
      try {
        event.currentTarget.setPointerCapture(event.pointerId);
      } catch {
      }
      pointerDragRef.current = {
        ...drag,
        startX: event.clientX,
        startY: event.clientY,
        active: false,
        captureTarget: event.currentTarget,
        pointerId: event.pointerId,
      };
      const onWinMove = (move: PointerEvent) => dragMoveStepRef.current(move);
      const onWinUp = (up: PointerEvent) => dragUpStepRef.current(up);
      const onWinCancel = (cancel: PointerEvent) => {
        if (pointerDragRef.current?.pointerId === undefined || cancel.pointerId === pointerDragRef.current.pointerId) {
          clearDragState();
        }
      };
      const onWinBlur = () => clearDragState();
      window.addEventListener("pointermove", onWinMove, true);
      window.addEventListener("pointerup", onWinUp, true);
      window.addEventListener("pointercancel", onWinCancel, true);
      window.addEventListener("blur", onWinBlur);
      dragListenersCleanupRef.current = () => {
        window.removeEventListener("pointermove", onWinMove, true);
        window.removeEventListener("pointerup", onWinUp, true);
        window.removeEventListener("pointercancel", onWinCancel, true);
        window.removeEventListener("blur", onWinBlur);
      };
    },
    onPointerMove: () => {},
    onPointerUp: () => {},
    onPointerCancel: () => {},
  });


  const visibleRows = () => Array.from(listRef.current?.querySelectorAll<HTMLElement>(ROW_SELECTOR) ?? [])
    .filter((el) => el.getClientRects().length > 0 && !el.closest("[inert]"));

  const onListKeyDown = (event: React.KeyboardEvent<HTMLDivElement>) => {
    const target = event.target as HTMLElement;
    if (!target.matches(ROW_SELECTOR) || event.altKey || event.metaKey || event.ctrlKey) return;
    if (event.key !== "ArrowDown" && event.key !== "ArrowUp" && event.key !== "Home" && event.key !== "End") return;
    const rows = visibleRows();
    const index = rows.indexOf(target);
    if (index < 0) return;
    if (event.key === "ArrowDown") {
      event.preventDefault();
      rows[Math.min(rows.length - 1, index + 1)]?.focus();
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      if (index === 0) searchRef.current?.focus();
      else rows[index - 1]?.focus();
    } else if (event.key === "Home") {
      event.preventDefault();
      rows[0]?.focus();
    } else if (event.key === "End") {
      event.preventDefault();
      rows[rows.length - 1]?.focus();
    }
  };

  const refocusItem = (itemId: string) => {
    window.requestAnimationFrame(() => {
      const wrapper = listRef.current?.querySelector(`[data-sidebar-item="${CSS.escape(itemId)}"]`);
      rowFocusTarget(wrapper ?? null)?.focus({ preventScroll: false });
    });
  };

  const isMenuKey = (event: React.KeyboardEvent) => event.key === "ContextMenu" || (event.shiftKey && event.key === "F10");

  const onRowKeyDown = (event: React.KeyboardEvent<HTMLElement>, item: NavItem, section: NavSection, sectionKey: string) => {
    if (isMenuKey(event)) {
      event.preventDefault();
      const wrapper = event.currentTarget.closest("[data-sidebar-item]");
      const more = wrapper?.querySelector<HTMLElement>("[data-cx-row-more]");
      if (more) {
        if (selectedIds.size > 1 && selectedIds.has(item.id)) openMenuFromButton("bulk", { kind: "bulk", ids: [...selectedIds] }, more, event.currentTarget);
        else openMenuFromButton(`item:${sectionKey}:${item.id}`, { kind: "item", item, section }, more, event.currentTarget);
      }
      return;
    }
    if (event.altKey && (event.key === "ArrowUp" || event.key === "ArrowDown")) {
      const move = event.key === "ArrowUp" ? item.onMoveUp : item.onMoveDown;
      if (!move) return;
      event.preventDefault();
      move();
      setLiveMessage(`对话 ${item.label} 已${event.key === "ArrowUp" ? "上移" : "下移"}`);
      refocusItem(item.id);
    }
  };

  const itemsById = useMemo(() => {
    const map = new Map<string, NavItem>();
    for (const section of [...sections, ...activitySections]) for (const item of section.items) map.set(item.id, item);
    return map;
  }, [sections, activitySections]);

  const sectionsByKey = useMemo(() => {
    const map = new Map<string, NavSection>();
    for (const section of activityView ? activitySections : sections) map.set(sectionKeyOf(section), section);
    return map;
  }, [activityView, activitySections, sections]);

  const itemDrag = useStableDragHandlers(dragHandlers((element) => {
    const row = element.closest<HTMLElement>("[data-sidebar-item]");
    const sourceId = row?.dataset.sidebarItem;
    const sectionKey = row?.dataset.sidebarSection;
    const reorder = sectionKey ? sectionsByKey.get(sectionKey)?.onReorderItems : undefined;
    if (!row || !sourceId || !sectionKey || (!reorder && !paneWorkspaceRef.current)) return null;
    const anyAccepts = Boolean(reorder) && [...sectionsByKey.values()].some((section) => section.onAcceptItem);
    return {
      kind: "item",
      sourceId,
      sectionKey,
      label: itemsById.get(sourceId)?.label || "",
      startIndex: Number(row.dataset.sidebarIndex || "0"),
      reorder,
      crossDrop: anyAccepts
        ? (targetSectionKey, targetItemId) => sectionsByKey.get(targetSectionKey)?.onAcceptItem?.(sourceId, targetItemId)
        : undefined,
    };
  }));

  const folderDrag = useStableDragHandlers(dragHandlers((element) => {
    const header = element.closest<HTMLElement>("[data-cx-folder-header]");
    const sectionKey = header?.dataset.sidebarSection;
    const section = sectionKey ? sectionsByKey.get(sectionKey) : undefined;
    if (!sectionKey || !section?.onReorderSection) return null;
    return {
      kind: "section",
      sourceId: sectionKey,
      sectionKey,
      label: section.title,
      startIndex: 0,
      reorder: section.onReorderSection,
    };
  }));


  const visibleThreadIds = useCallback((): string[] => {
    const ids: string[] = [];
    const seen = new Set<string>();
    for (const row of Array.from(listRef.current?.querySelectorAll<HTMLElement>("[data-sidebar-item]") ?? [])) {
      const id = row.dataset.sidebarItem;
      if (!id || seen.has(id) || !row.getClientRects().length || row.closest("[inert]")) continue;
      if (row.closest("[aria-hidden='true']")) continue;
      seen.add(id);
      ids.push(id);
    }
    return ids;
  }, []);

  const clearSelection = useCallback(() => {
    selectionAnchorRef.current = null;
    setSelectedIds((current) => (current.size ? new Set() : current));
  }, []);

  useEffect(() => {
    setSelectedIds((current) => {
      if (!current.size) return current;
      const next = new Set([...current].filter((id) => itemsById.has(id)));
      return next.size === current.size ? current : next;
    });
  }, [itemsById]);

  const onRowSelect = useStableHandler((id: string, event: React.MouseEvent<HTMLElement>) => {
    if (event.altKey && !event.metaKey && !event.ctrlKey && !event.shiftKey && onOpenInSplit) {
      clearSelection();
      onOpenInSplit(id);
      return;
    }
    const toggle = event.metaKey || event.ctrlKey;
    if (toggle || event.shiftKey) {
      setHoverCard(null);
      setSelectedIds((current) => {
        const next = new Set(current);
        if (event.shiftKey) {
          const order = visibleThreadIds();
          const anchor = selectionAnchorRef.current ?? (activeId && order.includes(activeId) ? activeId : id);
          const from = order.indexOf(anchor);
          const to = order.indexOf(id);
          if (from >= 0 && to >= 0) {
            if (!toggle) next.clear();
            for (const rangeId of order.slice(Math.min(from, to), Math.max(from, to) + 1)) next.add(rangeId);
          } else {
            next.add(id);
          }
        } else {
          if (!next.size && activeId && activeId !== id && itemsById.has(activeId)) next.add(activeId);
          if (next.has(id)) next.delete(id);
          else next.add(id);
          selectionAnchorRef.current = id;
        }
        setLiveMessage(`已选择 ${next.size} 个对话`);
        return next;
      });
      return;
    }
    clearSelection();
    onSelect(id);
  });

  useEffect(() => {
    if (!selectedIds.size) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key !== "Escape" || event.defaultPrevented || event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return;
      if (document.querySelector("[data-cx-layer]")) return;
      event.preventDefault();
      clearSelection();
      setLiveMessage("已取消选择");
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [clearSelection, selectedIds.size]);


  const onRowHover = useCallback((item: NavItem, element: HTMLElement | null) => {
    if (paneWorkspaceRef.current) {
      if (element && !pointerDragRef.current?.active) setHoveredSidebarThread(paneWorkspaceRef.current, item.id);
      else if (!element) setHoveredSidebarThread(paneWorkspaceRef.current, null, item.id);
    }
    window.clearTimeout(hoverTimerRef.current);
    if (!element) {
      if (!hoverCardRef.current) return;
      hoverTimerRef.current = window.setTimeout(() => {
        setHoverCard(null);
      }, 100);
      return;
    }
    if (hoverCardRef.current) {
      if (pointerDragRef.current?.active || !element.isConnected) return;
      setHoverCard({ item, element });
      return;
    }
    hoverTimerRef.current = window.setTimeout(() => {
      if (pointerDragRef.current?.active || !element.isConnected) return;
      setHoverCard({ item, element });
    }, HOVER_CARD_DELAY_MS);
  }, []);

  useEffect(() => () => {
    window.clearTimeout(hoverTimerRef.current);
    if (paneWorkspaceRef.current) setHoveredSidebarThread(paneWorkspaceRef.current, null);
  }, []);
  const hoverSuppressed = Boolean(menu) || Boolean(renamingId) || Boolean(jumpHints) || Boolean(draggedItem) || Boolean(draggedSection) || Boolean(snoozeDialog);
  useEffect(() => {
    if (hoverSuppressed) {
      window.clearTimeout(hoverTimerRef.current);
      setHoverCard(null);
    }
  }, [hoverSuppressed]);
  const hoverItem = hoverCard ? itemsById.get(hoverCard.item.id) ?? hoverCard.item : null;


  useEffect(() => {
    const mac = isMacPlatform();
    let timer: number | undefined;
    const clearHints = () => {
      window.clearTimeout(timer);
      timer = undefined;
      setJumpHints((current) => (current ? null : current));
    };
    const modifierHeld = (event: KeyboardEvent) => (mac ? event.metaKey && !event.ctrlKey : event.ctrlKey && !event.metaKey);
    const onKeyDown = (event: KeyboardEvent) => {
      const isModifierKey = event.key === (mac ? "Meta" : "Control");
      if (isModifierKey && !event.shiftKey && !event.altKey && !event.repeat) {
        window.clearTimeout(timer);
        timer = window.setTimeout(() => {
          const ids = visibleThreadIds().slice(0, 9);
          if (ids.length) setJumpHints(new Map(ids.map((id, index) => [id, index + 1])));
        }, JUMP_HINT_DELAY_MS);
        return;
      }
      if (!isModifierKey) clearHints();
      if (event.defaultPrevented || event.isComposing || !modifierHeld(event) || event.altKey) return;
      const digit = /^Digit([1-9])$/.exec(event.code);
      if (digit && !event.shiftKey) {
        const ids = visibleThreadIds();
        const target = ids[Number(digit[1]) - 1];
        if (!target) return;
        event.preventDefault();
        clearSelection();
        onSelect(target);
        return;
      }
      if (event.shiftKey && (event.code === "BracketLeft" || event.code === "BracketRight")) {
        const ids = visibleThreadIds();
        if (!ids.length) return;
        event.preventDefault();
        const current = activeId ? ids.indexOf(activeId) : -1;
        const step = event.code === "BracketLeft" ? -1 : 1;
        const next = current < 0 ? (step > 0 ? 0 : ids.length - 1) : (current + step + ids.length) % ids.length;
        clearSelection();
        onSelect(ids[next]);
      }
    };
    const onKeyUp = (event: KeyboardEvent) => {
      if (event.key === (mac ? "Meta" : "Control") || !modifierHeld(event)) clearHints();
    };
    window.addEventListener("keydown", onKeyDown);
    window.addEventListener("keyup", onKeyUp);
    window.addEventListener("blur", clearHints);
    return () => {
      window.removeEventListener("keydown", onKeyDown);
      window.removeEventListener("keyup", onKeyUp);
      window.removeEventListener("blur", clearHints);
      window.clearTimeout(timer);
    };
  }, [activeId, clearSelection, onSelect, visibleThreadIds]);


  const subjectOf = useCallback((ids: string[]) => (
    ids.length === 1 ? `「${displayThreadTitle(itemsById.get(ids[0])?.label || "") || "未命名对话"}」` : `${ids.length} 个对话`
  ), [itemsById]);

  const renderSnoozeItems = (ids: string[], apply: (until: number) => void) => (
    <>
      {snoozePresets().map((preset) => (
        <MenuItem key={preset.id} hint={formatWakeTime(preset.until)} onSelect={() => apply(preset.until)}>
          {preset.label}
        </MenuItem>
      ))}
      <MenuSeparator />
      <MenuItem icon="pencilLine" onSelect={() => setSnoozeDialog({ ids, subject: subjectOf(ids), apply })}>自定义时间…</MenuItem>
    </>
  );

  const copyText = (value: string, label: string) => {
    void copyToClipboard(value).then((ok) => {
      setLiveMessage(ok ? `已复制${label}` : "复制失败");
      toast({ title: ok ? `已复制${label}` : "复制失败，请手动复制", tone: ok ? "success" : "danger" });
    });
  };

  const renderMenu = (open: OpenMenu, close: () => void) => {
    const run = (fn?: () => void) => () => {
      close();
      fn?.();
    };
    const { target } = open;
    switch (target.kind) {
      case "item": {
        const { item, section } = target;
        const manual = (section.kind === "pinned" ? section.sortMode : sortMode) === "manual";
        const href = item.href;
        const current = item.id === activeId;
        const filteringThis = Boolean(item.projectId && projectFilter?.value === item.projectId);
        const shownLabel = displayThreadTitle(item.label);
        return (
          <>
            {onOpenInSplit ? (
              <>
                <MenuItem
                  icon="columns"
                  hint="⌥点击"
                  disabled={!canOpenInSplit && !paneMap?.some((cell) => cell.threadId === item.id)}
                  onSelect={run(() => onOpenInSplit(item.id))}
                >
                  在分屏中打开
                </MenuItem>
                <MenuSeparator />
              </>
            ) : null}
            {item.onRenameCommit ? (
              <MenuItem icon="pencil" hint="双击" onSelect={run(() => setRenamingId(item.id))}>重命名</MenuItem>
            ) : item.onRename ? <MenuItem icon="pencil" onSelect={run(item.onRename)}>重命名</MenuItem> : null}
            {item.onPin ? (
              <MenuItem
                icon={item.pinned ? "pinOff" : "pin"}
                shortcut={current ? "mod+shift+p" : undefined}
                onSelect={run(() => {
                  setLiveMessage(item.pinned ? `已取消置顶 ${shownLabel}` : `已置顶 ${shownLabel}`);
                  item.onPin?.();
                })}
              >
                {item.pinned ? "取消置顶" : "置顶"}
              </MenuItem>
            ) : null}
            {item.onShare ? <MenuItem icon="share" onSelect={run(item.onShare)}>分享</MenuItem> : null}
            {item.onMoveToProject && item.moveProjects?.length ? (
              item.moveBlockedReason ? (
                <MenuItem icon="folder" disabled description={item.moveBlockedReason}>移动到项目…</MenuItem>
              ) : (
                <MenuSub icon="folder" label="移动到项目…">
                  {item.moveProjects.map((project) => (
                    <MenuItem
                      key={project.id}
                      icon="folder"
                      description={project.path}
                      onSelect={run(() => {
                        item.onMoveToProject?.(project.id);
                        setLiveMessage(`正在把 ${shownLabel} 移动到「${project.name}」`);
                      })}
                    >
                      {project.name}
                    </MenuItem>
                  ))}
                </MenuSub>
              )
            ) : null}
            {item.onArchive || item.onUnarchive ? <MenuSeparator /> : null}
            {item.archived && item.onUnarchive ? (
              <MenuItem icon="undo" onSelect={run(item.onUnarchive)}>取消归档</MenuItem>
            ) : item.onArchive ? (
              <MenuItem icon="archive" shortcut={current ? "mod+shift+s" : undefined} onSelect={run(item.onArchive)}>归档</MenuItem>
            ) : null}
            {item.onDelete ? <MenuItem icon="trash" danger agentConfirm onSelect={run(item.onDelete)}>删除</MenuItem> : null}
            <MenuSeparator />
            <MenuSub icon="more" label="更多">
                  {item.onNewInProject ? (
                    <MenuItem icon="edit" onSelect={run(item.onNewInProject)}>在「{item.projectName}」中新建对话</MenuItem>
                  ) : null}
                  {item.onSnooze ? (
                    <>
                      {item.snoozedUntil ? <MenuItem icon="bell" onSelect={run(() => item.onSnooze?.(null))}>立即唤醒</MenuItem> : null}
                      <MenuSub icon="clock" label={item.snoozedUntil ? "更改提醒时间" : "稍后提醒"}>
                        {renderSnoozeItems([item.id], (until) => item.onSnooze?.(until))}
                      </MenuSub>
                    </>
                  ) : null}
                  {item.onFork ? <MenuItem icon="gitFork" onSelect={run(item.onFork)}>分叉对话</MenuItem> : null}
                  {item.onFilterProject ? (
                    <MenuItem icon="filter" onSelect={run(item.onFilterProject)}>
                      {filteringThis ? "显示全部项目" : `只看「${item.projectName}」`}
                    </MenuItem>
                  ) : null}
                  <MenuSub icon="copy" label="复制">
                    {href ? <MenuItem icon="link" onSelect={() => copyText(absoluteHref(href), "对话链接")}>对话链接</MenuItem> : null}
                    <MenuItem icon="hash" onSelect={() => copyText(item.id, "对话 ID")}>对话 ID</MenuItem>
                    <MenuItem icon="quote" onSelect={() => copyText(shownLabel, "对话标题")}>对话标题</MenuItem>
                    {item.projectPath ? <MenuItem icon="folder" onSelect={() => copyText(item.projectPath || "", "项目路径")}>项目路径</MenuItem> : null}
                  </MenuSub>
                  {href ? (
                    <MenuItem icon="externalLink" onSelect={run(() => { window.open(href, "_blank", "noopener"); })}>
                      在新标签页打开
                    </MenuItem>
                  ) : null}
                  {manual && (item.onMoveUp || item.onMoveDown) ? (
                    <>
                      <MenuSeparator />
                      <MenuItem icon="arrowUp" shortcut="alt+up" disabled={!item.onMoveUp} onSelect={run(() => { item.onMoveUp?.(); setLiveMessage(`对话 ${shownLabel} 已上移`); })}>上移</MenuItem>
                      <MenuItem icon="arrowDown" shortcut="alt+down" disabled={!item.onMoveDown} onSelect={run(() => { item.onMoveDown?.(); setLiveMessage(`对话 ${shownLabel} 已下移`); })}>下移</MenuItem>
                    </>
                  ) : null}
            </MenuSub>
          </>
        );
      }
      case "bulk": {
        const { ids } = target;
        const allPinned = ids.every((id) => itemsById.get(id)?.pinned);
        const done = (message: string) => { clearSelection(); setLiveMessage(message); };
        return (
          <>
            <MenuLabel>已选择 {ids.length} 个对话</MenuLabel>
            {bulkActions ? (
              <>
                <MenuItem icon={allPinned ? "pinOff" : "pin"} onSelect={run(() => { bulkActions.pin(ids); done(allPinned ? "已取消置顶" : "已置顶"); })}>
                  {allPinned ? "取消置顶" : "全部置顶"}
                </MenuItem>
                <MenuSub icon="clock" label="稍后提醒">
                  {renderSnoozeItems(ids, (until) => { bulkActions.snooze(ids, until); done("已设置稍后提醒"); })}
                </MenuSub>
              </>
            ) : null}
            <MenuItem icon="copy" onSelect={run(() => copyText(ids.join("\n"), "对话 ID"))}>复制对话 ID</MenuItem>
            <MenuItem icon="x" shortcut="esc" onSelect={run(() => done("已取消选择"))}>取消选择</MenuItem>
            {bulkActions?.archive ? (
              <>
                <MenuSeparator />
                <MenuItem icon="archive" danger onSelect={run(() => { bulkActions.archive?.(ids); done("正在归档所选对话"); })}>
                  归档 {ids.length} 个对话
                </MenuItem>
              </>
            ) : null}
          </>
        );
      }
      case "folder": {
        const { section, sectionKey } = target;
        const collapsedNow = collapsedIds.has(sectionKey);
        return (
          <>
            {section.onNewChat ? <MenuItem icon="edit" onSelect={run(section.onNewChat)}>{labels?.newThreadInProject ?? "在此项目中新建对话"}</MenuItem> : null}
            <MenuItem icon={collapsedNow ? "unfoldVertical" : "foldVertical"} onSelect={run(() => setSectionCollapsed(sectionKey, !collapsedNow))}>
              {collapsedNow ? "展开项目" : "收起项目"}
            </MenuItem>
            {section.onMoveUp || section.onMoveDown ? (
              <>
                <MenuSeparator />
                <MenuItem icon="arrowUp" disabled={!section.onMoveUp} onSelect={run(() => { section.onMoveUp?.(); setLiveMessage(`项目 ${section.title} 已上移`); })}>上移项目</MenuItem>
                <MenuItem icon="arrowDown" disabled={!section.onMoveDown} onSelect={run(() => { section.onMoveDown?.(); setLiveMessage(`项目 ${section.title} 已下移`); })}>下移项目</MenuItem>
              </>
            ) : null}
            {section.onArchiveAll && section.items.length ? (
              <>
                <MenuSeparator />
                <MenuItem icon="archive" danger onSelect={run(section.onArchiveAll)} description={`共 ${section.items.length} 个对话`}>
                  归档项目内全部对话
                </MenuItem>
              </>
            ) : null}
            {section.onDelete ? (
              <>
                <MenuSeparator />
                <MenuItem
                  icon="trash"
                  danger
                  disabled={Boolean(section.liveThreadCount)}
                  onSelect={run(section.onDelete)}
                  description={section.liveThreadCount
                    ? (storageNamespace === "src"
                      ? `还有 ${section.liveThreadCount} 项进行中研究，请先在工作台归档`
                      : `还有 ${section.liveThreadCount} 个未归档对话，请先归档`)
                    : (storageNamespace === "src"
                      ? "仅删除无未销毁研究任务的空项目"
                      : "已归档对话一并删除，本地目录保留")}
                >
                  {labels?.deleteProject ?? "删除项目文件夹"}
                </MenuItem>
              </>
            ) : null}
          </>
        );
      }
      case "pinned": {
        const { section } = target;
        return (
          <>
            <MenuLabel>置顶排序方式</MenuLabel>
            {(["priority", "updated", "manual"] as const).map((mode) => (
              <MenuItem key={mode} checked={section.sortMode === mode} description={SORT_DESCRIPTION[mode]} onSelect={run(() => section.onSortChange?.(mode))}>
                {SORT_LABEL[mode]}
              </MenuItem>
            ))}
          </>
        );
      }
      default: {
        const exhaustive: never = target;
        return exhaustive;
      }
    }
  };


  const visibleSections = activityView ? activitySections : sections;
  const pinnedSections = activityView ? [] : visibleSections.filter((section) => section.kind === "pinned");
  const folderSections = activityView ? [] : visibleSections.filter((section) => section.kind === "folder");
  const isFooterSection = (section: NavSection) => section.kind === "snoozed" || section.kind === "archived";
  const footerSections = activityView ? [] : visibleSections.filter(isFooterSection);
  const otherSections = activityView
    ? visibleSections
    : visibleSections.filter((section) => section.kind !== "pinned" && section.kind !== "folder" && !isFooterSection(section));

  const onRowStartRename = useStableHandler((target: NavItem) => setRenamingId(target.id));
  const onRowRenameDone = useStableHandler(() => {
    const id = renamingId;
    setRenamingId(null);
    if (id) refocusItem(id);
  });
  const onRowOpenMenu = useStableHandler((target: NavItem, anchor: HTMLElement, sectionKey: string) => {
    const section = sectionsByKey.get(sectionKey);
    if (!section) return;
    openMenuFromButton(
      `item:${sectionKey}:${target.id}`,
      { kind: "item", item: target, section },
      anchor,
      rowFocusTarget(anchor.closest("[data-sidebar-item]")),
    );
  });
  const onRowContextMenu = useStableHandler((event: React.MouseEvent<HTMLElement>, target: NavItem, sectionKey: string) => {
    if (selectedIds.size > 1 && selectedIds.has(target.id)) {
      openMenuAtPoint(event, "bulk", { kind: "bulk", ids: [...selectedIds] }, rowFocusTarget(event.currentTarget));
      return;
    }
    const section = sectionsByKey.get(sectionKey);
    if (!section) return;
    openMenuAtPoint(
      event,
      `item:${sectionKey}:${target.id}`,
      { kind: "item", item: target, section },
      rowFocusTarget(event.currentTarget),
    );
  });
  const onRowKeyDownStable = useStableHandler((event: React.KeyboardEvent<HTMLElement>, target: NavItem, sectionKey: string) => {
    const section = sectionsByKey.get(sectionKey);
    if (section) onRowKeyDown(event, target, section, sectionKey);
  });

  const folderElementsRef = useRef(new Map<string, { deps: readonly unknown[]; element: React.ReactElement }>());
  const sectionExpandSnapshotRef = useRef(new Map<string, { collapsed: boolean; previewExpanded: boolean; pageLimit: number | null }>());
  const prevProjectsCollapsedRef = useRef(false);

  const renderRows = (section: NavSection, sectionKey: string, items: NavItem[], indent: boolean, suppressEnter = false) => {
    const isActivity = section.kind === "activity";
    const reorderable = Boolean(section.onReorderItems) && !isActivity;
    const draggable = reorderable || Boolean(paneWorkspace);
    const hasPreview = section.kind === "folder" && section.previewLimit !== undefined;
    const rows = items.map((item, index) => (
      <ThreadRow
        key={item.id}
        item={item}
        sectionKey={sectionKey}
        index={index}
        active={item.id === activeId}
        paneShown={Boolean(paneMap?.some((cell) => cell.threadId === item.id && !cell.active))}
        paneMap={paneMap}
        variant={isActivity ? "activity" : "default"}
        indent={indent}
        clockLabel={rowClockLabel(item, nowMs)}
        menuOpen={menu?.key === `item:${sectionKey}:${item.id}`}
        selected={selectedIds.has(item.id)}
        jumpHint={jumpHints?.get(item.id)}
        renaming={renamingId === item.id}
        dragging={draggedItem?.itemId === item.id && draggedItem.sectionKey === sectionKey}
        dragOver={dragOverItem?.itemId === item.id && dragOverItem.sectionKey === sectionKey && draggedItem?.sectionKey === sectionKey && draggedItem.itemId !== item.id}
        reduced={reduced}
        suppressEnter={suppressEnter || hasPreview}
        didDragRef={didDragRef}
        drag={draggable ? itemDrag : undefined}
        onSelect={onRowSelect}
        onStartRename={onRowStartRename}
        onRenameDone={onRowRenameDone}
        onHover={onRowHover}
        onOpenMenu={onRowOpenMenu}
        onContextMenu={onRowContextMenu}
        onKeyDown={onRowKeyDownStable}
      />
    ));
    return hasPreview ? rows : <AnimatePresence initial={false}>{rows}</AnimatePresence>;
  };

  const previewItems = (section: NavSection, sectionKey: string) => {
    const limit = section.kind === "folder" && typeof section.previewLimit === "number" && section.previewLimit > 0
      ? Math.floor(section.previewLimit)
      : null;
    if (limit === null || section.items.length <= limit) {
      return { items: section.items, overflow: 0, expanded: false, limit };
    }
    const expanded = expandedPreviewIds.has(sectionKey);
    if (expanded) return { items: section.items, overflow: section.items.length - limit, expanded, limit };
    let items = section.items.slice(0, limit);
    if (activeId && !items.some((item) => item.id === activeId)) {
      const activeItem = section.items.find((item) => item.id === activeId);
      if (activeItem) items = [...items.slice(0, limit - 1), activeItem];
    }
    return { items, overflow: section.items.length - items.length, expanded, limit };
  };

  const onFolderOpenMenu = useStableHandler((anchor: HTMLElement, sectionKey: string) => {
    const section = sectionsByKey.get(sectionKey);
    if (!section) return;
    openMenuFromButton(
      `folder:${sectionKey}`,
      { kind: "folder", section, sectionKey },
      anchor,
      anchor.closest("[data-cx-folder-header]")?.querySelector<HTMLElement>(ROW_SELECTOR) ?? null,
    );
  });
  const onFolderContextMenu = useStableHandler((event: React.MouseEvent<HTMLElement>, sectionKey: string) => {
    const section = sectionsByKey.get(sectionKey);
    if (!section) return;
    openMenuAtPoint(
      event,
      `folder:${sectionKey}`,
      { kind: "folder", section, sectionKey },
      event.currentTarget.querySelector<HTMLElement>(ROW_SELECTOR),
    );
  });
  const onFolderKeyDown = useStableHandler((event: React.KeyboardEvent<HTMLElement>, sectionKey: string, collapsed: boolean) => {
    if (isMenuKey(event)) {
      event.preventDefault();
      const section = sectionsByKey.get(sectionKey);
      const more = event.currentTarget.parentElement?.querySelector<HTMLElement>("[data-cx-row-more]");
      if (section && more) openMenuFromButton(`folder:${sectionKey}`, { kind: "folder", section, sectionKey }, more, event.currentTarget);
    } else if (event.key === "ArrowRight" && collapsed) {
      event.preventDefault();
      toggleSection(sectionKey);
    } else if (event.key === "ArrowLeft" && !collapsed) {
      event.preventDefault();
      toggleSection(sectionKey);
    }
  });

  const renderFolder = (section: NavSection) => {
    const sectionKey = sectionKeyOf(section);
    const collapsed = collapsedIds.has(sectionKey);
    const bodyId = `sidebar-section-${sectionKey}`;
    const preview = previewItems(section, sectionKey);
    const prevSnapshot = sectionExpandSnapshotRef.current.get(sectionKey);
    const justProjectsExpanded = prevProjectsCollapsedRef.current && !projectsCollapsed;
    const justExpanded = Boolean(
      justProjectsExpanded
      || (prevSnapshot && ((prevSnapshot.collapsed && !collapsed) || (!prevSnapshot.previewExpanded && preview.expanded))),
    );
    const suppressEnter = justExpanded;
    const menuKey = `folder:${sectionKey}`;
    const folderMenuKey = menu && (
      menu.key === menuKey
      || menu.key.startsWith(`item:${sectionKey}:`)
    ) ? menu.key : null;
    const projectIcon = labels?.projectIcon ?? "folder";
    const projectOpenIcon = labels?.projectOpenIcon ?? "folderOpen";
    const newThreadInProjectLabel = labels?.newThreadInProject ?? "在此项目中新建对话";
    const deps: readonly unknown[] = [
      section, collapsed, folderMenuKey, reduced, desktop, selectedIds, jumpHints, renamingId,
      draggedItem, dragOverItem, draggedSection === sectionKey, dragOverSection === sectionKey,
      preview.overflow, preview.expanded, preview.limit, suppressEnter,
      projectIcon, projectOpenIcon, newThreadInProjectLabel,
      paneMap, Boolean(onOpenInSplit), Boolean(paneWorkspace),
      preview.items.some((item) => item.id === activeId) ? activeId : null,
      ...preview.items,
      ...preview.items.map((item) => rowClockLabel(item, nowMs)),
    ];
    const cachedFolder = folderElementsRef.current.get(sectionKey);
    if (cachedFolder && sameElementDeps(cachedFolder.deps, deps)) return cachedFolder.element;
    const dropping = Boolean(draggedItem && draggedItem.sectionKey !== sectionKey && dragOverItem?.sectionKey === sectionKey);
    const dropBlocked = dropping && Boolean(draggedItem && itemsById.get(draggedItem.itemId)?.moveBlockedReason);
    const element = (
      <div
        key={sectionKey}
        data-sidebar-folder-group=""
        data-sidebar-section={section.onAcceptItem ? sectionKey : undefined}
        data-sidebar-label={section.title}
        data-drop-target={dropping ? (dropBlocked ? "blocked" : "accept") : undefined}
        className={cn(
          "flex flex-col rounded-xl transition-[opacity,background-color,box-shadow] duration-150",
          draggedSection === sectionKey && "opacity-45",
          dropping && !dropBlocked && "bg-cx-hover shadow-[inset_0_0_0_1px_var(--cx-focus)]",
          dropping && dropBlocked && "cursor-not-allowed shadow-[inset_0_0_0_1px_var(--cx-warning)]",
        )}
      >
        <FolderHeader
          section={section}
          sectionKey={sectionKey}
          collapsed={collapsed}
          count={section.items.length}
          menuOpen={menu?.key === menuKey}
          dragOver={dragOverSection === sectionKey && draggedSection !== sectionKey}
          controlsId={bodyId}
          didDragRef={didDragRef}
          drag={section.onReorderSection ? folderDrag : undefined}
          icon={projectIcon}
          openIcon={projectOpenIcon}
          newThreadLabel={newThreadInProjectLabel}
          onToggle={toggleSection}
          onOpenMenu={onFolderOpenMenu}
          onContextMenu={onFolderContextMenu}
          onKeyDown={onFolderKeyDown}
        />
        <Collapse open={!collapsed} stableGeometry={desktop}>
          <div id={bodyId} role="group" aria-label={section.title} className="flex flex-col gap-0.5 pb-1.5">
            {!section.items.length && section.emptyLabel ? (
              <p className="flex h-7 items-center pl-[30px] text-cx-xs text-cx-fg-4">{section.emptyLabel}</p>
            ) : null}
            {renderRows(section, sectionKey, preview.items, true, suppressEnter)}
            {preview.overflow > 0 || preview.expanded ? (
              <button
                type="button"
                data-cx-nav-row=""
                aria-expanded={preview.expanded}
                onClick={() => {
                  const nextExpanded = !preview.expanded;
                  setExpandedPreviewIds((current) => {
                    const next = new Set(current);
                    if (nextExpanded) next.add(sectionKey);
                    else next.delete(sectionKey);
                    return next;
                  });
                  setLiveMessage(nextExpanded
                    ? `${section.title} 已展开全部 ${section.items.length} 个对话`
                    : `${section.title} 已收起，只显示 ${preview.limit} 个对话`);
                }}
                className="cx-press flex h-8 items-center gap-1 rounded-xl pl-[30px] text-left text-cx-sm text-cx-fg-3 outline-none hover:bg-cx-hover hover:text-cx-fg focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--cx-focus)]"
              >
                {preview.expanded ? "收起" : `展开其余 ${preview.overflow} 个`}
              </button>
            ) : null}
          </div>
        </Collapse>
      </div>
    );
    folderElementsRef.current.set(sectionKey, { deps, element });
    return element;
  };

  const activityMenu = (
    <Menu
      placement="bottom-end"
      ariaLabel="活动视图选项"
      trigger={<IconButton icon="more" label="活动视图选项" size="sm" className="rounded-md" />}
    >
      {activityOptions ? (
        <>
          <MenuLabel>显示</MenuLabel>
          {([
            ["showPriority", "优先事项部分", "查看后仍保留，清除已读对话时移除"],
            ["showRunning", "进行中", "将正在执行的对话加入优先级"],
            ["showPinned", "置顶", "将置顶对话单独分组显示"],
          ] as const).map(([key, label, description]) => (
            <MenuItem
              key={key}
              checked={activityOptions[key]}
              keepOpen
              description={description}
              onSelect={() => activityOptions.onShowChange(key, !activityOptions[key])}
            >
              {label}
            </MenuItem>
          ))}
          <MenuSeparator />
          <MenuItem
            icon="checkCheck"
            shortcut="shift+esc"
            disabled={!markAllRead}
            onSelect={() => markAllRead?.()}
          >
            全部标为已读
          </MenuItem>
          <MenuItem
            icon="x"
            disabled={!activityOptions.readCount}
            onSelect={activityOptions.onClearRead}
          >
            清除已读对话
          </MenuItem>
          <MenuItem icon="refresh" onSelect={activityOptions.onRestoreDefaults}>恢复默认</MenuItem>
          <MenuSeparator />
        </>
      ) : null}
      {onToggleActivityView ? (
        <MenuItem shortcut="alt+mod+u" onSelect={onToggleActivityView}>关闭活动视图</MenuItem>
      ) : null}
    </Menu>
  );

  const renderPlainSection = (section: NavSection) => {
    const sectionKey = sectionKeyOf(section);
    const isPinned = section.kind === "pinned";
    const isActivity = section.kind === "activity";
    if (!section.items.length && !(isActivity && section.emptyLabel)) return null;
    const toggleKey = section.defaultCollapsed ? `${sectionKey}:open` : sectionKey;
    const collapsed = section.defaultCollapsed ? !collapsedIds.has(toggleKey) : collapsedIds.has(toggleKey);
    const bodyId = `sidebar-section-${sectionKey}`;
    const menuKey = `pinned:${sectionKey}`;
    const pageLimit = section.pageSize ? pageLimits[sectionKey] ?? section.pageSize : null;
    const shownItems = pageLimit !== null ? section.items.slice(0, pageLimit) : section.items;
    const hiddenCount = section.items.length - shownItems.length;
    const receded = section.kind === "archived" || section.kind === "snoozed";
    const prevSnapshot = sectionExpandSnapshotRef.current.get(sectionKey);
    const justExpanded = Boolean(
      prevSnapshot
      && ((prevSnapshot.collapsed && !collapsed)
        || (prevSnapshot.pageLimit !== null && pageLimit !== null && pageLimit > prevSnapshot.pageLimit)),
    );
    const suppressEnter = justExpanded;
    return (
      <section key={sectionKey} className={cn("mt-3 flex flex-col first:mt-0", receded && "mt-0.5")} aria-label={section.title}>
        <SectionLabel
          title={(
            <span className="flex items-center gap-1.5">
              {section.kind === "archived" ? <Icon name="archive" size={12} /> : section.kind === "snoozed" ? <Icon name="clock" size={12} /> : null}
              {section.title}
            </span>
          )}
          collapsed={collapsed}
          controlsId={bodyId}
          onToggle={() => toggleSection(toggleKey)}
          actions={section.id === "activity-priority" ? activityMenu : isPinned && section.onSortChange ? (
            <button
              type="button"
              aria-label="置顶排序方式"
              aria-haspopup="menu"
              aria-expanded={menu?.key === menuKey}
              onClick={(event) => openMenuFromButton(menuKey, { kind: "pinned", section }, event.currentTarget, event.currentTarget)}
              className="cx-press grid size-6 place-items-center rounded-lg text-cx-fg-4 hover:bg-cx-hover hover:text-cx-fg"
            >
              <Icon name="more" size={16} />
            </button>
          ) : undefined}
        />
        <Collapse open={!collapsed} stableGeometry={desktop}>
          <div id={bodyId} role="group" aria-label={section.title} className="flex flex-col gap-0.5">
            {!section.items.length && section.emptyLabel ? (
              <p className="px-2.5 py-1.5 text-cx-xs text-cx-fg-4">{section.emptyLabel}</p>
            ) : null}
            {renderRows(section, sectionKey, shownItems, false, suppressEnter)}
            {hiddenCount > 0 ? (
              <button
                type="button"
                data-cx-nav-row=""
                onClick={() => setPageLimits((current) => ({ ...current, [sectionKey]: shownItems.length + (section.pageStep || 25) }))}
                className="cx-press flex h-8 items-center gap-1 rounded-xl pl-2.5 text-left text-cx-sm text-cx-fg-3 outline-none hover:bg-cx-hover hover:text-cx-fg focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--cx-focus)]"
              >
                再显示 {Math.min(hiddenCount, section.pageStep || 25)} 个
                <span className="text-cx-fg-4">（共 {section.items.length} 个）</span>
              </button>
            ) : null}
          </div>
        </Collapse>
      </section>
    );
  };

  const visibleFolders = folderSections.filter((section) => !section.empty);
  const emptyFolders = folderSections.filter((section) => section.empty);
  const showProjects = !activityView && groupMode === "project" && (folderSections.length > 0 || Boolean(onCreateFolder));
  const totalItems = visibleSections.reduce((total, section) => total + section.items.length, 0);
  const showSkeleton = loading && totalItems === 0 && !activityView;
  const showEmpty = !loading && totalItems === 0 && !activityView;

  useEffect(() => {
    const next = new Map<string, { collapsed: boolean; previewExpanded: boolean; pageLimit: number | null }>();
    for (const section of visibleSections) {
      const sectionKey = sectionKeyOf(section);
      const toggleKey = section.kind !== "folder" && section.defaultCollapsed ? `${sectionKey}:open` : sectionKey;
      const collapsed = section.kind !== "folder" && section.defaultCollapsed ? !collapsedIds.has(toggleKey) : collapsedIds.has(toggleKey);
      const previewExpanded = expandedPreviewIds.has(sectionKey);
      const pageLimit = section.pageSize ? pageLimits[sectionKey] ?? section.pageSize : null;
      next.set(sectionKey, { collapsed, previewExpanded, pageLimit });
    }
    sectionExpandSnapshotRef.current = next;
    prevProjectsCollapsedRef.current = projectsCollapsed;
  }, [visibleSections, collapsedIds, expandedPreviewIds, pageLimits, projectsCollapsed]);

  const renderedMenu = menu ?? lastMenuRef.current;

  return (
    <nav className={cn("cx-sidebar-nav flex h-full min-h-0 flex-col", className)} aria-label={labels?.title ?? "对话列表"}>
      <p className="sr-only" aria-live="polite" aria-atomic="true">{liveMessage}</p>

      <div className="flex flex-none flex-col gap-2 px-3 pb-3 pt-3">
        <button type="button" onClick={onNewChat} data-cx-new-chat="" data-testid="sidebar-new-chat" className="cx-sb-new group/new">
          <Icon name="edit" size={16} />
          <span className="flex-1 text-left">{labels?.newThread ?? "新对话"}</span>
          <span aria-hidden="true" className="cx-sb-new-kbd text-cx-2xs tracking-wide text-cx-fg-4">{splitShortcut(shortcuts.newChat).join("")}</span>
        </button>
        <div className="flex items-center gap-1">
          {onOpenSearch ? (
            <button
              ref={searchRef}
              type="button"
              data-testid="sidebar-search-entry"
              aria-label={labels?.search ?? "搜索对话"}
              onClick={onOpenSearch}
              className="cx-sb-search-entry"
            >
              <Icon name="search" size={16} className="shrink-0" />
              <span className="min-w-0 flex-1 truncate text-left">{labels?.search ?? "搜索对话"}</span>
              <kbd aria-hidden="true" className="font-cx-sans text-cx-2xs tracking-wide text-cx-fg-4">{splitShortcut(shortcuts.search).join("")}</kbd>
            </button>
          ) : <span className="min-w-0 flex-1" />}
          {onToggleActivityView ? (
            <IconButton
              icon="bell"
              label="活动"
              shortcut="alt+mod+u"
              size="md"
              data-testid="sidebar-activity-toggle"
              aria-label={activityBadge > 0 ? `活动，${activityBadge} 个对话已结束` : "活动"}
              aria-pressed={activityView}
              aria-controls={listId}
              active={activityView}
              badge={activityBadge > 0 ? (activityBadge > 99 ? "99+" : activityBadge) : undefined}
              onClick={onToggleActivityView}
              className="cx-sb-tool"
            />
          ) : null}
          <Menu
            placement="bottom-end"
            ariaLabel="筛选与整理"
            className="w-[260px]"
            trigger={(
              <IconButton
                icon="sliders"
                label={projectFilter?.value ? "筛选与整理（已筛选）" : "筛选与整理"}
                size="md"
                data-testid="sidebar-organize-menu"
                active={Boolean(projectFilter?.value)}
                className="cx-sb-tool"
              />
            )}
          >
            {projectFilter && projectFilter.options.length ? (
              <>
                <MenuLabel>按项目筛选</MenuLabel>
                <MenuItem icon="messages" checked={!projectFilter.value} onSelect={() => projectFilter.onChange(null)}>全部项目</MenuItem>
                {projectFilter.options.map((option) => (
                  <MenuItem
                    key={option.id}
                    icon={labels?.projectIcon ?? "folder"}
                    checked={projectFilter.value === option.id}
                    hint={option.count ? String(option.count) : undefined}
                    description={option.path}
                    onSelect={() => projectFilter.onChange(projectFilter.value === option.id ? null : option.id)}
                  >
                    {option.name}
                  </MenuItem>
                ))}
                <MenuSeparator />
              </>
            ) : null}
            <MenuLabel>分组方式</MenuLabel>
            <MenuItem icon={labels?.projectIcon ?? "folder"} checked={groupMode === "project"} onSelect={() => onGroupChange?.("project")}>{labels?.groupByProject ?? "按项目"}</MenuItem>
            <MenuItem icon="rows" checked={groupMode === "list"} onSelect={() => onGroupChange?.("list")}>单一列表</MenuItem>
            <MenuSeparator />
            <MenuLabel>排序方式</MenuLabel>
            {(["updated", "priority", "manual"] as const).map((mode) => (
              <MenuItem key={mode} checked={sortMode === mode} description={SORT_DESCRIPTION[mode]} onSelect={() => onSortChange?.(mode)}>
                {SORT_LABEL[mode]}
              </MenuItem>
            ))}
            {onCreateFolder ? (
              <>
                <MenuSeparator />
                <MenuItem icon={labels?.createProjectIcon ?? "folderPlus"} onSelect={onCreateFolder}>{labels?.createProject ?? "新建项目文件夹"}</MenuItem>
              </>
            ) : null}
            {onDeleteEmptyFolders ? (
              <>
                <MenuSeparator />
                <MenuItem
                  icon="trash"
                  danger
                  disabled={!emptyFolderCount}
                  onSelect={onDeleteEmptyFolders}
                  description={emptyFolderCount ? `共 ${emptyFolderCount} 个没有未归档对话的项目` : "没有可删除的空项目"}
                >
                  {labels?.deleteEmptyProjects ?? "删除空项目文件夹"}
                </MenuItem>
              </>
            ) : null}
          </Menu>
        </div>
        {projectFilter?.value && !activityView ? (
          <div className="flex h-8 items-center gap-1.5 rounded-xl bg-cx-hover pl-2.5 pr-1 text-cx-xs text-cx-fg-2">
            <Icon name="filter" size={14} className="shrink-0 text-cx-fg-3" />
            <span className="min-w-0 flex-1 truncate">
              仅显示「{projectFilter.options.find((option) => option.id === projectFilter.value)?.name || "项目"}」
            </span>
            <button
              type="button"
              aria-label="清除项目筛选"
              onClick={() => projectFilter.onChange(null)}
              className="cx-press grid size-6 place-items-center rounded-lg text-cx-fg-3 hover:bg-cx-active hover:text-cx-fg"
            >
              <Icon name="x" size={12} />
            </button>
          </div>
        ) : null}
      </div>

      <ScrollArea
        ref={listRef}
        id={listId}
        className="flex-1 overscroll-contain px-3 pb-4"
        onKeyDown={onListKeyDown}
        onPointerDownCapture={() => {
          window.clearTimeout(hoverTimerRef.current);
          setHoverCard(null);
        }}
        onScroll={() => {
          if (hoverCard) setHoverCard(null);
        }}
      >
        {activityView && !activitySections.some((section) => section.id === "activity-priority") ? (
          <div className="flex h-8 items-center justify-between pl-2.5">
            <span className="text-cx-sm font-medium text-cx-fg-2">活动</span>
            {activityMenu}
          </div>
        ) : null}

        {showSkeleton ? <SkeletonRows /> : null}

        {pinnedSections.map(renderPlainSection)}

        {showProjects ? (
          <section className="mt-3 flex flex-col first:mt-0" aria-label={labels?.projectsTitle ?? "项目"}>
            <SectionLabel
              title={labels?.projectsTitle ?? "项目"}
              collapsed={projectsCollapsed}
              controlsId={projectsId}
              onToggle={() => setProjectsCollapsed((value) => !value)}
              actions={onCreateFolder ? (
                <button
                  type="button"
                  aria-label={labels?.createProject ?? "新建项目文件夹"}
                  title={labels?.createProject ?? "新建项目文件夹"}
                  onClick={onCreateFolder}
                  className="cx-press grid size-6 place-items-center rounded-lg text-cx-fg-4 hover:bg-cx-hover hover:text-cx-fg"
                >
                  <Icon name={labels?.createProjectIcon ?? "folderPlus"} size={14} />
                </button>
              ) : undefined}
            />
            <Collapse open={!projectsCollapsed} stableGeometry={desktop}>
              <div id={projectsId} className="flex flex-col gap-0.5">
                {visibleFolders.map(renderFolder)}
                {emptyFolders.length ? (
                  <>
                    <button
                      type="button"
                      data-cx-nav-row=""
                      data-testid="sidebar-empty-projects"
                      aria-expanded={emptyProjectsOpen}
                      onClick={() => setEmptyProjectsOpen((value) => !value)}
                      className="cx-press flex h-8 items-center gap-2 rounded-xl pl-2.5 pr-2 text-left text-cx-sm text-cx-fg-4 outline-none hover:bg-cx-hover hover:text-cx-fg-2 focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--cx-focus)]"
                    >
                      <Icon name="folder" size={16} className="shrink-0" />
                      <span className="min-w-0 flex-1 truncate">另外 {emptyFolders.length} 个空项目</span>
                      <Icon name="chevronRight" size={12} className={cn("shrink-0 transition-transform duration-200 ease-cx-out", emptyProjectsOpen && "rotate-90")} />
                    </button>
                    {emptyProjectsOpen ? emptyFolders.map(renderFolder) : null}
                  </>
                ) : null}
                {!folderSections.length && onCreateFolder ? (
                  <button
                    type="button"
                    data-cx-nav-row=""
                    onClick={onCreateFolder}
                    className="cx-press flex h-8 items-center gap-2 rounded-xl pl-2.5 text-left text-cx-sm text-cx-fg-4 outline-none hover:bg-cx-hover hover:text-cx-fg focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--cx-focus)]"
                  >
                    <Icon name={labels?.createProjectIcon ?? "folderPlus"} size={16} />
                    {labels?.createProject ?? "新建项目文件夹"}
                  </button>
                ) : null}
              </div>
            </Collapse>
          </section>
        ) : null}

        {otherSections.map(renderPlainSection)}

        {showEmpty ? (
          <EmptyState
            compact
            title={`还没有${labels?.thread ?? "对话"}`}
            description={`开始一段新${labels?.thread ?? "对话"}，它会出现在这里。`}
          />
        ) : null}
      </ScrollArea>

      {footerSections.length ? (
        <div className="flex max-h-[45%] flex-none flex-col border-t border-cx-border-subtle px-3 pb-1.5 pt-1.5" data-cx-sidebar-footer="">
          <ScrollArea className="min-h-0 flex-1 overscroll-contain">
            {footerSections.map(renderPlainSection)}
          </ScrollArea>
        </div>
      ) : null}

      <AnimatePresence initial={false}>
        {selectedIds.size ? (
          <motion.div
            key="bulk-bar"
            initial={reduced ? { opacity: 0 } : { opacity: 0, transform: "translateY(8px)" }}
            animate={reduced
              ? { opacity: 1, transition: { duration: 0.12, ease: EASE_OUT } }
              : { opacity: 1, transform: "translateY(0px)", transition: { duration: 0.16, ease: EASE_OUT } }}
            exit={{ opacity: 0, transition: { duration: 0.1, ease: EASE_OUT } }}
            role="toolbar"
            aria-label={`已选择 ${selectedIds.size} 个对话`}
            className="mx-2 mb-2 flex flex-none items-center gap-0.5 rounded-2xl bg-cx-overlay p-1 shadow-cx-pop"
          >
            <span className="min-w-0 flex-1 truncate pl-2 text-cx-xs font-medium text-cx-fg-2">已选 {selectedIds.size} 个</span>
            {bulkActions ? (
              <>
                <IconButton
                  icon={[...selectedIds].every((id) => itemsById.get(id)?.pinned) ? "pinOff" : "pin"}
                  label="置顶所选对话"
                  size="sm"
                  onClick={() => { bulkActions.pin([...selectedIds]); clearSelection(); }}
                />
                <Menu
                  placement="top-end"
                  ariaLabel="稍后提醒所选对话"
                  trigger={<IconButton icon="clock" label="稍后提醒所选对话" size="sm" />}
                >
                  <MenuLabel>稍后提醒 {selectedIds.size} 个对话</MenuLabel>
                  {renderSnoozeItems([...selectedIds], (until) => { bulkActions.snooze([...selectedIds], until); clearSelection(); })}
                </Menu>
                {bulkActions.archive ? (
                  <IconButton
                    icon="archive"
                    label="归档所选对话"
                    size="sm"
                    onClick={() => { bulkActions.archive?.([...selectedIds]); clearSelection(); }}
                  />
                ) : null}
              </>
            ) : null}
            <IconButton icon="x" label="取消选择" shortcut="esc" size="sm" onClick={clearSelection} />
          </motion.div>
        ) : null}
      </AnimatePresence>

      <ThreadHoverCard item={hoverSuppressed ? null : hoverItem} anchor={hoverSuppressed ? null : hoverCard?.element ?? null} />

      <SnoozeDialog
        open={Boolean(snoozeDialog)}
        subject={snoozeDialog?.subject || ""}
        onOpenChange={(open) => { if (!open) setSnoozeDialog(null); }}
        onConfirm={(until) => snoozeDialog?.apply(until)}
      />

      <Popover
        open={Boolean(menu)}
        onOpenChange={(open) => { if (!open) closeMenu(); }}
        anchorRef={menuAnchorRef}
        anchorPoint={menu?.point ?? null}
        placement={menu?.placement ?? "bottom-end"}
        role="menu"
        haspopup="menu"
        ariaLabel="对话操作"
        className="min-w-[212px] p-1"
        onKeyDown={handleMenuKeyDown}
        restoreFocus={false}
      >
        {({ close }) => (renderedMenu ? (
          <MenuScope close={close}>
            <div className="cx-scroll flex min-h-0 flex-col overflow-y-auto overflow-x-hidden">{renderMenu(renderedMenu, close)}</div>
          </MenuScope>
        ) : null)}
      </Popover>
    </nav>
  );
});
