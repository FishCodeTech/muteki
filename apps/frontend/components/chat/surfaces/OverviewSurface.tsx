"use client";

import { useEffect, useMemo, useState, type ReactNode } from "react";
import { cn } from "@/lib/cn";
import { Icon, type IconName } from "@muteki/ui";
import { Callout, CopyButton, DiffStat, ScrollArea, Spinner } from "@muteki/ui";
import type { SurfaceProps } from "@/components/chat/panel/types";
import { chatPanel } from "@/lib/chatPanelStore";
import { conversationErrorMessage, isBrowserTool } from "@/components/conversation/conversationEventViews";
import {
  allCredentialModels,
  fetchConversationCredentials,
  type ConversationCredential,
  type ConversationView,
  type ProjectGitStatus,
} from "@/lib/useConversation";
import { engineDisplayName, engineForAdapter, readyCatalog, useProviderDescriptors } from "@/lib/providerDescriptors";
import { useSharedGitStatus } from "@/lib/threadGitStatusStore";
import { useWorktreeChanges, worktreeChangesRevision } from "@/lib/threadWorktreeChangesStore";
import {
  SectionHeader,
  artifactPayload,
  formatBytes,
  formatRunDuration,
  isDiffArtifact,
  openExecutionLog,
  relativeTime,
  toolPayload,
  useNow,
  workspaceKindLabel,
  workspaceLabel,
  type ConversationArtifact,
} from "./shared";

function Row({
  icon,
  title,
  subtitle,
  onClick,
  trailing,
  tone = "default",
  leading,
  selected,
}: {
  icon: IconName;
  title: ReactNode;
  subtitle?: ReactNode;
  onClick?: () => void;
  trailing?: ReactNode;
  tone?: "default" | "running" | "accent";
  leading?: ReactNode;
  selected?: boolean;
}) {
  const lead = leading ?? (
    <span
      className={cn(
        "grid size-8 shrink-0 place-items-center rounded-lg",
        tone === "running" ? "bg-cx-accent-soft text-cx-accent" : tone === "accent" ? "bg-cx-accent-soft text-cx-accent" : "bg-cx-hover text-cx-fg-3",
      )}
    >
      {tone === "running" ? <Spinner size={14} /> : <Icon name={icon} size={16} />}
    </span>
  );
  const text = (
    <span className="flex min-w-0 flex-1 flex-col text-left">
      <span className="truncate text-cx-sm font-medium text-cx-fg">{title}</span>
      {subtitle ? <span className="truncate text-cx-xs text-cx-fg-4">{subtitle}</span> : null}
    </span>
  );
  const tail = trailing ?? (onClick ? <Icon name="chevronRight" size={14} className="shrink-0 text-cx-fg-4" /> : null);
  if (leading === undefined && trailing === undefined) {
    if (!onClick) return <div className="flex items-center gap-3 rounded-xl px-2 py-1.5">{lead}{text}{tail}</div>;
    return (
      <button type="button" onClick={onClick} className="cx-press flex w-full items-center gap-3 rounded-xl px-2 py-1.5 text-left transition-colors hover:bg-cx-hover">
        {lead}
        {text}
        {tail}
      </button>
    );
  }
  const rowCls = cn("relative flex items-center gap-3 rounded-xl px-2 py-1.5 transition-colors hover:bg-cx-hover has-[:focus-visible]:outline-2 has-[:focus-visible]:outline-[var(--cx-focus)]", selected && "bg-cx-active");
  const clickCls = "cx-press after:absolute after:inset-0 after:rounded-xl text-left outline-none";
  return (
    <div className={rowCls}>
      <span className="relative z-[1] shrink-0">{lead}</span>
      {onClick ? (
        <button type="button" onClick={onClick} className={cn(clickCls, "flex min-w-0 flex-1 items-center")}>
          {text}
        </button>
      ) : (
        text
      )}
      {tail ? <span className="relative z-[1] shrink-0">{tail}</span> : null}
    </div>
  );
}

function Card({ children, className }: { children: ReactNode; className?: string }) {
  return <section className={cn("rounded-2xl border border-cx-border-subtle bg-cx-elevated p-1.5", className)}>{children}</section>;
}

