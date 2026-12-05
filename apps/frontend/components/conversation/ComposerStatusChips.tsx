"use client";

import { useEffect, useState, type ReactNode } from "react";
import { cn } from "@/lib/cn";
import { Button, Icon, Popover, Spinner } from "@muteki/ui";
import type { ConversationState } from "@/lib/useConversation";

export type BackgroundTaskRow = NonNullable<ConversationState["background_task_list"]>[number];

export function statusChipClass(live = false): string {
  return cn(
    "cx-press inline-flex h-6 min-w-0 max-w-[220px] shrink-0 items-center gap-1 rounded-full px-2 text-cx-xs outline-none ring-1",
    live
      ? "bg-cx-accent-soft text-cx-accent ring-[color-mix(in_srgb,var(--cx-accent)_28%,transparent)] hover:text-cx-accent"
      : "bg-cx-elevated text-cx-fg-2 ring-cx-ring hover:bg-cx-hover hover:text-cx-fg",
    "focus-visible:outline-2 focus-visible:outline-[var(--cx-focus)] data-[state=open]:ring-2",
  );
}

export function ComposerStatusChips({ children, className }: { children: ReactNode; className?: string }) {
  return (
    <div
      className={cn(
        "flex min-w-0 items-center gap-1 empty:hidden",
        "after:ml-1 after:h-3 after:w-px after:shrink-0 after:bg-cx-border-strong after:content-['']",
        className,
      )}
      data-testid="composer-status-chips"
    >
      {children}
    </div>
  );
}

function elapsedLabel(seconds: number): string {
  if (seconds < 60) return `${seconds} 秒`;
  if (seconds < 3600) return `${Math.floor(seconds / 60)} 分 ${seconds % 60} 秒`;
  return `${Math.floor(seconds / 3600)} 小时 ${Math.floor((seconds % 3600) / 60)} 分`;
}

function errorText(error: unknown): string {
  return error instanceof Error ? error.message : String(error || "停止请求失败");
}

export function BackgroundTasksChip({
  count,
  tasks,
  onStop,
}: {
  count: number;
  tasks: BackgroundTaskRow[];
  onStop: (taskId?: string) => Promise<unknown>;
}) {
  const [open, setOpen] = useState(false);
  const [confirmAll, setConfirmAll] = useState(false);
  const [pending, setPending] = useState("");
  const [error, setError] = useState("");
  const [now, setNow] = useState(() => Math.floor(Date.now() / 1000));
  const total = tasks.length || count;

  useEffect(() => {
    if (!open) return;
    setNow(Math.floor(Date.now() / 1000));
    const timer = window.setInterval(() => setNow(Math.floor(Date.now() / 1000)), 1000);
    return () => window.clearInterval(timer);
  }, [open]);

  if (total <= 0) return null;

  const stop = async (taskId?: string) => {
    const key = taskId || "*";
    setPending(key);
    setError("");
    try {
      await onStop(taskId);
      if (!taskId) setConfirmAll(false);
    } catch (exc) {
      setError(errorText(exc));
    } finally {
      setPending((current) => (current === key ? "" : current));
    }
  };

  return (
    <Popover
      open={open}
      onOpenChange={(next) => {
        setOpen(next);
        if (!next) { setConfirmAll(false); setError(""); }
      }}
      placement="top-end"
      initialFocus="container"
      ariaLabel="后台任务"
      className="w-[min(380px,calc(100vw-24px))] p-1.5"
      trigger={(
        <button
          type="button"
          data-testid="background-tasks-chip"
          aria-label={`${total} 个后台任务运行中，查看或停止`}
          className={statusChipClass(true)}
        >
          <Spinner size={11} className="shrink-0" />
          <span className="cx-tabular truncate">后台 {total}</span>
        </button>
      )}
    >
      <div data-testid="background-tasks-popover">
        <div className="px-2 pb-1 pt-1.5">
          <p className="flex items-center gap-1.5 text-cx-sm font-medium text-cx-fg">
            <Spinner size={12} className="shrink-0 text-cx-accent" />
            后台任务 · {total} 个运行中
          </p>
          <p className="mt-0.5 text-cx-xs leading-[18px] text-cx-fg-3">由 Agent 启动、在后台持续运行的进程。停止后不能恢复。</p>
        </div>
        {tasks.length ? (
          <ul className="flex max-h-[min(280px,45vh)] flex-col gap-0.5 overflow-auto py-1" data-testid="background-tasks-list">
            {tasks.map((task) => {
              const label = task.name || task.id;
              const started = typeof task.started_at === "number" && task.started_at > 0 ? task.started_at : null;
              return (
                <li key={task.id} className="group/bg-task flex min-w-0 items-center gap-2 rounded-lg px-2 py-1.5 hover:bg-cx-hover">
                  <Icon name="terminal" size={14} className="shrink-0 text-cx-fg-4" />
                  <span className="min-w-0 flex-1 truncate font-cx-mono text-cx-xs text-cx-fg" title={label}>{label}</span>
                  {started ? <span className="cx-tabular shrink-0 text-cx-2xs text-cx-fg-4">{elapsedLabel(Math.max(0, now - started))}</span> : null}
                  <Button
                    size="xs"
                    variant="ghost"
                    icon="stopCircle"
                    className="shrink-0 text-cx-fg-3 hover:text-cx-danger"
                    loading={pending === task.id}
                    disabled={Boolean(pending)}
                    aria-label={`停止后台任务 ${label}`}
                    onClick={() => void stop(task.id)}
                  >
                    停止
                  </Button>
                </li>
              );
            })}
          </ul>
        ) : (
          <p className="mx-1 my-1 rounded-md bg-cx-bg-subtle px-2 py-1.5 text-cx-xs text-cx-fg-3">共 {total} 个后台任务，当前 Agent 接入没有提供任务明细。</p>
        )}
        {error ? <p role="alert" className="mx-2 mb-1 whitespace-pre-wrap break-words text-cx-xs text-cx-danger">{error}</p> : null}
        <div className="mt-0.5 flex min-h-9 items-center justify-end gap-1.5 border-t border-cx-border px-1 pt-1.5">
          {confirmAll ? (
            <>
              <span className="mr-auto pl-1 text-cx-xs text-cx-fg-2">确认停止全部 {total} 个后台任务？</span>
              <Button size="xs" variant="ghost" disabled={pending === "*"} onClick={() => setConfirmAll(false)}>取消</Button>
              <Button size="xs" variant="danger" loading={pending === "*"} disabled={Boolean(pending)} onClick={() => void stop()} data-testid="background-tasks-stop-all-confirm">
                全部停止
              </Button>
            </>
          ) : (
            <Button size="xs" variant="ghost" className="text-cx-danger hover:text-cx-danger" disabled={Boolean(pending)} onClick={() => setConfirmAll(true)} data-testid="background-tasks-stop-all">
              全部停止…
            </Button>
          )}
        </div>
      </div>
    </Popover>
  );
}
