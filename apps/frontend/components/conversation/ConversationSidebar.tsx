"use client";


import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { SidebarNav } from "@/components/chat/sidebar/SidebarNav";
import { displayThreadTitle } from "@/components/chat/sidebar/title";
import { ShareDialog } from "./ShareDialog";
import type { NavItem, NavSection } from "@/components/chat/sidebar/types";
import { Button, Dialog, ResizeHandle, dismissToast, toast } from "@muteki/ui";
import { readChatPreferences } from "@/lib/chatPreferences";
import {
  THREAD_LIFECYCLE_EVENT,
  changeThreadLifecycle,
  deleteConversationThread,
  downloadThreadExport,
  fetchThreadAnnotations,
  mergeThreadWorktree,
  moveThreadToProject,
  regenerateThreadTitle,
  threadActionMessage,
  type ThreadAnnotation,
  type ThreadLifecycleAction,
} from "@/lib/threadActions";
import { TIME_BUCKETS, parseTimestamp, timeBucketLabel, timeBucketOf, type TimeBucket } from "@/components/chat/sidebar/time";
import type {
  ConversationThread,
  ConversationProject,
  SidebarPreferences,
} from "@/lib/useConversation";
import { fetchSidebarPreferences, saveSidebarPreferences } from "@/lib/useConversation";
import { REFLOW_PANEL_ATTR } from "@muteki/ui/agent";
import {
  clampRailWidth,
  railWidthMax,
  RAIL_WIDTH_DEFAULT,
  RAIL_WIDTH_MAX,
  RAIL_WIDTH_MIN,
} from "@/lib/railSizing";
import { attentionOwnerId, subagentActivityByRoot, subagentPendingByRoot, threadHasActionableApproval, threadHasAttention, threadNeedsAction, type SubagentPending } from "@/lib/threadAttention";
import { buildSidebarActivity, type ActivityPrefs } from "@/lib/sidebarActivity";
import { subagentPendingLabel } from "@/lib/threadNotifications";
import { useMediaQuery } from "@/lib/useMediaQuery";
import { useEngineLogoPreferences } from "@/lib/engineLogoPreference";
import { conversationStorageKey, conversationStorageScope, subscribeConversationStorageScope } from "@/lib/conversationStorageScope";
import { useConversationLocalPreview } from "@/lib/conversationPreviewMode";
import { rebaseSidebarPreferences, sameSidebarPreferences } from "@/lib/sidebarPreferenceMerge";
import { formatWakeTime, inboxStateOf, nextWakeAt, pruneTimeMap, type InboxState } from "@/lib/sidebarInbox";
import { publishSidebarThreadStates, registerSidebarCommandHandler, type SidebarThreadState } from "@/lib/sidebarThreadBridge";
import type { PaneMapCell } from "@/lib/paneDrop";
import type { SidebarBulkActions, SidebarLabels, SidebarProjectFilter } from "@/components/chat/sidebar/types";

const PINNED_THREADS_KEY = "muteki.sidebar.pinned-threads.v1";
const THREAD_ORDER_KEY = "muteki.sidebar.thread-order.v1";
const PROJECT_ORDER_KEY = "muteki.sidebar.project-order.v1";
const PROJECT_FILTER_KEY = "muteki.sidebar.project-filter.v1";

function scopedKey(base: string, scope: "chat" | "src"): string {
  return scope === "src" ? `${base}.src` : base;
}
const PROJECT_THREAD_PREVIEW_LIMIT = 5;
const ARCHIVED_PAGE_SIZE = 10;
const ARCHIVED_PAGE_STEP = 25;
const UNDO_WINDOW_MS = 10_000;

type InboxChange =
  | { kind: "snooze"; until: number }
  | { kind: "wake" }
  | { kind: "pin" }
  | { kind: "unpin" };

interface InboxSnapshot {
  pinned: boolean;
  pinIndex: number;
  settled?: number;
  snoozed?: number;
}

const EMPTY_PREFERENCES: SidebarPreferences = {
  version: 0, pinned_ids: [], thread_order: [], project_order: [],
  sort_mode: "updated", pinned_sort_mode: "manual", group_mode: "project",
  settled_at: {}, snoozed_until: {},
};

const SETTLED_KEY = "muteki.sidebar.settled-at.v1";
const SNOOZED_KEY = "muteki.sidebar.snoozed-until.v1";

function readTimeMap(key: string): Record<string, number> {
  if (!conversationStorageScope()) return {};
  try {
    const saved = JSON.parse(localStorage.getItem(conversationStorageKey(key)) || "{}") as Record<string, unknown>;
    const result: Record<string, number> = {};
    for (const [id, value] of Object.entries(saved || {})) {
      if (typeof value === "number" && Number.isFinite(value) && value > 0) result[id] = value;
    }
    return result;
  } catch {
    return {};
  }
}

function persistTimeMap(key: string, map: Record<string, number>): void {
  if (!conversationStorageScope()) return;
  try {
    localStorage.setItem(conversationStorageKey(key), JSON.stringify(map));
  } catch {
  }
}

function readProjectFilter(scope: "chat" | "src"): string | null {
  if (!conversationStorageScope()) return null;
  try {
    return localStorage.getItem(conversationStorageKey(scopedKey(PROJECT_FILTER_KEY, scope))) || null;
  } catch {
    return null;
  }
}

function persistProjectFilter(value: string | null, scope: "chat" | "src"): void {
  if (!conversationStorageScope()) return;
  try {
    const key = conversationStorageKey(scopedKey(PROJECT_FILTER_KEY, scope));
    if (value) localStorage.setItem(key, value);
    else localStorage.removeItem(key);
  } catch {
  }
}

function errorTextOf(thread: ConversationThread): string | undefined {
  const error = thread.state.last_error;
  if (!error || !Object.keys(error).length) return undefined;
  const message = error.message ?? error.detail ?? error.code;
  return typeof message === "string" && message.trim() ? message.trim() : "对话异常";
}

function movableThread(thread: ConversationThread): boolean {
  return (thread.mode || "conversation") === "conversation"
    && !thread.side_chat
    && !thread.ctf_run_id
    && thread.state.lineage?.isolation !== "worktree";
}

function moveBlockedReason(thread: ConversationThread, activeSubagents: number): string | undefined {
  const state = thread.state;
  if (state.running_turn_id || state.status === "running") return "对话正在运行，结束后才能移动";
  if (threadNeedsAction(thread)) return "对话正在等待审批或回答，处理后才能移动";
  if ((state.background_tasks ?? 0) > 0) return "对话还有后台任务在运行，结束后才能移动";
  if (activeSubagents > 0) return "对话的子代理尚未结束，结束后才能移动";
  if ((state.queue_count ?? 0) > 0) return "对话还有排队消息，执行完后才能移动";
  return undefined;
}

function subagentPendingNote(pending: SubagentPending[]): string {
  const [first] = pending;
  const label = subagentPendingLabel({
    title: first.thread.title,
    pending_kind: first.kind === "approval" ? "approval" : "user_input",
  });
  return pending.length > 1 ? `${label}（另有 ${pending.length - 1} 个子代理待处理）` : label;
}

function readStringList(key: string): string[] {
  if (!conversationStorageScope()) return [];
  try {
    const saved = JSON.parse(localStorage.getItem(conversationStorageKey(key)) || "[]");
    return Array.isArray(saved)
      ? saved.filter((id): id is string => typeof id === "string")
      : [];
  } catch {
    return [];
  }
}

function persistStringList(key: string, ids: string[]): void {
  if (!conversationStorageScope()) return;
  try {
    localStorage.setItem(conversationStorageKey(key), JSON.stringify(ids));
  } catch {
  }
}

function mergeOrder(savedIds: string[], visibleIds: string[]): string[] {
  const visible = new Set(visibleIds);
  const result = savedIds.filter((id) => visible.has(id));
  const seen = new Set(result);
  for (const id of visibleIds) {
    if (!seen.has(id)) result.push(id);
  }
  return result;
}

function moveBefore(ids: string[], sourceId: string, targetId: string): string[] {
  if (sourceId === targetId) return ids;
  const sourceIndex = ids.indexOf(sourceId);
  const targetIndex = ids.indexOf(targetId);
  if (sourceIndex < 0 || targetIndex < 0) return ids;
  const next = [...ids];
  const [source] = next.splice(sourceIndex, 1);
  next.splice(targetIndex, 0, source);
  return next;
}

function orderByIds<T>(items: T[], ids: string[], getId: (item: T) => string): T[] {
  const rank = new Map((ids || []).map((id, index) => [id, index]));
  return [...items].sort((a, b) => (
    (rank.get(getId(a)) ?? Number.MAX_SAFE_INTEGER) -
    (rank.get(getId(b)) ?? Number.MAX_SAFE_INTEGER)
  ));
}

interface Cached<T> {
  value: T;
  extra: string;
}

function sameRenderData(a: object, b: object): boolean {
  const left = a as Record<string, unknown>;
  const right = b as Record<string, unknown>;
  const keys = Object.keys(left);
  if (keys.length !== Object.keys(right).length) return false;
  for (const key of keys) {
    if (!(key in right)) return false;
    const x = left[key];
    const y = right[key];
    if (typeof x === "function" || typeof y === "function") {
      if (typeof x !== typeof y) return false;
      continue;
    }
    if (Array.isArray(x) && Array.isArray(y)) {
      if (x.length !== y.length || x.some((value, index) => value !== y[index])) return false;
      continue;
    }
    if (!Object.is(x, y)) return false;
  }
  return true;
}

function reuseStable<T extends object>(
  previous: Map<string, Cached<T>>,
  next: Map<string, Cached<T>>,
  key: string,
  value: T,
  extra = "",
): T {
  const cached = next.get(key) ?? previous.get(key);
  const stable = cached && cached.extra === extra && sameRenderData(cached.value, value) ? cached.value : value;
  next.set(key, { value: stable, extra });
  return stable;
}

export type ConversationSidebarLabels = SidebarLabels;

