"use client";

import { useEffect, useState, type ReactNode } from "react";
import { cn } from "@/lib/cn";
import { apiFetch } from "@/lib/useRun";
import type { ConversationView } from "@/lib/useConversation";
import type { ConversationToolRecord } from "@/components/conversation/conversationEventViews";
import type { DrawerDetailPayload } from "@/components/conversation/ConversationDetailsDrawer";
import type { Tone } from "@muteki/ui";
import type { IconName } from "@muteki/ui";
import { previewKindFromName } from "@/lib/resourcePreview";

export function SurfaceToolbar({ children, className }: { children: ReactNode; className?: string }) {
  return (
    <div className={cn("flex h-10 shrink-0 items-center gap-1 border-b border-cx-border-subtle px-3", className)}>
      {children}
    </div>
  );
}

export function SectionHeader({ title, count, action, className }: { title: ReactNode; count?: number | string; action?: ReactNode; className?: string }) {
  return (
    <div className={cn("flex h-7 items-center justify-between gap-2 px-1", className)}>
      <h3 className="flex items-center gap-1.5 text-cx-xs font-medium text-cx-fg-3">
        {title}
        {count !== undefined ? <span className="cx-tabular text-cx-fg-4">{count}</span> : null}
      </h3>
      {action}
    </div>
  );
}

export async function surfaceJson<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await apiFetch(path, init);
  const data = await response.json().catch(() => ({}));
  if (!response.ok) {
    const message = data?.error?.message || data?.detail || `请求失败（${response.status}）`;
    throw new Error(String(message));
  }
  return data as T;
}

export function formatBytes(size?: number | null): string {
  if (typeof size !== "number" || !Number.isFinite(size) || size < 0) return "";
  if (size < 1024) return `${size} B`;
  if (size < 1024 * 1024) return `${(size / 1024).toFixed(size >= 10 * 1024 ? 0 : 1)} KB`;
  return `${(size / (1024 * 1024)).toFixed(1)} MB`;
}

export function relativeTime(input: string | number | null | undefined, now = Date.now()): string {
  if (input === null || input === undefined || input === "") return "";
  const time = typeof input === "number" ? input : new Date(input).getTime();
  if (!Number.isFinite(time)) return "";
  const diff = Math.max(0, (now - time) / 1000);
  if (diff < 45) return "刚刚";
  if (diff < 3_600) return `${Math.max(1, Math.floor(diff / 60))} 分钟前`;
  if (diff < 86_400) return `${Math.floor(diff / 3_600)} 小时前`;
  if (diff < 86_400 * 30) return `${Math.floor(diff / 86_400)} 天前`;
  return new Date(time).toLocaleDateString();
}

export function useNow(active: boolean, intervalMs = 30_000): number {
  const [now, setNow] = useState(() => Date.now());
  useEffect(() => {
    if (!active) return;
    setNow(Date.now());
    const timer = window.setInterval(() => setNow(Date.now()), intervalMs);
    return () => window.clearInterval(timer);
  }, [active, intervalMs]);
  return now;
}

export function toolPayload(record: ConversationToolRecord): DrawerDetailPayload {
  const isTerminal = /^(shell|exec_command|terminal|bash)$/i.test(record.name);
  return {
    type: record.status === "failed" ? "error" : "tool",
    title: record.title || record.name,
    subtitle: record.turnId || record.occurredAt,
    status: record.status,
    toolName: record.name,
    input: record.argsSummary,
    output: isTerminal ? undefined : record.outputSummary,
    outputUnavailable: record.outputUnavailable,
    terminalOutput: isTerminal ? record.outputSummary : undefined,
    error: record.error,
  };
}

export type ConversationArtifact = NonNullable<ConversationView["artifacts"]>[number];

export function isDiffArtifact(artifact: ConversationArtifact): boolean {
  return artifact.kind === "conversation.diff" || Boolean(artifact.name?.endsWith(".diff"));
}