function CompactEmpty({ title, action, testId }: { title: ReactNode; action?: ReactNode; testId: string }) {
  return (
    <div className="flex h-8 items-center justify-between gap-2 px-3.5 text-cx-xs" data-testid={testId}>
      <span className="font-medium text-cx-fg-3">{title}</span>
      <span className="flex items-center gap-3">
        {action}
        <span className="text-cx-fg-4">无</span>
      </span>
    </div>
  );
}

function useRuntimeIdentity(view: ConversationView): { model: string; engine: string; raw: string } {
  const descriptors = useProviderDescriptors();
  const [credentials, setCredentials] = useState<ConversationCredential[]>([]);
  const credentialId = view.runtime.credential_id || view.runtime.credential_ref || "";
  useEffect(() => {
    let cancelled = false;
    fetchConversationCredentials()
      .then((rows) => { if (!cancelled) setCredentials(rows); })
      .catch(() => undefined);
    return () => { cancelled = true; };
  }, [credentialId]);
  const catalog = readyCatalog(descriptors);
  const credential = credentials.find((item) => item.id === credentialId);
  const rawModel = view.runtime.model || "";
  const catalogModel = credential ? allCredentialModels(credential).find((item) => item.id === rawModel) : undefined;
  const engineKey = credential?.engine || engineForAdapter(catalog, view.runtime.adapter_id) || view.runtime.adapter_id;
  return {
    model: catalogModel?.label || rawModel || "默认模型",
    engine: engineKey ? engineDisplayName(catalog, engineKey) : "",
    raw: rawModel || view.runtime.adapter_id,
  };
}

function lastPathSegment(path: string): string {
  return path.replace(/[\\/]+$/, "").split(/[\\/]/).filter(Boolean).at(-1) || path;
}

function branchSummary(status: ProjectGitStatus | null): { branch: string; sync: string } | null {
  if (!status?.is_repo) return null;
  const branch = status.current_branch || (status.detached_head ? "分离 HEAD" : "");
  if (!branch) return null;
  if (!status.upstream) return { branch, sync: "" };
  if (status.ahead || status.behind) {
    return { branch, sync: [status.ahead ? `领先 ${status.ahead}` : "", status.behind ? `落后 ${status.behind}` : ""].filter(Boolean).join("，") };
  }
  return { branch, sync: `与 ${status.upstream} 同步` };
}