export interface ConversationSidebarProps {
  sidebarId?: string;
  threadHref?: (threadId: string) => string;
  labels?: ConversationSidebarLabels;
  preferencesScope?: "chat" | "src";
  projectNavigationOnly?: boolean;
  threads: ConversationThread[];
  projects: ConversationProject[];
  activeThreadId?: string;
  onSelectThread: (threadId: string) => void;
  onNewChat: () => void;
  onNewChatForProject?: (projectId: string) => void;
  onCreateFolder?: () => void;
  onDeleteProject?: (project: ConversationProject) => void;
  onDeleteEmptyProjects?: (projects: ConversationProject[]) => void;
  onOpenSearch?: () => void;
  onRenameThread?: (thread: ConversationThread) => void;
  onForkThread?: (thread: ConversationThread) => void;
  onArchiveThread?: (thread: ConversationThread) => void;
  onUnarchiveThread?: (thread: ConversationThread) => void;
  onArchiveProjectThreads?: (threads: ConversationThread[]) => void;
  onMarkThreadsRead?: (threadIds: string[]) => void;
  onThreadDeleted?: (threadId: string) => void;
  onRenameThreadTitle?: (threadId: string, title: string) => void;
  collapsed?: boolean;
  onCollapse?: () => void;
  width: number;
  onWidthChange: (width: number) => void;
  onWidthPreview?: (width: number | null) => void;
  loading?: boolean;
  className?: string;
  paneWorkspace?: string;
  paneMap?: PaneMapCell[];
  onOpenThreadInSplit?: (threadId: string) => void;
  canOpenInSplit?: boolean;
}

const ACTIVITY_PREFS_KEY = "muteki.sidebar.activity-view.v2";
const ACTIVITY_CLEARED_KEY = "muteki.sidebar.activity-cleared-at.v1";
const ACTIVITY_PRIORITY_KEY = "muteki.sidebar.activity-priority.v1";

const DEFAULT_ACTIVITY_PREFS: ActivityPrefs = { showPriority: true, showRunning: true, showPinned: true };

function readActivityPrefs(scope: "chat" | "src"): ActivityPrefs {
  if (!conversationStorageScope()) return DEFAULT_ACTIVITY_PREFS;
  try {
    const key = scopedKey(ACTIVITY_PREFS_KEY, scope);
    const raw = localStorage.getItem(conversationStorageKey(key))
      || (scope === "chat" ? localStorage.getItem(ACTIVITY_PREFS_KEY) : null)
      || "{}";
    const saved = JSON.parse(raw) as Partial<ActivityPrefs>;
    const pick = (k: keyof ActivityPrefs) => (typeof saved[k] === "boolean" ? saved[k] : DEFAULT_ACTIVITY_PREFS[k]);
    return { showPriority: pick("showPriority"), showRunning: pick("showRunning"), showPinned: pick("showPinned") };
  } catch {
    return DEFAULT_ACTIVITY_PREFS;
  }
}

function persistActivityPrefs(prefs: ActivityPrefs, scope: "chat" | "src"): void {
  if (!conversationStorageScope()) return;
  try {
    localStorage.setItem(conversationStorageKey(scopedKey(ACTIVITY_PREFS_KEY, scope)), JSON.stringify(prefs));
  } catch {
  }
}

function readActivityClearedAt(scope: "chat" | "src"): number {
  try {
    const value = Number(localStorage.getItem(conversationStorageKey(scopedKey(ACTIVITY_CLEARED_KEY, scope))));
    return Number.isFinite(value) && value > 0 ? value : 0;
  } catch {
    return 0;
  }
}

function persistActivityClearedAt(at: number, scope: "chat" | "src"): void {
  try {
    const key = conversationStorageKey(scopedKey(ACTIVITY_CLEARED_KEY, scope));
    if (at > 0) localStorage.setItem(key, String(at));
    else localStorage.removeItem(key);
  } catch {
  }
}

function defaultThreadHref(threadId: string): string {
  return `/chat/${encodeURIComponent(threadId)}`;
}

function parentDirectoryName(path: string): string {
  const parts = path.split(/[\\/]+/).filter(Boolean);
  return parts.length > 1 ? parts[parts.length - 2] : "";
}

function projectDisplayNames(projects: ConversationProject[]): Map<string, string> {
  const byName = new Map<string, ConversationProject[]>();
  for (const project of projects) {
    const group = byName.get(project.name);
    if (group) group.push(project);
    else byName.set(project.name, [project]);
  }
  const labels = new Map<string, string>();
  for (const project of projects) {
    const parent = (byName.get(project.name)?.length ?? 0) > 1 && project.root_path ? parentDirectoryName(project.root_path) : "";
    labels.set(project.project_id, parent ? `${project.name} · ${parent}` : project.name);
  }
  return labels;
}

function threadTimestamp(thread: ConversationThread): number {
  return parseTimestamp(thread.updated_at || thread.created_at);
}