export function artifactPayload(view: ConversationView, artifact: ConversationArtifact): DrawerDetailPayload {
  const isDiff = isDiffArtifact(artifact);
  return {
    type: isDiff && Boolean(artifact.artifact_id) ? "diff" : "artifact",
    title: artifact.name || "Artifact",
    subtitle: artifact.artifact_id || "来源附件需重选原文件",
    artifact: {
      artifactId: artifact.artifact_id,
      name: artifact.name,
      kind: artifact.kind,
      mediaType: artifact.media_type,
      size: artifact.size,
      threadId: view.thread.thread_id,
    },
    ...(isDiff ? { diff: { file: artifact.name || "conversation.diff" } } : {}),
  };
}

export function statusPresentation(view: ConversationView): { label: string; tone: Tone; running: boolean } {
  if (view.state.running_turn_id) return { label: "执行中", tone: "running", running: true };
  if (view.state.last_error && Object.keys(view.state.last_error).length > 0) return { label: "失败", tone: "danger", running: false };
  const lastStatus = String(view.turns.at(-1)?.status || "").toLowerCase();
  if (lastStatus === "failed") return { label: "失败", tone: "danger", running: false };
  if (["cancelled", "canceled"].includes(lastStatus)) return { label: "已取消", tone: "neutral", running: false };
  if (["interrupted", "aborted"].includes(lastStatus)) return { label: "已中断", tone: "neutral", running: false };
  if (lastStatus === "completed") return { label: "已完成", tone: "success", running: false };
  return { label: "就绪", tone: "neutral", running: false };
}

export function formatRunDuration(fromIso: string | null | undefined, now: number): string {
  const start = fromIso ? new Date(fromIso).getTime() : NaN;
  if (!Number.isFinite(start)) return "";
  const minutes = Math.max(0, Math.floor((now - start) / 60_000));
  if (minutes < 1) return "不到 1 分钟";
  if (minutes < 60) return `${minutes} 分钟`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return minutes % 60 ? `${hours} 小时 ${minutes % 60} 分钟` : `${hours} 小时`;
  return `${Math.floor(hours / 24)} 天`;
}

export function workspaceLabel(view: ConversationView): string {
  const root = view.workspace?.root_path?.replace(/\/$/, "") || "";
  const mode = String(view.workspace?.settings?.mode || "");
  if (mode === "new_worktree" || mode === "existing_worktree") return root.split("/").filter(Boolean).at(-1) || "Git worktree";
  if (view.workspace?.kind === "isolated") return "沙箱工作区";
  if (root) return root.split("/").filter(Boolean).at(-1) || root;
  if (view.workspace?.kind === "git") return "Git 工作区";
  if (view.workspace?.kind === "local") return "本地工作区";
  return "未绑定工作区";
}

export function workspaceKindLabel(view: ConversationView): string {
  const mode = String(view.workspace?.settings?.mode || "");
  if (mode === "new_worktree") return "新建 worktree";
  if (mode === "existing_worktree") return "已有 worktree";
  if (mode === "shared_checkout") return "主检出";
  if (view.workspace?.kind === "isolated") return "独立";
  if (view.workspace?.kind === "git") return "Git";
  if (view.workspace?.kind === "local") return "本地";
  return "未绑定";
}

const IS_MAC = typeof navigator !== "undefined" && /Mac|iPhone|iPad/.test(navigator.platform || navigator.userAgent);

export function openExecutionLog() {
  if (typeof window === "undefined") return;
  const claimed = !window.dispatchEvent(new CustomEvent("muteki:open-execution-log", { cancelable: true }));
  if (claimed) return;
  document.dispatchEvent(new KeyboardEvent("keydown", {
    key: "j",
    code: "KeyJ",
    metaKey: IS_MAC,
    ctrlKey: !IS_MAC,
    bubbles: true,
    cancelable: true,
  }));
}

export function fileIconFor(name: string): IconName {
  const kind = previewKindFromName(name);
  switch (kind) {
    case "image":
      return "image";
    case "pdf":
      return "book";
    case "markdown":
      return "pilcrow";
    case "html":
    case "code":
      return "fileCode";
    case "text":
    case "binary":
    case "too_large":
    case "missing":
      return "file";
    default: {
      const exhaustive: never = kind;
      return exhaustive;
    }
  }
}

export function parentPath(path: string): string {
  return path.split("/").filter(Boolean).slice(0, -1).join("/");
}
