export interface ThreadRouteContext {
  thread_id: string;
  mode?: string | null;
  src_task_id?: string | null;
  lineage?: {
    parent_thread_id?: string | null;
    root_thread_id?: string | null;
  } | null;
}

export function resolveConversationRoute(
  target: ThreadRouteContext,
  options?: {
    fallbackThread?: Omit<ThreadRouteContext, "thread_id"> | null;
    srcTaskId?: string | null;
    preserveSubagentQuery?: boolean;
  },
): string {
  const srcTaskId = String(
    target.src_task_id || options?.srcTaskId || options?.fallbackThread?.src_task_id || "",
  ).trim();
  if (srcTaskId) {
    const base = `/src/tasks/${encodeURIComponent(srcTaskId)}`;
    const lineage = target.lineage ?? options?.fallbackThread?.lineage;
    if (
      options?.preserveSubagentQuery
      && lineage?.parent_thread_id
      && lineage?.root_thread_id
      && lineage.root_thread_id !== target.thread_id
    ) {
      return `${base}?agent=${encodeURIComponent(target.thread_id)}`;
    }
    return base;
  }
  const mode = String(target.mode || options?.fallbackThread?.mode || "").trim();
  if (mode === "src") return "/src";
  return `/chat/${encodeURIComponent(target.thread_id)}`;
}

export function shouldSkipNotificationNavigation(
  currentPathname: string,
  currentFullHref: string,
  targetRoute: string,
): boolean {
  if (currentFullHref === targetRoute) return true;
  if (!targetRoute.includes("?") && !targetRoute.includes("#") && currentPathname === targetRoute) {
    return true;
  }
  return false;
}