export const ConversationSidebar = memo(function ConversationSidebar({
  sidebarId = "conversation-sidebar",
  threadHref = defaultThreadHref,
  labels,
  preferencesScope = "chat",
  projectNavigationOnly = false,
  threads,
  projects,
  activeThreadId,
  onSelectThread,
  onNewChat,
  onNewChatForProject,
  onCreateFolder,
  onDeleteProject,
  onDeleteEmptyProjects,
  onOpenSearch,
  onRenameThread,
  onForkThread,
  onArchiveThread,
  onUnarchiveThread,
  onArchiveProjectThreads,
  onMarkThreadsRead,
  onThreadDeleted,
  onRenameThreadTitle,
  collapsed = false,
  onCollapse,
  width,
  onWidthChange,
  onWidthPreview,
  loading = false,
  className = "",
  paneWorkspace,
  paneMap,
  onOpenThreadInSplit,
  canOpenInSplit = true,
}: ConversationSidebarProps) {
  const mobile = useMediaQuery("(max-width: 768px)");
  const localPreview = useConversationLocalPreview();
  const [activityPrefs, setActivityPrefs] = useState<ActivityPrefs>(DEFAULT_ACTIVITY_PREFS);
  const [activityClearedAt, setActivityClearedAt] = useState(0);
  const [activityPriorityIds, setActivityPriorityIds] = useState<string[]>([]);
  const [sortMode, setSortMode] = useState<"updated" | "priority" | "manual">("updated");
  const [pinnedSortMode, setPinnedSortMode] = useState<"updated" | "priority" | "manual">("manual");
  const [groupMode, setGroupMode] = useState<"project" | "list">("project");
  const [pinnedIds, setPinnedIds] = useState<string[]>([]);
  const [threadOrder, setThreadOrder] = useState<string[]>([]);
  const [projectOrder, setProjectOrder] = useState<string[]>([]);
  const [settledAt, setSettledAt] = useState<Record<string, number>>({});
  const [snoozedUntil, setSnoozedUntil] = useState<Record<string, number>>({});
  const [projectFilter, setProjectFilter] = useState<string | null>(null);
  const [nowMs, setNowMs] = useState(() => Date.now());
  const [activityView, setActivityView] = useState(false);
  const [resizing, setResizing] = useState(false);
  const [preferenceScope, setPreferenceScope] = useState(conversationStorageScope);
  const [preferencesReady, setPreferencesReady] = useState(false);
  const [preferencesError, setPreferencesError] = useState("");
  const [maxWidth, setMaxWidth] = useState(RAIL_WIDTH_MAX);
  const [dayStamp, setDayStamp] = useState(() => new Date().toDateString());

  const serverSnapshotRef = useRef<SidebarPreferences | null>(null);
  const latestPreferencesRef = useRef<SidebarPreferences>(EMPTY_PREFERENCES);
  const failedPreferencesRef = useRef<SidebarPreferences | null>(null);
  const initialPreferencesRef = useRef(latestPreferencesRef.current);
  const syncInProgressRef = useRef(false);
  const prefsReadyRef = useRef<boolean>(false);
  const serverLoadInProgressRef = useRef<boolean>(false);

  const applyPreferences = useCallback((prefs: SidebarPreferences) => {
    latestPreferencesRef.current = prefs;
    setPinnedIds(prefs.pinned_ids);
    setThreadOrder(prefs.thread_order);
    setProjectOrder(prefs.project_order);
    setSortMode(prefs.sort_mode);
    setPinnedSortMode(prefs.pinned_sort_mode);
    setGroupMode(prefs.group_mode);
    setSettledAt(prefs.settled_at);
    setSnoozedUntil(prefs.snoozed_until);
    persistStringList(scopedKey(PINNED_THREADS_KEY, preferencesScope), prefs.pinned_ids);
    persistStringList(scopedKey(THREAD_ORDER_KEY, preferencesScope), prefs.thread_order);
    persistStringList(scopedKey(PROJECT_ORDER_KEY, preferencesScope), prefs.project_order);
    persistTimeMap(scopedKey(SETTLED_KEY, preferencesScope), prefs.settled_at);
    persistTimeMap(scopedKey(SNOOZED_KEY, preferencesScope), prefs.snoozed_until);
  }, [preferencesScope]);

  const updatePreferences = useCallback((update: (current: SidebarPreferences) => SidebarPreferences) => {
    applyPreferences(update(latestPreferencesRef.current));
  }, [applyPreferences]);

  useEffect(() => subscribeConversationStorageScope(() => {
    setPreferenceScope(conversationStorageScope());
  }), []);

  useEffect(() => {
    setActivityPrefs(readActivityPrefs(preferencesScope));
    setActivityClearedAt(readActivityClearedAt(preferencesScope));
    setActivityPriorityIds(readStringList(scopedKey(ACTIVITY_PRIORITY_KEY, preferencesScope)));
  }, [preferenceScope, preferencesScope]);

  const [annotations, setAnnotations] = useState<Record<string, ThreadAnnotation>>({});
  const annotationsWarnedRef = useRef(false);
  useEffect(() => {
    if (!preferenceScope || localPreview) {
      setAnnotations({});
      return;
    }
    let cancelled = false;
    let loading = false;
    let refreshRequested = false;
    let debounceTimer: number | null = null;
    const controller = new AbortController();
    const load = () => {
      if (cancelled) return;
      if (debounceTimer !== null) {
        window.clearTimeout(debounceTimer);
        debounceTimer = null;
      }
      if (loading) {
        refreshRequested = true;
        return;
      }
      loading = true;
      void fetchThreadAnnotations(controller.signal).then((rows) => {
        if (!cancelled) {
          setAnnotations((prev) => JSON.stringify(prev) === JSON.stringify(rows) ? prev : rows);
        }
      }).catch((error) => {
        if (cancelled || controller.signal.aborted || annotationsWarnedRef.current) return;
        annotationsWarnedRef.current = true;
        toast({ title: `PR 与自动收尾标注读取失败：${threadActionMessage(error)}`, tone: "warning", duration: 4000 });
      }).finally(() => {
        loading = false;
        if (!cancelled && refreshRequested) {
          refreshRequested = false;
          scheduleLoad(800);
        }
      });
    };
    const scheduleLoad = (delayMs: number) => {
      if (cancelled) return;
      if (debounceTimer !== null) window.clearTimeout(debounceTimer);
      debounceTimer = window.setTimeout(() => {
        debounceTimer = null;
        if (!cancelled) load();
      }, delayMs);
    };
    const onThreadsChanged = () => {
      if (document.hidden) return;
      scheduleLoad(800);
    };
    const onLifecycle = () => {
      scheduleLoad(150);
    };
    const onPoll = () => {
      if (!document.hidden) load();
    };
    load();
    const timer = window.setInterval(onPoll, 60_000);
    window.addEventListener("muteki:threads-changed", onThreadsChanged);
    window.addEventListener(THREAD_LIFECYCLE_EVENT, onLifecycle);
    return () => {
      cancelled = true;
      if (debounceTimer !== null) window.clearTimeout(debounceTimer);
      controller.abort();
      window.clearInterval(timer);
      window.removeEventListener("muteki:threads-changed", onThreadsChanged);
      window.removeEventListener(THREAD_LIFECYCLE_EVENT, onLifecycle);
    };
  }, [preferenceScope, localPreview]);

  useEffect(() => {
    let cancelled = false;
    const ownsScope = () => !cancelled && conversationStorageScope() === preferenceScope;
    const local: SidebarPreferences = {
      ...EMPTY_PREFERENCES,
      pinned_ids: readStringList(scopedKey(PINNED_THREADS_KEY, preferencesScope)),
      thread_order: readStringList(scopedKey(THREAD_ORDER_KEY, preferencesScope)),
      project_order: readStringList(scopedKey(PROJECT_ORDER_KEY, preferencesScope)),
      settled_at: readTimeMap(scopedKey(SETTLED_KEY, preferencesScope)),
      snoozed_until: readTimeMap(scopedKey(SNOOZED_KEY, preferencesScope)),
    };
    setProjectFilter(readProjectFilter(preferencesScope));
    if (local.thread_order.length) local.sort_mode = "manual";
    initialPreferencesRef.current = local;
    setPreferencesError("");
    serverSnapshotRef.current = null;
    failedPreferencesRef.current = null;
    prefsReadyRef.current = false;
    setPreferencesReady(false);
    applyPreferences(local);
    serverLoadInProgressRef.current = true;
    if (!preferenceScope || localPreview) {
      serverLoadInProgressRef.current = false;
      return () => { cancelled = true; };
    }
    void fetchSidebarPreferences(preferencesScope).then((remote) => {
      if (!ownsScope()) return;
      serverSnapshotRef.current = remote;
      const initial = remote.version === 0 ? { ...local, version: remote.version } : remote;
      applyPreferences(rebaseSidebarPreferences(local, latestPreferencesRef.current, initial));
    }).catch((error) => {
      if (!ownsScope()) return;
      setPreferencesError(`侧栏偏好读取失败：${error instanceof Error ? error.message : String(error)}。当前修改仍在此窗口，尚未同步到服务。`);
    }).finally(() => {
      if (!ownsScope()) return;
      serverLoadInProgressRef.current = false;
      prefsReadyRef.current = true;
      setPreferencesReady(true);
    });
    return () => { cancelled = true; };
  }, [applyPreferences, preferenceScope, preferencesScope, localPreview]);

  const syncTimerRef = useRef<ReturnType<typeof setTimeout> | null>(null);
  const flushPreferences = useCallback(async () => {
    if (syncInProgressRef.current || !preferenceScope || conversationStorageScope() !== preferenceScope) return;
    syncInProgressRef.current = true;
    setPreferencesError("");
    try {
      for (let attempt = 0; attempt < 3; attempt += 1) {
        const base = serverSnapshotRef.current;
        const local = latestPreferencesRef.current;
        if (!base || sameSidebarPreferences(base, local)) {
          failedPreferencesRef.current = null;
          return;
        }
        const remote = await fetchSidebarPreferences(preferencesScope);
        if (conversationStorageScope() !== preferenceScope) return;
        const merged = rebaseSidebarPreferences(base, local, remote);
        if (sameSidebarPreferences(merged, remote)) {
          serverSnapshotRef.current = remote;
          const next = rebaseSidebarPreferences(local, latestPreferencesRef.current, remote);
          applyPreferences(next);
          if (sameSidebarPreferences(next, remote)) return;
          continue;
        }
        const { ok, prefs } = await saveSidebarPreferences(merged, preferencesScope);
        if (conversationStorageScope() !== preferenceScope) return;
        serverSnapshotRef.current = prefs;
        const next = rebaseSidebarPreferences(
          ok ? local : base, latestPreferencesRef.current, prefs,
        );
        applyPreferences(next);
        if (ok && sameSidebarPreferences(next, prefs)) {
          failedPreferencesRef.current = null;
          return;
        }
      }
      failedPreferencesRef.current = latestPreferencesRef.current;
      setPreferencesError("侧栏偏好尚未保存，请重试。当前操作仍保留在此窗口。");
    } catch (error) {
      if (conversationStorageScope() !== preferenceScope) return;
      failedPreferencesRef.current = latestPreferencesRef.current;
      setPreferencesError(`侧栏偏好保存失败：${error instanceof Error ? error.message : String(error)}。请检查连接后重试。`);
    } finally {
      syncInProgressRef.current = false;
    }
  }, [applyPreferences, preferenceScope, preferencesScope]);

  const retryPreferences = useCallback(async () => {
    if (!preferenceScope || conversationStorageScope() !== preferenceScope || serverLoadInProgressRef.current) return;
    failedPreferencesRef.current = null;
    if (serverSnapshotRef.current) { await flushPreferences(); return; }
    serverLoadInProgressRef.current = true;
    setPreferencesError("");
    try {
      const remote = await fetchSidebarPreferences(preferencesScope);
      if (conversationStorageScope() !== preferenceScope) return;
      serverSnapshotRef.current = remote;
      const base = initialPreferencesRef.current;
      const initial = remote.version === 0 ? { ...base, version: remote.version } : remote;
      applyPreferences(rebaseSidebarPreferences(base, latestPreferencesRef.current, initial));
    } catch (error) {
      if (conversationStorageScope() === preferenceScope) setPreferencesError(`侧栏偏好重试失败：${error instanceof Error ? error.message : String(error)}`);
    } finally {
      if (conversationStorageScope() === preferenceScope) {
        serverLoadInProgressRef.current = false;
        setPreferencesReady(true);
      }
    }
  }, [applyPreferences, flushPreferences, preferenceScope, preferencesScope]);

  const currentPreferences = useMemo<SidebarPreferences>(() => ({
    version: 0, pinned_ids: pinnedIds, thread_order: threadOrder,
    project_order: projectOrder, sort_mode: sortMode,
    pinned_sort_mode: pinnedSortMode, group_mode: groupMode,
    settled_at: settledAt, snoozed_until: snoozedUntil,
  }), [pinnedIds, threadOrder, projectOrder, sortMode, pinnedSortMode, groupMode, settledAt, snoozedUntil]);
  latestPreferencesRef.current = currentPreferences;
  useEffect(() => {
    if (!prefsReadyRef.current || serverLoadInProgressRef.current) return;
    const base = serverSnapshotRef.current;
    if (!base || sameSidebarPreferences(base, currentPreferences)
        || (failedPreferencesRef.current
          && sameSidebarPreferences(failedPreferencesRef.current, currentPreferences))) return;
    if (syncTimerRef.current) clearTimeout(syncTimerRef.current);
    syncTimerRef.current = setTimeout(() => { void flushPreferences(); }, 400);
    return () => { if (syncTimerRef.current) clearTimeout(syncTimerRef.current); };
  }, [currentPreferences, flushPreferences, preferencesReady]);

  useEffect(() => {
    const measure = () => setMaxWidth(railWidthMax(window.innerWidth));
    measure();
    window.addEventListener("resize", measure);
    return () => window.removeEventListener("resize", measure);
  }, []);

  useEffect(() => {
    const timer = window.setInterval(() => setDayStamp(new Date().toDateString()), 60_000);
    return () => window.clearInterval(timer);
  }, []);

  useEffect(() => {
    const next = nextWakeAt(snoozedUntil, Date.now());
    if (next === null) return;
    const timer = window.setTimeout(() => setNowMs(Date.now()), Math.min(next - Date.now() + 50, 2 ** 31 - 1));
    return () => window.clearTimeout(timer);
  }, [snoozedUntil, nowMs]);

  useEffect(() => {
    const onVisible = () => { if (document.visibilityState === "visible") setNowMs(Date.now()); };
    document.addEventListener("visibilitychange", onVisible);
    return () => document.removeEventListener("visibilitychange", onVisible);
  }, []);

  const asideRef = useRef<HTMLElement | null>(null);
  const resizeDragRef = useRef(false);
  const draftWidthRef = useRef<number | null>(null);
  const rawDragWidthRef = useRef<number | null>(null);

  const onResizeRaw = useCallback((raw: number) => {
    rawDragWidthRef.current = raw;
    if (!resizeDragRef.current) return;
    const aside = asideRef.current;
    const nav = aside?.querySelector<HTMLElement>(":scope > .cx-sidebar-nav");
    if (!aside) return;
    const viewport = typeof window !== "undefined" ? window.innerWidth : undefined;
    const maxW = railWidthMax(viewport);
    const shown = Math.max(0, Math.min(maxW, raw));
    aside.style.width = `${shown}px`;
    if (shown < RAIL_WIDTH_MIN) {
      aside.dataset.scrub = "true";
      if (nav) {
        const progress = Math.max(0, Math.min(1, (shown - 88) / (RAIL_WIDTH_MIN - 88)));
        nav.style.width = `${Math.max(RAIL_WIDTH_MIN, width) - 1}px`;
        nav.style.opacity = progress.toFixed(3);
        nav.style.transform = `translateX(${((1 - progress) * -8).toFixed(2)}px)`;
      }
    } else {
      delete aside.dataset.scrub;
      if (nav) {
        nav.style.width = `${shown - 1}px`;
        nav.style.opacity = "";
        nav.style.transform = "";
      }
    }
    onWidthPreview?.(shown);
  }, [onWidthPreview, width]);

  const resizeTo = useCallback((next: number) => {
    const viewport = typeof window !== "undefined" ? window.innerWidth : undefined;
    const clamped = clampRailWidth(next, viewport);
    if (!resizeDragRef.current) {
      onWidthChange(clamped);
      return;
    }
    draftWidthRef.current = clamped;
  }, [onWidthChange]);

  const onResizeDrag = useCallback((dragging: boolean) => {
    resizeDragRef.current = dragging;
    if (!dragging) {
      const raw = rawDragWidthRef.current;
      const next = draftWidthRef.current;
      rawDragWidthRef.current = null;
      draftWidthRef.current = null;
      if (raw != null && raw < 140 && onCollapse) onCollapse();
      else if (next != null) onWidthChange(next);
    }
    setResizing(dragging);
  }, [onCollapse, onWidthChange]);

  useLayoutEffect(() => {
    if (resizing) return;
    const aside = asideRef.current;
    if (!aside) return;
    aside.style.width = "";
    delete aside.dataset.scrub;
    const nav = aside.querySelector<HTMLElement>(":scope > .cx-sidebar-nav");
    if (nav) {
      nav.style.removeProperty("width");
      nav.style.removeProperty("opacity");
      nav.style.removeProperty("transform");
    }
    onWidthPreview?.(null);
  }, [resizing, width, collapsed, onWidthPreview]);

  const threadsRef = useRef(threads);
  threadsRef.current = threads;
  const callbacks = {
    onSelectThread, onNewChat, onNewChatForProject, onCreateFolder, onDeleteProject, onDeleteEmptyProjects,
    onRenameThread, onForkThread, onArchiveThread, onUnarchiveThread, onArchiveProjectThreads, onMarkThreadsRead,
    onThreadDeleted, onRenameThreadTitle,
  };
  const callbacksRef = useRef(callbacks);
  callbacksRef.current = callbacks;
  const hasRename = Boolean(onRenameThread);
  const hasRenameTitle = Boolean(onRenameThreadTitle);
  const hasFork = Boolean(onForkThread);
  const hasArchive = Boolean(onArchiveThread) && !projectNavigationOnly;
  const hasUnarchive = Boolean(onUnarchiveThread) && !projectNavigationOnly;
  const hasArchiveProject = Boolean(onArchiveProjectThreads) && !projectNavigationOnly;
  const hasNewInProject = Boolean(onNewChatForProject);
  const hasCreateFolder = Boolean(onCreateFolder);
  const hasDeleteProject = Boolean(onDeleteProject);
  const hasDeleteEmptyProjects = Boolean(onDeleteEmptyProjects);
  const serverActions = !localPreview;
  const allowSidebarThreadLifecycle = serverActions && !projectNavigationOnly;
  const liveThreadCounts = useMemo(() => {
    const counts = new Map<string, number>();
    for (const thread of threads) {
      if (!thread.project_id || thread.state.status === "archived") continue;
      counts.set(thread.project_id, (counts.get(thread.project_id) || 0) + 1);
    }
    return counts;
  }, [threads]);
  const hasMarkRead = Boolean(onMarkThreadsRead);
  const findThread = useCallback((threadId: string) => threadsRef.current.find((thread) => thread.thread_id === threadId), []);
  const viewRef = useRef({
    effectiveProjectFilter: null as string | null,
    listedIds: [] as string[],
    pinnedOrderIds: [] as string[],
    threadsByProject: new Map<string, ConversationThread[]>(),
  });
  const mainItemCacheRef = useRef(new Map<string, Cached<NavItem>>());
  const mainSectionCacheRef = useRef(new Map<string, Cached<NavSection>>());
  const activityItemCacheRef = useRef(new Map<string, Cached<NavItem>>());
  const activitySectionCacheRef = useRef(new Map<string, Cached<NavSection>>());
  const undoRef = useRef<{ snapshot: Map<string, InboxSnapshot>; expires: number; toastId: number } | null>(null);

  const restoreSnapshot = useCallback((snapshot: Map<string, InboxSnapshot>) => {
    updatePreferences((current) => {
      const settled = { ...current.settled_at };
      const snoozed = { ...current.snoozed_until };
      let pinned = [...current.pinned_ids];
      for (const [id, before] of snapshot) {
        if (before.settled) settled[id] = before.settled;
        else delete settled[id];
        if (before.snoozed) snoozed[id] = before.snoozed;
        else delete snoozed[id];
        const has = pinned.includes(id);
        if (before.pinned && !has) pinned.splice(Math.min(before.pinIndex, pinned.length), 0, id);
        if (!before.pinned && has) pinned = pinned.filter((item) => item !== id);
      }
      return { ...current, pinned_ids: pinned, settled_at: settled, snoozed_until: snoozed };
    });
  }, [updatePreferences]);

  const undoLastInboxChange = useCallback((): boolean => {
    const entry = undoRef.current;
    if (!entry || entry.expires < Date.now()) return false;
    undoRef.current = null;
    restoreSnapshot(entry.snapshot);
    toast({ title: "已撤销", tone: "neutral", duration: 1800 });
    return true;
  }, [restoreSnapshot]);

  const applyInboxChange = useCallback((ids: string[], change: InboxChange, options: { announce?: boolean } = {}) => {
    if (!ids.length) return;
    const current = latestPreferencesRef.current;
    const snapshot = new Map<string, InboxSnapshot>();
    for (const id of ids) {
      snapshot.set(id, {
        pinned: current.pinned_ids.includes(id),
        pinIndex: current.pinned_ids.indexOf(id),
        settled: current.settled_at[id],
        snoozed: current.snoozed_until[id],
      });
    }
    const now = Date.now();
    const liveIds = new Set(threadsRef.current.map((thread) => thread.thread_id));
    updatePreferences((prefs) => {
      const settled = pruneTimeMap(prefs.settled_at, liveIds);
      const snoozed = pruneTimeMap(prefs.snoozed_until, liveIds);
      let pinned = prefs.pinned_ids;
      for (const id of ids) {
        switch (change.kind) {
          case "snooze":
            snoozed[id] = change.until;
            delete settled[id];
            break;
          case "wake":
            delete snoozed[id];
            break;
          case "pin":
            if (!pinned.includes(id)) pinned = [...pinned, id];
            delete settled[id];
            delete snoozed[id];
            break;
          case "unpin":
            pinned = pinned.filter((item) => item !== id);
            break;
          default: {
            const exhaustive: never = change;
            return exhaustive;
          }
        }
      }
      return { ...prefs, pinned_ids: pinned, settled_at: settled, snoozed_until: snoozed };
    });
    setNowMs(now);
    if (options.announce === false) return;
    const subject = ids.length === 1
      ? `「${threadsRef.current.find((thread) => thread.thread_id === ids[0])?.title || "未命名对话"}」`
      : `${ids.length} 个对话`;
    const title = change.kind === "snooze" ? `${subject}将在${formatWakeTime(change.until)}提醒`
      : change.kind === "wake" ? `已唤醒${subject}`
        : change.kind === "pin" ? `已置顶${subject}`
          : `已取消置顶${subject}`;
    if (undoRef.current) {
      dismissToast(undoRef.current.toastId);
      undoRef.current = null;
    }
    const toastId = toast({
      title,
      icon: change.kind === "snooze" ? "clock" : undefined,
      duration: 5000,
      action: { label: "撤销", onClick: () => { undoLastInboxChange(); } },
    });
    undoRef.current = { snapshot, expires: Date.now() + UNDO_WINDOW_MS, toastId };
  }, [undoLastInboxChange, updatePreferences]);

  const snoozeThread = useCallback((threadId: string, until: number | null) => {
    applyInboxChange([threadId], until === null ? { kind: "wake" } : { kind: "snooze", until });
  }, [applyInboxChange]);


  const titleOf = useCallback((threadId: string) => (
    threadsRef.current.find((thread) => thread.thread_id === threadId)?.title || "未命名对话"
  ), []);
  const reportFailure = useCallback((prefix: string, error: unknown) => {
    toast({ title: `${prefix}：${threadActionMessage(error)}`, tone: "danger", duration: 6000 });
  }, []);

  const runLifecycleOps = useCallback(async (ops: { id: string; action: ThreadLifecycleAction; on?: boolean }[]) => {
    const failed: string[] = [];
    const done: { id: string; action: ThreadLifecycleAction }[] = [];
    for (const op of ops) {
      try {
        await changeThreadLifecycle(op.id, op.action, op.on === undefined ? {} : { on: op.on });
        done.push(op);
      } catch (error) {
        failed.push(`${titleOf(op.id)}：${threadActionMessage(error)}`);
      }
    }
    return { done, failed };
  }, [titleOf]);

  const serverUndoRef = useRef<{ ops: { id: string; action: ThreadLifecycleAction }[]; expires: number; toastId: number } | null>(null);
  const undoServerChange = useCallback(async (): Promise<boolean> => {
    const entry = serverUndoRef.current;
    if (!entry || entry.expires < Date.now()) return false;
    serverUndoRef.current = null;
    const { failed } = await runLifecycleOps(entry.ops);
    if (failed.length) {
      toast({ title: "撤销未完成", description: failed.join("\n"), tone: "danger", duration: 6000 });
    } else {
      toast({ title: "已撤销", tone: "neutral", duration: 1800 });
    }
    return true;
  }, [runLifecycleOps]);

  const applyServerChange = useCallback((ids: string[], change: "pin" | "unpin") => {
    if (!ids.length) return;
    updatePreferences((prefs) => {
      const settled = { ...prefs.settled_at };
      const snoozed = { ...prefs.snoozed_until };
      let pinned = prefs.pinned_ids;
      for (const id of ids) {
        delete settled[id];
        if (change !== "unpin") delete snoozed[id];
        if (change === "pin") {
          if (!pinned.includes(id)) pinned = [...pinned, id];
        } else {
          pinned = pinned.filter((item) => item !== id);
        }
      }
      return { ...prefs, pinned_ids: pinned, settled_at: settled, snoozed_until: snoozed };
    });
    setNowMs(Date.now());
    void runLifecycleOps(ids.map((id) => ({ id, action: change }))).then(({ done, failed }) => {
      if (done.length) {
        const subject = done.length === 1 ? `「${titleOf(done[0].id)}」` : `${done.length} 个对话`;
        const title = change === "pin" ? `已置顶${subject}` : `已取消置顶${subject}`;
        if (serverUndoRef.current) dismissToast(serverUndoRef.current.toastId);
        const reverse: ThreadLifecycleAction = change === "pin" ? "unpin" : "pin";
        const toastId = toast({
          title,
          duration: 5000,
          action: { label: "撤销", onClick: () => { void undoServerChange(); } },
        });
        serverUndoRef.current = { ops: done.map((op) => ({ id: op.id, action: reverse })), expires: Date.now() + UNDO_WINDOW_MS, toastId };
      }
      if (failed.length) {
        toast({
          title: failed.length === 1 ? failed[0] : `${failed.length} 个对话未能更新`,
          description: failed.length > 1 ? failed.join("\n") : undefined,
          tone: "danger",
          duration: 6000,
        });
      }
    });
  }, [runLifecycleOps, titleOf, undoServerChange, updatePreferences]);

  const togglePinned = useCallback((threadId: string) => {
    const thread = threadsRef.current.find((item) => item.thread_id === threadId);
    const pinned = thread?.control_lifecycle
      ? Boolean(thread.control_lifecycle.pinned)
      : latestPreferencesRef.current.pinned_ids.includes(threadId);
    applyServerChange([threadId], pinned ? "unpin" : "pin");
  }, [applyServerChange]);

  const toggleReadState = useCallback((threadId: string) => {
    const thread = threadsRef.current.find((item) => item.thread_id === threadId);
    if (!thread) return;
    const unread = Boolean(thread.state.unread);
    void changeThreadLifecycle(threadId, unread ? "mark_read" : "mark_unread")
      .then(() => toast({ title: unread ? `已将「${titleOf(threadId)}」标为已读` : `已将「${titleOf(threadId)}」标记为未读`, duration: 2000 }))
      .catch((error) => reportFailure("更新未读状态失败", error));
  }, [reportFailure, titleOf]);

  const toggleFollowUp = useCallback((threadId: string) => {
    const lifecycle = threadsRef.current.find((item) => item.thread_id === threadId)?.control_lifecycle;
    const on = !lifecycle?.follow_up;
    void changeThreadLifecycle(threadId, "follow_up", { on })
      .then(() => toast({ title: on ? `已将「${titleOf(threadId)}」加入待跟进` : `已将「${titleOf(threadId)}」移出待跟进`, duration: 2000 }))
      .catch((error) => reportFailure("更新待跟进失败", error));
  }, [reportFailure, titleOf]);

  const toggleParked = useCallback((threadId: string) => {
    const lifecycle = threadsRef.current.find((item) => item.thread_id === threadId)?.control_lifecycle;
    const on = !lifecycle?.parked;
    void changeThreadLifecycle(threadId, "park", { on })
      .then(() => toast({ title: on ? `已搁置「${titleOf(threadId)}」` : `已取消搁置「${titleOf(threadId)}」`, duration: 2000 }))
      .catch((error) => reportFailure("更新搁置状态失败", error));
  }, [reportFailure, titleOf]);

  const changeAutoSettle = useCallback((threadId: string, disabled: boolean) => {
    void changeThreadLifecycle(threadId, "keep", { on: disabled })
      .then(() => toast({ title: disabled ? "已停用此对话的自动收尾" : "已启用此对话的自动收尾", duration: 2000 }))
      .catch((error) => reportFailure("更新自动收尾失败", error));
  }, [reportFailure]);

  const exportBusyRef = useRef(new Set<string>());
  const exportThread = useCallback((threadId: string, format: "markdown" | "jsonl") => {
    if (exportBusyRef.current.has(threadId)) return;
    exportBusyRef.current.add(threadId);
    void downloadThreadExport(threadId, titleOf(threadId), format)
      .then(() => toast({ title: format === "jsonl" ? "已导出 JSONL" : "已导出 Markdown", icon: "download", duration: 2500 }))
      .catch((error) => reportFailure("导出失败", error))
      .finally(() => exportBusyRef.current.delete(threadId));
  }, [reportFailure, titleOf]);

  const mergeWorktreeBack = useCallback((threadId: string) => {
    void mergeThreadWorktree(threadId)
      .then((result) => toast({
        title: result.message || "已合并回项目目录",
        tone: result.outcome === "merged" ? "success" : "neutral",
        duration: 5000,
      }))
      .catch((error) => reportFailure("合并回项目目录失败", error));
  }, [reportFailure]);

  const regenerateTitleFor = useCallback((threadId: string) => {
    void regenerateThreadTitle(threadId)
      .then((title) => toast({ title: title ? `已生成新标题：${title}` : "正在重新生成标题", duration: 3000 }))
      .catch((error) => reportFailure("重新生成标题失败", error));
  }, [reportFailure]);

  const moveToProject = useCallback((threadId: string, projectId: string) => {
    void moveThreadToProject(threadId, projectId)
      .then((result) => toast({
        title: result.changed ? `已移动到「${result.project_name || "项目"}」` : "对话已在此项目中",
        description: result.changed ? "下次运行在新目录继续，仍可访问原项目目录" : undefined,
        tone: "success",
        duration: 3500,
      }))
      .catch((error) => reportFailure("移动对话失败", error));
  }, [reportFailure]);

  const [shareTarget, setShareTarget] = useState<string | null>(null);
  const [deleteTarget, setDeleteTarget] = useState<string | null>(null);
  const [deleting, setDeleting] = useState(false);
  const performDeleteThread = useCallback(async (threadId: string) => {
    setDeleting(true);
    try {
      await deleteConversationThread(threadId);
      toast({ title: `已删除「${titleOf(threadId)}」`, duration: 2500 });
      setDeleteTarget(null);
      callbacksRef.current.onThreadDeleted?.(threadId);
    } catch (error) {
      reportFailure("删除对话失败", error);
    } finally {
      setDeleting(false);
    }
  }, [reportFailure, titleOf]);
  const requestDeleteThread = useCallback((threadId: string) => {
    if ((readChatPreferences() as { skipDeleteConfirmation?: boolean }).skipDeleteConfirmation) {
      void performDeleteThread(threadId);
      return;
    }
    setDeleteTarget(threadId);
  }, [performDeleteThread]);

  const changeProjectFilter = useCallback((value: string | null) => {
    setProjectFilter(value);
    persistProjectFilter(value, preferencesScope);
  }, [preferencesScope]);

  const moveThread = useCallback((sourceId: string, targetId: string, visibleIds: string[]) => {
    updatePreferences((current) => ({ ...current, sort_mode: "manual", thread_order: moveBefore(
      [...visibleIds], sourceId, targetId) }));
  }, [updatePreferences]);

  const movePinnedThread = useCallback((sourceId: string, targetId: string, visibleIds: string[]) => {
    updatePreferences((current) => ({ ...current, pinned_sort_mode: "manual", pinned_ids: moveBefore(
      current.pinned_sort_mode === "manual" ? mergeOrder(current.pinned_ids, visibleIds) : [...visibleIds], sourceId, targetId) }));
  }, [updatePreferences]);

  const reorderListed = useCallback((sourceId: string, targetId: string) => {
    moveThread(sourceId, targetId, viewRef.current.listedIds);
  }, [moveThread]);

  const reorderPinned = useCallback((sourceId: string, targetId: string) => {
    movePinnedThread(sourceId, targetId, viewRef.current.pinnedOrderIds);
  }, [movePinnedThread]);

  const orderedProjects = useMemo(() => orderByIds(projects, projectOrder, (project) => project.project_id), [projects, projectOrder]);
  const orderedProjectsRef = useRef(orderedProjects);
  orderedProjectsRef.current = orderedProjects;
  const moveProject = useCallback((sourceSectionId: string, targetSectionId: string) => {
    const sourceId = sourceSectionId.replace(/^project:/, "");
    const targetId = targetSectionId.replace(/^project:/, "");
    const visibleIds = orderedProjectsRef.current.map((project) => project.project_id);
    updatePreferences((current) => ({ ...current, project_order: moveBefore(mergeOrder(current.project_order, visibleIds), sourceId, targetId) }));
  }, [updatePreferences]);
  const changePinnedSortMode = useCallback((next: SidebarPreferences["pinned_sort_mode"]) => updatePreferences((current) => ({ ...current, pinned_sort_mode: next })), [updatePreferences]);
  const changeSortMode = useCallback((next: SidebarPreferences["sort_mode"]) => updatePreferences((current) => ({ ...current, sort_mode: next })), [updatePreferences]);
  const changeGroupMode = useCallback((next: SidebarPreferences["group_mode"]) => updatePreferences((current) => ({ ...current, group_mode: next })), [updatePreferences]);

  const threadsById = useMemo(() => new Map(threads.map((thread) => [thread.thread_id, thread])), [threads]);
  const subagentActivity = useMemo(() => subagentActivityByRoot(threads), [threads]);

  const activeThreads = useMemo(() => {
    const manualRank = sortMode === "manual" ? new Map(threadOrder.map((id, index) => [id, index])) : null;
    const sortThreads = (items: ConversationThread[]) => items.sort((a, b) => {
      if (sortMode === "priority") {
        const rank = (thread: ConversationThread) => (
          thread.state.running_turn_id || subagentActivity.get(thread.thread_id)?.active ? 0
            : threadNeedsAction(thread) ? 1
              : thread.state.unread ? 2
                : 3
        );
        return rank(a) - rank(b);
      }
      if (manualRank) {
        return (manualRank.get(a.thread_id) ?? -1) -
          (manualRank.get(b.thread_id) ?? -1) || threadTimestamp(b) - threadTimestamp(a);
      }
      return String(b.updated_at || b.created_at || "").localeCompare(String(a.updated_at || a.created_at || ""));
    });

    return sortThreads(threads.filter((thread) => thread.state.status !== "archived"));
  }, [threads, sortMode, threadOrder, subagentActivity]);

  const projectsById = useMemo(() => new Map(projects.map((project) => [project.project_id, project])), [projects]);
  const projectLabels = useMemo(() => projectDisplayNames(projects), [projects]);
  const moveTargets = useMemo(() => projects
    .filter((project) => project.root_path && project.scope !== "src")
    .map((project) => ({ id: project.project_id, name: projectLabels.get(project.project_id) ?? project.name, path: project.root_path })), [projects, projectLabels]);
  const canMoveThreads = serverActions && !projectNavigationOnly;
  const acceptIntoProject = useCallback((projectId: string, threadId: string) => {
    const thread = findThread(threadId);
    if (!thread || thread.project_id === projectId) return;
    if (!movableThread(thread)) {
      toast({ title: "此对话不能移动到项目", tone: "warning", duration: 3000 });
      return;
    }
    const blocked = moveBlockedReason(thread, subagentActivity.get(threadId)?.active ?? 0);
    if (blocked) {
      toast({ title: `无法移动「${thread.title || "对话"}」`, description: blocked, tone: "warning", duration: 4000 });
      return;
    }
    moveToProject(threadId, projectId);
  }, [findThread, subagentActivity, moveToProject]);
  const effectiveProjectFilter = projectFilter && projectsById.has(projectFilter) ? projectFilter : null;

  const subagentPending = useMemo(() => subagentPendingByRoot(threads), [threads]);

  const inboxStates = useMemo(() => {
    const states = new Map<string, InboxState>();
    for (const thread of threads) {
      states.set(thread.thread_id, inboxStateOf(thread, settledAt, snoozedUntil, nowMs, subagentPending.has(thread.thread_id)));
    }
    return states;
  }, [threads, settledAt, snoozedUntil, nowMs, subagentPending]);

  const listInboxStates = useMemo(() => {
    const states = new Map<string, InboxState>();
    for (const [id, state] of inboxStates) states.set(id, state.placement === "settled" ? { ...state, placement: "active" } : state);
    return states;
  }, [inboxStates]);

  useEffect(() => {
    if (!activeThreadId || !inboxStates.get(activeThreadId)?.woke) return;
    applyInboxChange([activeThreadId], { kind: "wake" }, { announce: false });
  }, [activeThreadId, inboxStates, applyInboxChange]);

  const effectivePinnedIds = useMemo(() => {
    const pinned = threads.filter((thread) => (
      thread.control_lifecycle ? Boolean(thread.control_lifecycle.pinned) : pinnedIds.includes(thread.thread_id)
    )).map((thread) => thread.thread_id);
    const ordered = pinnedIds.filter((id) => pinned.includes(id));
    for (const id of pinned) if (!ordered.includes(id)) ordered.push(id);
    return ordered;
  }, [threads, pinnedIds]);
  const pinnedSet = useMemo(() => new Set(effectivePinnedIds), [effectivePinnedIds]);

  useEffect(() => {
    const next = new Map<string, SidebarThreadState>();
    for (const [id, state] of inboxStates) {
      next.set(id, { pinned: pinnedSet.has(id), placement: state.placement, snoozedUntil: state.snoozedUntil });
    }
    publishSidebarThreadStates(next, sidebarId);
  }, [inboxStates, pinnedSet, sidebarId]);

  useEffect(() => registerSidebarCommandHandler((threadId, command) => {
    if (command.kind === "filter-project") changeProjectFilter(command.projectId === effectiveProjectFilter ? null : command.projectId);
    else if (command.kind === "snooze") applyInboxChange([threadId], { kind: "snooze", until: command.until });
    else if (command.kind === "wake") applyInboxChange([threadId], { kind: "wake" });
    else if (command.kind === "pin" || command.kind === "unpin") applyServerChange([threadId], command.kind);
  }, sidebarId), [applyInboxChange, applyServerChange, changeProjectFilter, effectiveProjectFilter, sidebarId]);

  const { sidebarModelIcon } = useEngineLogoPreferences();
  const toItem = useCallback((t: ConversationThread): NavItem => {
    const threadId = t.thread_id;
    const inbox = inboxStates.get(t.thread_id);
    const lifecycle = t.control_lifecycle;
    const project = t.project_id ? projectsById.get(t.project_id) : undefined;
    const placement = inbox?.placement ?? "active";
    const archived = t.state.status === "archived";
    const ownNeedsAction = threadNeedsAction(t);
    const delegated = ownNeedsAction ? undefined : subagentPending.get(t.thread_id);
    const needsAction = ownNeedsAction || Boolean(delegated?.length);
    const moveProjects = canMoveThreads && movableThread(t) ? moveTargets.filter((target) => target.id !== t.project_id) : [];
    return {
      id: t.thread_id,
      label: displayThreadTitle(t.title) || `未命名${labels?.thread ?? "对话"}`,
      title: t.title || undefined,
      href: threadHref(t.thread_id),
      updatedAt: t.updated_at || t.created_at,
      engine: sidebarModelIcon ? t.runtime?.adapter_id || "" : undefined,
      status: t.state.status,
      running: Boolean(t.state.running_turn_id),
      unread: Boolean(t.state.unread) && t.thread_id !== activeThreadId,
      needsAction,
      pending: ownNeedsAction ? (threadHasActionableApproval(t) ? "approval" : "input") : delegated?.[0]?.kind,
      pendingNote: delegated?.length ? subagentPendingNote(delegated) : undefined,
      archived,
      failed: Boolean(t.state.last_error && Object.keys(t.state.last_error).length),
      errorText: errorTextOf(t),
      queueCount: t.state.queue_count || undefined,
      agentsActive: subagentActivity.get(threadId)?.active || undefined,
      agentsTotal: subagentActivity.get(threadId)?.total || undefined,
      pinned: pinnedSet.has(t.thread_id),
      projectId: project?.project_id,
      projectName: project ? projectLabels.get(project.project_id) ?? project.name : undefined,
      projectPath: project?.root_path || undefined,
      summary: t.summary || undefined,
      woke: Boolean(inbox?.woke),
      snoozedUntil: placement === "snoozed" ? inbox?.snoozedUntil : undefined,
      onPin: archived ? undefined : () => togglePinned(threadId),
      onSnooze: archived ? undefined : (until) => snoozeThread(threadId, until),
      onShare: serverActions && !projectNavigationOnly ? () => setShareTarget(threadId) : undefined,
      onRename: hasRename ? () => {
        const thread = findThread(threadId);
        if (thread) callbacksRef.current.onRenameThread?.(thread);
      } : undefined,
      onRenameCommit: hasRenameTitle ? (title) => callbacksRef.current.onRenameThreadTitle?.(threadId, title) : undefined,
      onFork: hasFork ? () => {
        const thread = findThread(threadId);
        if (thread) callbacksRef.current.onForkThread?.(thread);
      } : undefined,
      onArchive: hasArchive && !archived ? () => {
        const thread = findThread(threadId);
        if (thread) callbacksRef.current.onArchiveThread?.(thread);
      } : undefined,
      onUnarchive: hasUnarchive && archived ? () => {
        const thread = findThread(threadId);
        if (thread) callbacksRef.current.onUnarchiveThread?.(thread);
      } : undefined,
      followUp: Boolean(lifecycle?.follow_up),
      followUpNote: lifecycle?.follow_up_note || undefined,
      parked: Boolean(lifecycle?.parked),
      autoSettleDisabled: annotations[t.thread_id]?.auto_settle_disabled,
      pullRequests: annotations[t.thread_id]?.pull_requests?.length
        ? annotations[t.thread_id].pull_requests.map((link) => ({
          number: link.number, url: link.url, state: link.state, title: link.title, repository: link.repository,
        }))
        : undefined,
      worktree: t.state.lineage?.isolation === "worktree",
      onMarkReadToggle: serverActions ? () => toggleReadState(threadId) : undefined,
      onFollowUpToggle: serverActions ? () => toggleFollowUp(threadId) : undefined,
      onParkToggle: serverActions ? () => toggleParked(threadId) : undefined,
      onAutoSettleChange: serverActions ? (disabled) => changeAutoSettle(threadId, disabled) : undefined,
      onExport: serverActions ? (format) => exportThread(threadId, format) : undefined,
      onMergeWorktree: serverActions && t.state.lineage?.isolation === "worktree" ? () => mergeWorktreeBack(threadId) : undefined,
      onRegenerateTitle: serverActions ? () => regenerateTitleFor(threadId) : undefined,
      moveProjects: moveProjects.length && !archived ? moveProjects : undefined,
      moveBlockedReason: moveProjects.length ? moveBlockedReason(t, subagentActivity.get(threadId)?.active ?? 0) : undefined,
      onMoveToProject: moveProjects.length ? (projectId) => moveToProject(threadId, projectId) : undefined,
      onDelete: allowSidebarThreadLifecycle ? () => requestDeleteThread(threadId) : undefined,
      onNewInProject: project && hasNewInProject && !archived ? () => callbacksRef.current.onNewChatForProject?.(project.project_id) : undefined,
      onFilterProject: project ? () => changeProjectFilter(viewRef.current.effectiveProjectFilter === project.project_id ? null : project.project_id) : undefined,
    };
  }, [inboxStates, subagentPending, subagentActivity, projectsById, projectLabels, activeThreadId, pinnedSet, togglePinned, snoozeThread, hasRename, hasRenameTitle, hasFork, hasArchive, hasUnarchive, projectNavigationOnly, hasNewInProject, findThread, changeProjectFilter, threadHref, labels?.thread, sidebarModelIcon, annotations, moveTargets, canMoveThreads, serverActions, allowSidebarThreadLifecycle, toggleReadState, toggleFollowUp, toggleParked, changeAutoSettle, exportThread, mergeWorktreeBack, regenerateTitleFor, moveToProject, requestDeleteThread]);

  const mainView = useMemo(() => {
    const previousItems = mainItemCacheRef.current;
    const nextItems = new Map<string, Cached<NavItem>>();
    const previousSections = mainSectionCacheRef.current;
    const nextSections = new Map<string, Cached<NavSection>>();
    mainItemCacheRef.current = nextItems;
    mainSectionCacheRef.current = nextSections;
    const stableItem = (thread: ConversationThread) => reuseStable(previousItems, nextItems, thread.thread_id, toItem(thread));
    const stableSection = (section: NavSection, extra = "") => reuseStable(previousSections, nextSections, section.id || section.title, section, extra);

    const scoped = effectiveProjectFilter
      ? activeThreads.filter((thread) => thread.project_id === effectiveProjectFilter)
      : activeThreads;
    const busy = (thread: ConversationThread) => Boolean(thread.state.running_turn_id || subagentActivity.get(thread.thread_id)?.active);
    const topLevel = scoped.filter((thread) => !attentionOwnerId(thread, threadsById));
    const placementOf = (thread: ConversationThread) => inboxStates.get(thread.thread_id)?.placement ?? "active";
    const listed = topLevel.filter((thread) => placementOf(thread) !== "snoozed");
    const snoozed = topLevel.filter((thread) => placementOf(thread) === "snoozed")
      .sort((a, b) => (inboxStates.get(a.thread_id)?.snoozedUntil ?? 0) - (inboxStates.get(b.thread_id)?.snoozedUntil ?? 0));
    const archivedThreads = projectNavigationOnly ? [] : threads
      .filter((thread) => thread.state.status === "archived" && !attentionOwnerId(thread, threadsById)
        && (!effectiveProjectFilter || thread.project_id === effectiveProjectFilter))
      .sort((a, b) => threadTimestamp(b) - threadTimestamp(a));
    const pinnedRank = new Map(effectivePinnedIds.map((id, index) => [id, index]));
    const pinned = listed.filter((t) => pinnedSet.has(t.thread_id)).sort((a, b) => {
      if (pinnedSortMode === "manual") return (pinnedRank.get(a.thread_id) ?? 0) - (pinnedRank.get(b.thread_id) ?? 0);
      if (pinnedSortMode === "priority") return Number(busy(b)) - Number(busy(a));
      return String(b.updated_at || b.created_at || "").localeCompare(String(a.updated_at || a.created_at || ""));
    });
    const ordinary = listed.filter((t) => !pinnedSet.has(t.thread_id));

    const result: NavSection[] = [];
    const sectionExtras = new Map<string, string>();

    const tail: NavSection[] = [];
    if (snoozed.length) {
      tail.push({ id: "snoozed", title: `稍后提醒 · ${snoozed.length}`, kind: "snoozed", defaultCollapsed: true, items: snoozed.map(stableItem) });
    }
    if (archivedThreads.length) {
      tail.push({
        id: "archived",
        title: `已归档 · ${archivedThreads.length}`,
        kind: "archived",
        defaultCollapsed: true,
        pageSize: ARCHIVED_PAGE_SIZE,
        pageStep: ARCHIVED_PAGE_STEP,
        items: archivedThreads.map(stableItem),
      });
    }

    const listedIds = listed.map((thread) => thread.thread_id);
    const pinnedOrderIds = pinned.map((thread) => thread.thread_id);

    const toItems = (items: ConversationThread[], group: "listed" | "pinned") => {
      const reorder = group === "pinned" ? reorderPinned : reorderListed;
      return items.map((thread, index): NavItem => {
        const threadId = thread.thread_id;
        const previousId = index > 0 ? items[index - 1].thread_id : undefined;
        const nextId = index < items.length - 1 ? items[index + 1].thread_id : undefined;
        return reuseStable(previousItems, nextItems, threadId, {
          ...toItem(thread),
          onMoveUp: previousId ? () => reorder(threadId, previousId) : undefined,
          onMoveDown: nextId ? () => reorder(threadId, nextId) : undefined,
        }, `${group}|${previousId ?? ""}|${nextId ?? ""}`);
      });
    };

    const chronological = (idPrefix: string, title: string, items: ConversationThread[]): NavSection[] => {
      if (sortMode !== "updated") {
        return [{ id: idPrefix, title, kind: "section", items: toItems(items, "listed"), onReorderItems: reorderListed }];
      }
      const now = new Date();
      const buckets = new Map<TimeBucket, ConversationThread[]>();
      for (const thread of items) {
        const bucket = timeBucketOf(threadTimestamp(thread), now);
        const list = buckets.get(bucket);
        if (list) list.push(thread);
        else buckets.set(bucket, [thread]);
      }
      return TIME_BUCKETS.filter((bucket) => buckets.has(bucket)).map((bucket) => ({
        id: `${idPrefix}:${bucket}`,
        title: timeBucketLabel(bucket),
        kind: "time",
        items: toItems(buckets.get(bucket) || [], "listed"),
        onReorderItems: reorderListed,
      }));
    };

    const pinnedSection: NavSection = {
      id: "pinned",
      title: "置顶",
      kind: "pinned",
      items: toItems(pinned, "pinned"),
      sortMode: pinnedSortMode,
      onSortChange: changePinnedSortMode,
      onReorderItems: reorderPinned,
    };

    const threadsByProject = new Map<string, ConversationThread[]>();

    if (groupMode === "list") {
      result.push(pinnedSection, ...chronological("all", `全部${labels?.thread ?? "对话"}`, ordinary), ...tail);
    } else {
      result.push(pinnedSection);

      for (const thread of ordinary) {
        if (!thread.project_id) continue;
        const list = threadsByProject.get(thread.project_id);
        if (list) list.push(thread);
        else threadsByProject.set(thread.project_id, [thread]);
      }

      for (const [projectIndex, project] of orderedProjects.entries()) {
        if (effectiveProjectFilter && project.project_id !== effectiveProjectFilter) continue;
        const projectId = project.project_id;
        const projectThreads = threadsByProject.get(projectId) ?? [];
        const previousProjectId = projectIndex > 0 ? orderedProjects[projectIndex - 1].project_id : undefined;
        const nextProjectId = projectIndex < orderedProjects.length - 1 ? orderedProjects[projectIndex + 1].project_id : undefined;
        const sectionId = `project:${projectId}`;
        sectionExtras.set(sectionId, `${previousProjectId ?? ""}|${nextProjectId ?? ""}`);
        result.push({
          id: sectionId,
          title: projectLabels.get(projectId) ?? project.name,
          subtitle: project.root_path || (projectNavigationOnly ? "SRC 研究项目（无本地目录）" : "独立研究项目（无本地工作目录）"),
          kind: "folder",
          empty: !effectiveProjectFilter && !liveThreadCounts.get(projectId),
          previewLimit: PROJECT_THREAD_PREVIEW_LIMIT,
          emptyLabel: `暂无${labels?.thread ?? "对话"}`,
          running: projectThreads.some(busy),
          onNewChat: hasNewInProject ? () => callbacksRef.current.onNewChatForProject?.(projectId) : undefined,
          onArchiveAll: hasArchiveProject || hasArchive
            ? () => {
              const current = viewRef.current.threadsByProject.get(projectId) ?? [];
              const { onArchiveProjectThreads: archiveAll, onArchiveThread: archiveOne } = callbacksRef.current;
              if (archiveAll) archiveAll(current);
              else if (archiveOne) current.forEach(archiveOne);
            }
            : undefined,
          onDelete: hasDeleteProject
            ? () => {
              const current = orderedProjectsRef.current.find((row) => row.project_id === projectId);
              if (current) callbacksRef.current.onDeleteProject?.(current);
            }
            : undefined,
          liveThreadCount: liveThreadCounts.get(projectId) || 0,
          onMoveUp: previousProjectId ? () => moveProject(sectionId, `project:${previousProjectId}`) : undefined,
          onMoveDown: nextProjectId ? () => moveProject(sectionId, `project:${nextProjectId}`) : undefined,
          onReorderSection: moveProject,
          items: toItems(projectThreads, "listed"),
          onReorderItems: reorderListed,
          onAcceptItem: canMoveThreads && project.root_path && project.scope !== "src"
            ? (itemId) => acceptIntoProject(projectId, itemId)
            : undefined,
        });
      }

      const projectIds = new Set(orderedProjects.map((project) => project.project_id));
      const looseThreads = ordinary.filter((thread) => !thread.project_id || !projectIds.has(thread.project_id));
      if (!effectiveProjectFilter) result.push(...chronological("recent", `最近${labels?.thread ?? "对话"}`, looseThreads));
      result.push(...tail);
    }

    return {
      sections: result.map((section) => stableSection(section, sectionExtras.get(section.id || "") ?? "")),
      listedIds,
      pinnedOrderIds,
      threadsByProject,
    };
  }, [activeThreads, threads, threadsById, subagentActivity, inboxStates, toItem, effectiveProjectFilter, groupMode, sortMode, dayStamp, orderedProjects, projectLabels, hasArchiveProject, hasArchive, hasNewInProject, hasDeleteProject, projectNavigationOnly, liveThreadCounts, effectivePinnedIds, pinnedSet, pinnedSortMode, reorderListed, reorderPinned, moveProject, changePinnedSortMode, labels?.thread, canMoveThreads, acceptIntoProject]);
  const sections = mainView.sections;
  viewRef.current = {
    effectiveProjectFilter,
    listedIds: mainView.listedIds,
    pinnedOrderIds: mainView.pinnedOrderIds,
    threadsByProject: mainView.threadsByProject,
  };

  const navActiveId = useMemo(() => {
    const active = activeThreadId ? threadsById.get(activeThreadId) : undefined;
    if (!active) return activeThreadId;
    return attentionOwnerId(active, threadsById) || activeThreadId;
  }, [activeThreadId, threadsById]);

  useEffect(() => {
    if (!activityView || !preferenceScope || loading) return;
    const byId = new Map(threads.map((thread) => [thread.thread_id, thread]));
    const active = activeThreadId ? byId.get(activeThreadId) : undefined;
    const activeOwner = active ? attentionOwnerId(active, byId) || active.thread_id : "";
    const eligible = threads.filter((thread) => thread.state.status !== "archived" && !attentionOwnerId(thread, byId));
    const eligibleIds = new Set(eligible.map((thread) => thread.thread_id));
    setActivityPriorityIds((previous) => {
      const next = new Set(previous.filter((id) => eligibleIds.has(id)));
      for (const thread of eligible) {
        if (thread.thread_id === activeOwner || threadHasAttention(thread) || thread.state.running_turn_id || subagentPending.has(thread.thread_id) || subagentActivity.get(thread.thread_id)?.active) next.add(thread.thread_id);
      }
      if (next.size === previous.length && previous.every((id) => next.has(id))) return previous;
      const ids = [...next];
      persistStringList(scopedKey(ACTIVITY_PRIORITY_KEY, preferencesScope), ids);
      return ids;
    });
  }, [activityView, preferenceScope, preferencesScope, threads, activeThreadId, subagentPending, subagentActivity, loading]);

  const inbox = useMemo(() => {
    const previousItems = activityItemCacheRef.current;
    const nextItems = new Map<string, Cached<NavItem>>();
    const previousSections = activitySectionCacheRef.current;
    const nextSections = new Map<string, Cached<NavSection>>();
    activityItemCacheRef.current = nextItems;
    activitySectionCacheRef.current = nextSections;
    const projectNames = new Map(projects.map((project) => [project.project_id, project.name]));
    const activity = buildSidebarActivity({
      threads, activeThreadId: activeThreadId || "", pinnedIds, inboxStates: listInboxStates, subagentPending, subagentActivity,
      prefs: activityPrefs, clearedAt: activityClearedAt, searchQuery: "", projectId: effectiveProjectFilter,
      retainedPriorityIds: activityPriorityIds,
    });

    const toActivityItem = (thread: ConversationThread): NavItem => reuseStable(previousItems, nextItems, thread.thread_id, {
      ...toItem(thread),
      subtitle: thread.summary
        || (thread.project_id ? projectNames.get(thread.project_id) || "未知项目" : "未归入项目"),
    });

    const result: NavSection[] = [];
    if (activityPrefs.showPriority) {
      result.push({
        id: "activity-priority", title: "优先级", kind: "activity", items: activity.priority.map(toActivityItem),
        emptyLabel: "暂无优先事项，待处理和未读动态会出现在这里",
      });
    }
    if (activity.pinned.length) result.push({ id: "activity-pinned", title: "置顶", kind: "activity", items: activity.pinned.map(toActivityItem) });
    const now = new Date();
    const buckets = new Map<TimeBucket, ConversationThread[]>();
    for (const thread of activity.recent) {
      const bucket = timeBucketOf(threadTimestamp(thread), now);
      const list = buckets.get(bucket);
      if (list) list.push(thread);
      else buckets.set(bucket, [thread]);
    }
    for (const bucket of TIME_BUCKETS) {
      const items = buckets.get(bucket);
      if (items?.length) result.push({ id: `activity-time:${bucket}`, title: timeBucketLabel(bucket), kind: "activity", items: items.map(toActivityItem) });
    }
    if (!result.length) {
      result.push({
        id: "activity-empty",
        title: "活动",
        kind: "activity",
        emptyLabel: activityClearedAt ? "已读对话已清除，新的动态会出现在这里" : "还没有对话",
        items: [],
      });
    }
    return {
      sections: result.map((section) => reuseStable(previousSections, nextSections, section.id || section.title, section)),
      count: activity.count,
      unreadIds: activity.unreadIds,
      readCount: activity.readCount,
      clearableIds: activity.clearableIds,
    };
  }, [threads, projects, activeThreadId, pinnedIds, listInboxStates, subagentPending, subagentActivity, toItem, activityPrefs, activityClearedAt, dayStamp, effectiveProjectFilter, activityPriorityIds]);

  const updateActivityPrefs = useCallback((patch: Partial<ActivityPrefs>) => {
    setActivityPrefs((current) => {
      const next = { ...current, ...patch };
      persistActivityPrefs(next, preferencesScope);
      return next;
    });
  }, [preferencesScope]);

  const clearActivityRead = useCallback((at: number) => {
    setActivityClearedAt(at);
    persistActivityClearedAt(at, preferencesScope);
  }, [preferencesScope]);

  const unreadIds = inbox.unreadIds;
  const activityOptions = useMemo(() => ({
    ...activityPrefs,
    onShowChange: (key: keyof ActivityPrefs, value: boolean) => updateActivityPrefs({ [key]: value }),
    unreadCount: unreadIds.length,
    onMarkAllRead: hasMarkRead ? () => callbacksRef.current.onMarkThreadsRead?.(unreadIds) : undefined,
    readCount: inbox.readCount,
    onClearRead: () => {
      const cleared = new Set(inbox.clearableIds);
      setActivityPriorityIds((current) => {
        const next = current.filter((id) => !cleared.has(id));
        persistStringList(scopedKey(ACTIVITY_PRIORITY_KEY, preferencesScope), next);
        return next;
      });
      clearActivityRead(Date.now());
    },
    onRestoreDefaults: () => {
      updateActivityPrefs(DEFAULT_ACTIVITY_PREFS);
      clearActivityRead(0);
    },
  }), [activityPrefs, updateActivityPrefs, unreadIds, hasMarkRead, inbox.readCount, inbox.clearableIds, clearActivityRead, preferencesScope]);

  const projectFilterProp = useMemo<SidebarProjectFilter | undefined>(() => {
    if (!projects.length) return undefined;
    const counts = new Map<string, number>();
    for (const thread of threads) {
      if (thread.state.status === "archived" || !thread.project_id || attentionOwnerId(thread, threadsById)) continue;
      counts.set(thread.project_id, (counts.get(thread.project_id) || 0) + 1);
    }
    return {
      options: orderedProjects.map((project) => ({
        id: project.project_id,
        name: projectLabels.get(project.project_id) ?? project.name,
        path: project.root_path || undefined,
        count: counts.get(project.project_id) || 0,
      })),
      value: effectiveProjectFilter,
      onChange: changeProjectFilter,
    };
  }, [projects.length, threads, threadsById, orderedProjects, projectLabels, effectiveProjectFilter, changeProjectFilter]);

  const bulkActions = useMemo<SidebarBulkActions>(() => ({
    pin: (ids) => {
      const allPinned = ids.every((id) => pinnedSet.has(id));
      applyServerChange(ids, allPinned ? "unpin" : "pin");
    },
    snooze: (ids, until) => applyInboxChange(ids, { kind: "snooze", until }),
    archive: hasArchiveProject
      ? (ids) => {
        const selected = new Set(ids);
        callbacksRef.current.onArchiveProjectThreads?.(threadsRef.current.filter((thread) => selected.has(thread.thread_id)));
      }
      : undefined,
  }), [applyInboxChange, applyServerChange, pinnedSet, hasArchiveProject]);

  const toggleActivityView = useCallback(() => setActivityView((current) => !current), []);
  const selectThread = useCallback((threadId: string) => callbacksRef.current.onSelectThread(threadId), []);
  const startNewChat = useCallback(() => callbacksRef.current.onNewChat(), []);
  const createFolder = useCallback(() => callbacksRef.current.onCreateFolder?.(), []);
  const emptyProjects = useMemo(
    () => orderedProjects.filter((project) => !liveThreadCounts.get(project.project_id)),
    [orderedProjects, liveThreadCounts],
  );
  const emptyProjectsRef = useRef(emptyProjects);
  emptyProjectsRef.current = emptyProjects;
  const deleteEmptyFolders = useCallback(() => callbacksRef.current.onDeleteEmptyProjects?.(emptyProjectsRef.current), []);
  useEffect(() => {
    const inTextField = (target: EventTarget | null) => target instanceof HTMLElement
      && (target.tagName === "INPUT" || target.tagName === "TEXTAREA" || target.isContentEditable || Boolean(target.closest("[data-c34-terminal]")));
    const onKey = (event: KeyboardEvent) => {
      if (event.isComposing || event.defaultPrevented) return;
      const mod = event.metaKey || event.ctrlKey;
      if (!mod || event.altKey) return;
      if (event.shiftKey && (event.code === "KeyS" || event.code === "KeyP") && navActiveId) {
        event.preventDefault();
        if (event.code === "KeyS") {
          const thread = findThread(navActiveId);
          if (thread?.state.status === "archived") {
            if (hasUnarchive) callbacksRef.current.onUnarchiveThread?.(thread);
          } else if (thread && hasArchive) {
            callbacksRef.current.onArchiveThread?.(thread);
          }
        } else togglePinned(navActiveId);
        return;
      }
      if (!event.shiftKey && event.code === "KeyZ" && !inTextField(event.target)) {
        if (serverUndoRef.current && serverUndoRef.current.expires >= Date.now()) {
          event.preventDefault();
          void undoServerChange();
        } else if (undoLastInboxChange()) event.preventDefault();
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [navActiveId, findThread, hasArchive, hasUnarchive, togglePinned, undoLastInboxChange, undoServerChange]);

  const mobileOpen = className.split(/\s+/).includes("open");
  const drawerHidden = mobile ? !mobileOpen : collapsed;

  const mobileModal = mobile && mobileOpen;

  return (
    <aside
      ref={asideRef}
      {...{ [REFLOW_PANEL_ATTR]: "" }}
      className={`ai-conv-sidebar cx-sidebar flex h-full flex-col select-none ${
        resizing ? "resizing" : ""
      } ${className}`}
      id={sidebarId}
      data-collapsed={collapsed ? "true" : "false"}
      role={mobileModal ? "dialog" : undefined}
      aria-modal={mobileModal ? true : undefined}
      tabIndex={mobileModal ? -1 : undefined}
      aria-label={labels?.title ?? "对话导航"}
      aria-hidden={drawerHidden || undefined}
      inert={drawerHidden ? true : undefined}
    >
      {preferencesError ? <div role="alert" className="mx-2 mt-2 rounded-lg border border-cx-border p-2 text-cx-xs text-cx-warning">
        <details><summary>侧栏偏好尚未同步</summary><p className="mt-1 whitespace-pre-wrap break-words">{preferencesError}</p></details>
        <button type="button" className="mt-1 rounded px-2 py-1 text-cx-accent focus-visible:outline-2" onClick={() => void retryPreferences()}>重试保存</button>
      </div> : null}
      <SidebarNav
        labels={labels}
        storageNamespace={preferencesScope === "src" ? "src" : undefined}
        sections={sections}
        activitySections={inbox.sections}
        activityView={activityView}
        activityBadge={inbox.count}
        onToggleActivityView={toggleActivityView}
        activityOptions={activityOptions}
        projectFilter={projectFilterProp}
        bulkActions={bulkActions}
        activeId={navActiveId}
        onSelect={selectThread}
        onNewChat={startNewChat}
        onCreateFolder={hasCreateFolder ? createFolder : undefined}
        onDeleteEmptyFolders={hasDeleteEmptyProjects ? deleteEmptyFolders : undefined}
        emptyFolderCount={emptyProjects.length}
        onOpenSearch={onOpenSearch}
        sortMode={sortMode}
        onSortChange={changeSortMode}
        groupMode={groupMode}
        onGroupChange={changeGroupMode}
        collapsed={false}
        loading={loading}
        paneWorkspace={paneWorkspace}
        paneMap={paneMap}
        onOpenInSplit={onOpenThreadInSplit}
        canOpenInSplit={canOpenInSplit}
      />
      {projectNavigationOnly ? (
        <div className="border-t border-cx-border-subtle px-3 py-2 text-cx-2xs text-cx-fg-4">
          仅保留研究导航、置顶与搜索；归档、删除等研究生命周期请在 SRC 任务工作台内操作。
        </div>
      ) : null}
      {!collapsed ? (
        <ResizeHandle
          side="right"
          value={width}
          min={RAIL_WIDTH_MIN}
          max={maxWidth}
          onChange={resizeTo}
          onRawChange={onResizeRaw}
          onReset={() => resizeTo(RAIL_WIDTH_DEFAULT)}
          onDragStateChange={onResizeDrag}
          label="拖拽调整对话列表宽度"
          className="ai-conv-sidebar-resizer"
        />
      ) : null}
      {shareTarget ? <ShareDialog open threadId={shareTarget} onClose={() => setShareTarget(null)} /> : null}
      <Dialog
        open={deleteTarget !== null}
        onOpenChange={(open) => { if (!open && !deleting) setDeleteTarget(null); }}
        title="删除对话？"
        description={deleteTarget ? `将永久删除「${titleOf(deleteTarget)}」及其全部历史记录，无法恢复。` : undefined}
        tone="danger"
        icon="trash"
        size="sm"
        dismissable={!deleting}
        footer={(
          <>
            <Button variant="ghost" disabled={deleting} onClick={() => setDeleteTarget(null)}>取消</Button>
            <Button variant="danger" loading={deleting} onClick={() => { if (deleteTarget) void performDeleteThread(deleteTarget); }}>删除</Button>
          </>
        )}
      />
    </aside>
  );
});
