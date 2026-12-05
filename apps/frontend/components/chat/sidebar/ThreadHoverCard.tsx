"use client";

import { cn } from "@/lib/cn";
import { Icon } from "@muteki/ui";
import { FloatingHoverPanel, Shortcut, Spinner } from "@muteki/ui";
import { formatWakeTime } from "@/lib/sidebarInbox";
import { displayThreadTitle } from "./title";
import type { NavItem } from "./types";

function statusLine(item: NavItem): { icon: React.ReactNode; text: string; tone: string } {
  const agents = item.agentsActive ? `${item.agentsActive} 个子代理进行中` : "";
  if (item.pending === "approval") return { icon: <Icon name="shieldAlert" size={14} />, text: item.pendingNote || "等待你审批工具调用", tone: "text-cx-warning" };
  if (item.pending === "input") return { icon: <Icon name="messageCircle" size={14} />, text: item.pendingNote || "Agent 在等待你的回复", tone: "text-cx-accent" };
  if (item.running) return { icon: <Spinner size={12} />, text: agents ? `Agent 正在运行 · ${agents}` : "Agent 正在运行", tone: "text-cx-accent" };
  if (item.failed) return { icon: <Icon name="circleAlert" size={14} />, text: "上一次运行失败", tone: "text-cx-danger" };
  if (agents) return { icon: <Icon name="bot" size={14} />, text: agents, tone: "text-cx-fg-2" };
  if (item.woke) return { icon: <Icon name="bell" size={14} />, text: "稍后提醒时间已到", tone: "text-cx-accent" };
  if (item.snoozedUntil) return { icon: <Icon name="clock" size={14} />, text: `将于${formatWakeTime(item.snoozedUntil)}提醒`, tone: "text-cx-fg-3" };
  if (item.archived) return { icon: <Icon name="archive" size={14} />, text: "已归档", tone: "text-cx-fg-3" };
  if (item.unread) return { icon: <span className="size-[7px] rounded-full bg-cx-accent" />, text: "有未读更新", tone: "text-cx-accent" };
  return { icon: <Icon name="circleDashed" size={14} />, text: "空闲", tone: "text-cx-fg-3" };
}

export function ThreadHoverCard({ item, anchor }: { item: NavItem | null; anchor: HTMLElement | null }) {
  const open = Boolean(item && anchor);
  const status = item ? statusLine(item) : null;
  const updated = item?.updatedAt && Number.isFinite(Date.parse(item.updatedAt))
    ? new Date(item.updatedAt).toLocaleString()
    : "";

  return (
    <FloatingHoverPanel open={open} anchor={anchor} placement="right-start" offset={10} testAttr="thread-hover-card">
      {item && status ? (
        <div className="w-[288px] rounded-[12px] bg-cx-overlay p-3 text-cx-xs leading-5 shadow-cx-pop dark:shadow-[var(--ui-sheen),var(--cx-shadow-pop)]">
          <p className="line-clamp-2 text-cx-sm font-medium leading-5 text-cx-fg [overflow-wrap:anywhere]">{displayThreadTitle(item.label)}</p>
          {item.projectName ? (
            <p className="mt-1 flex min-w-0 items-center gap-1.5 text-cx-fg-3">
              <Icon name="folder" size={14} className="shrink-0" />
              <span className="max-w-[55%] shrink-0 truncate text-cx-fg-2" title={item.projectName}>{item.projectName}</span>
              {item.projectPath ? <span className="min-w-0 flex-1 truncate font-cx-mono text-cx-xs text-cx-fg-4" title={item.projectPath}>{item.projectPath}</span> : null}
            </p>
          ) : (
            <p className="mt-1 flex items-center gap-1.5 text-cx-fg-4">
              <Icon name="messages" size={14} className="shrink-0" />
              未归入项目
            </p>
          )}
          <p className={cn("mt-2 flex min-w-0 items-start gap-1.5 font-medium", status.tone)}>
            <span className="mt-0.5 grid size-4 shrink-0 place-items-center">{status.icon}</span>
            <span className="min-w-0 flex-1 [overflow-wrap:anywhere]">{status.text}</span>
          </p>
          {item.failed && item.errorText ? (
            <p className="mt-1 line-clamp-3 rounded-md bg-cx-danger-soft px-2 py-1 text-cx-xs text-cx-danger [overflow-wrap:anywhere]">{item.errorText}</p>
          ) : null}
          {item.summary ? <p className="mt-2 line-clamp-3 text-cx-fg-3 [overflow-wrap:anywhere]">{item.summary}</p> : null}
          <div className="mt-2 flex flex-wrap items-center gap-x-3 gap-y-1 text-cx-xs text-cx-fg-4">
            {updated ? <span className="flex items-center gap-1"><Icon name="history" size={12} />{updated}</span> : null}
            {item.queueCount ? <span className="flex items-center gap-1"><Icon name="listTodo" size={12} />队列 {item.queueCount} 条</span> : null}
            {item.agentsTotal ? <span className="flex items-center gap-1"><Icon name="bot" size={12} />{item.agentsTotal} 个子代理</span> : null}
            {item.pinned ? <span className="flex items-center gap-1"><Icon name="pin" size={12} />已置顶</span> : null}
          </div>
          <div className="mt-2.5 flex items-center gap-3 border-t border-cx-border-subtle pt-2 text-cx-2xs text-cx-fg-4">
            {item.onRenameCommit ? <span>双击重命名</span> : null}
            <span>右键查看更多操作</span>
            <span className="flex items-center gap-1"><Shortcut keys="mod" tone="subtle" />点击多选</span>
          </div>
        </div>
      ) : null}
    </FloatingHoverPanel>
  );
}