export function OverviewSurface({ threadId, view, events, tools, onOpenDetails, active }: SurfaceProps) {
  const errorMessage = conversationErrorMessage(view.turns.at(-1)?.error) || conversationErrorMessage(view.state.last_error);
  const backgroundTasks = view.state.background_task_list ?? [];
  const backgroundCount = view.state.background_tasks ?? backgroundTasks.length;
  const browserTools = useMemo(() => tools.filter((tool) => isBrowserTool(tool) && tool.status === "completed"), [tools]);
  const { outputs, sources, diffs } = useMemo(() => {
    const created = new Set<string>();
    for (const event of events) {
      const reference = typeof event.payload.artifact_id === "string" ? event.payload.artifact_id
        : "";
      if (!reference) continue;
      if (event.event_type === "core.artifact.created") created.add(reference);
    }
    const out: ConversationArtifact[] = [];
    const src: ConversationArtifact[] = [];
    const diff: ConversationArtifact[] = [];
    for (const artifact of view.artifacts || []) {
      if (isDiffArtifact(artifact)) {
        diff.push(artifact);
        continue;
      }
      const isCreated = created.has(artifact.artifact_id || "")
        || (Boolean(artifact.kind) && artifact.kind !== "conversation.upload");
      if (isCreated) out.push(artifact);
      else src.push(artifact);
    }
    return { outputs: out, sources: src, diffs: diff };
  }, [events, view.artifacts]);

  const workspacePath = view.workspace?.root_path || "";
  const projectId = view.thread.project_id || view.workspace?.project_id || undefined;
  const git = useSharedGitStatus(threadId, projectId);
  const changes = useWorktreeChanges(
    threadId,
    Boolean(active) && Boolean(workspacePath) && Boolean(git.status?.is_repo),
    worktreeChangesRevision(view, git.revision),
    workspacePath,
  );
  const identity = useRuntimeIdentity(view);
  const branch = branchSummary(git.status);
  const runningTurnId = view.state.running_turn_id || "";
  const now = useNow(Boolean(active) && Boolean(runningTurnId));
  const runningIndex = runningTurnId ? view.turns.findIndex((turn) => turn.turn_id === runningTurnId) : -1;
  const roundNumber = runningIndex >= 0 ? runningIndex + 1 : view.turns.length;
  const runningSince = runningIndex >= 0 ? view.turns[runningIndex]?.created_at : undefined;
  const lastActivity = view.thread.updated_at || view.thread.created_at;
  const progressLine = runningTurnId
    ? [`第 ${roundNumber} 轮`, runningSince ? `已运行 ${formatRunDuration(runningSince, now)}` : "执行中"]
    : roundNumber > 0
      ? [`第 ${roundNumber} 轮`, lastActivity ? `最近更新 ${relativeTime(lastActivity, now)}` : ""]
      : ["尚无轮次"];
  const subtitle = [view.state.status === "archived" ? "已归档" : "", ...progressLine].filter(Boolean).join(" · ");
  const openWorktreeDiff = () => chatPanel.openDiff(threadId, { kind: "worktree" });

  return (
    <ScrollArea className="flex-1">
      <div className="flex flex-col gap-4 p-4" data-testid="overview-surface">
        <Card className="p-3.5">
          <p className="truncate text-cx-md font-semibold text-cx-fg" data-testid="overview-title">{view.thread.title || "未命名对话"}</p>
          <p className="mt-0.5 text-cx-xs text-cx-fg-4" data-testid="overview-progress">{subtitle}</p>
          <dl className="mt-3 grid grid-cols-[auto_minmax(0,1fr)] gap-x-4 gap-y-2 text-cx-sm">
            <dt className="text-cx-fg-4">模型</dt>
            <dd className="flex min-w-0 items-center gap-1.5 text-cx-fg-2" title={identity.raw} data-testid="overview-model">
              <span className="truncate">{identity.model}</span>
              {identity.engine ? <span className="shrink-0 text-cx-fg-4">· {identity.engine}</span> : null}
              {view.runtime_connection?.connected === false ? <span className="shrink-0 text-cx-warning">未连接</span> : null}
            </dd>
            <dt className="text-cx-fg-4">工作目录</dt>
            <dd className="flex min-w-0 items-center gap-1 text-cx-fg-2" data-testid="overview-workspace">
              {workspacePath ? (
                <>
                  <button
                    type="button"
                    title={workspacePath}
                    onClick={() => chatPanel.open(threadId, "files")}
                    className="min-w-0 truncate text-left hover:text-cx-fg hover:underline"
                  >
                    {lastPathSegment(workspacePath)}
                  </button>
                  {workspaceKindLabel(view).includes("worktree") ? <span className="shrink-0 text-cx-fg-4">· {workspaceKindLabel(view)}</span> : null}
                  <CopyButton text={workspacePath} label="复制路径" />
                </>
              ) : (
                <span className="truncate">{workspaceLabel(view)}</span>
              )}
            </dd>
            {branch ? (
              <>
                <dt className="text-cx-fg-4">分支</dt>
                <dd className="flex min-w-0 items-center gap-1.5 text-cx-fg-2" data-testid="overview-branch">
                  <span className="truncate">{branch.branch}</span>
                  {branch.sync ? <span className="shrink-0 text-cx-fg-4">· {branch.sync}</span> : null}
                </dd>
              </>
            ) : null}
          </dl>
          {errorMessage ? <Callout tone="danger" className="mt-3" role="alert">{errorMessage}</Callout> : null}
        </Card>

        {workspacePath && git.status?.is_repo ? (
          <div data-testid="overview-changes">
            {changes.phase === "ready" && changes.files === 0 ? (
              <div className="flex h-8 items-center px-3.5 text-cx-xs font-medium text-cx-fg-3" data-testid="overview-changes-clean">工作树无改动</div>
            ) : (
              <>
                <SectionHeader
                  title="工作树变更"
                  className="px-3.5"
                  action={changes.phase === "ready" ? (
                    <button type="button" onClick={openWorktreeDiff} className="text-cx-xs font-medium text-cx-accent hover:underline" data-testid="overview-changes-open">查看全部 ›</button>
                  ) : undefined}
                />
                <Card>
                  {changes.phase === "ready" ? (
                    <Row
                      icon="fileDiff"
                      title={<span className="flex items-center gap-2"><span className="cx-tabular">{changes.files} 个文件</span><DiffStat additions={changes.additions} deletions={changes.deletions} /></span>}
                      subtitle={changes.firstPath ? `${changes.firstPath}${changes.files > 1 ? " 等" : ""}` : undefined}
                      onClick={openWorktreeDiff}
                    />
                  ) : changes.phase === "error" ? (
                    <Row icon="fileDiff" title="变更读取失败" subtitle={changes.message} />
                  ) : (
                    <Row icon="fileDiff" title="正在读取工作树变更" tone="running" />
                  )}
                </Card>
              </>
            )}
          </div>
        ) : null}

        {diffs.length ? (
          <Card>
            <Row
              icon="gitCompare"
              tone="accent"
              title={`${diffs.length} 轮产生了文件改动`}
              subtitle="按轮次审查代码变更"
              onClick={() => chatPanel.openDiff(threadId, { kind: "current_turn" })}
            />
          </Card>
        ) : null}

        {backgroundCount === 0 ? (
          <CompactEmpty
            testId="overview-background-empty"
            title="后台进程"
            action={tools.length ? (
              <button type="button" onClick={openExecutionLog} className="text-cx-xs font-medium text-cx-accent hover:underline">执行日志</button>
            ) : undefined}
          />
        ) : (
          <div>
            <SectionHeader
              className="px-3.5"
              title="后台进程"
              count={backgroundCount}
              action={tools.length ? (
                <button type="button" onClick={openExecutionLog} className="text-cx-xs font-medium text-cx-accent hover:underline">执行日志</button>
              ) : undefined}
            />
            <Card>
              {backgroundTasks.map((task) => {
                const tool = task.item_id ? tools.find((entry) => entry.id === task.item_id) : undefined;
                return <Row key={task.id} icon="terminal" tone="running" title={task.name} subtitle={task.pid ? `PID ${task.pid}` : undefined} onClick={tool ? () => onOpenDetails(toolPayload(tool)) : undefined} />;
              })}
              {backgroundCount > backgroundTasks.length && (
                <Row icon="terminal" tone="running" title={`${backgroundCount - backgroundTasks.length} 个后台任务正在运行`} />
              )}
            </Card>
          </div>
        )}

        {outputs.length ? (
          <div>
            <SectionHeader title="交付内容" count={outputs.length} className="px-3.5" />
            <Card>
              {outputs.map((artifact) => (
                <Row
                  key={artifact.artifact_id || artifact.sha256 || artifact.name}
                  icon="file"
                  title={artifact.name || (artifact.artifact_id || artifact.sha256 || "").slice(0, 12)}
                  subtitle={[artifact.kind || "文件", formatBytes(artifact.size), artifact.needs_reselect ? "需重选原文件" : ""].filter(Boolean).join(" · ")}
                  onClick={() => onOpenDetails(artifactPayload(view, artifact))}
                />
              ))}
            </Card>
          </div>
        ) : (
          <CompactEmpty testId="overview-outputs-empty" title="交付内容" />
        )}

        {(sources.length || browserTools.length) ? (
          <div>
            <SectionHeader title="来源" count={sources.length + browserTools.length} className="px-3.5" />
            <Card>
              {sources.map((artifact) => (
                <Row
                  key={artifact.artifact_id || artifact.sha256 || artifact.name}
                  icon="paperclip"
                  title={artifact.name || (artifact.artifact_id || artifact.sha256 || "").slice(0, 12)}
                  subtitle={["对话附件", formatBytes(artifact.size), artifact.needs_reselect ? "需重选原文件" : ""].filter(Boolean).join(" · ")}
                  onClick={() => onOpenDetails(artifactPayload(view, artifact))}
                />
              ))}
              {browserTools.map((tool) => (
                <Row key={tool.id} icon="globe" title={tool.argsSummary || tool.name} subtitle={tool.name} onClick={() => onOpenDetails(toolPayload(tool))} />
              ))}
            </Card>
          </div>
        ) : null}
      </div>
    </ScrollArea>
  );
}
export { Row as SurfaceRow, Card as SurfaceCard };
