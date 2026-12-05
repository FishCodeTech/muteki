"use client";

import { memo, useEffect, useRef, useState, type CSSProperties, type KeyboardEvent, type MouseEvent, type PointerEvent, type ReactNode, type RefObject } from "react";
import { motion } from "motion/react";
import { cn } from "@/lib/cn";
import { Icon, type IconName } from "@muteki/ui";
import { EASE_OUT, Shortcut, Skeleton, Spinner, StatusDot, Tooltip, splitShortcut } from "@muteki/ui";
import { EngineLogo } from "@/components/EngineLogo";
import { describePanePlace, type PaneMapCell } from "@/lib/paneDrop";
import { formatCompactRelative } from "./time";
import { displayThreadTitle } from "./title";
import type { NavItem, NavSection } from "./types";

export const ROW_SELECTOR = "[data-cx-nav-row]";

export interface RowDragHandlers {
  onPointerDown: (event: PointerEvent<HTMLElement>) => void;
  onPointerMove: (event: PointerEvent<HTMLElement>) => void;
  onPointerUp: (event: PointerEvent<HTMLElement>) => void;
  onPointerCancel: () => void;
}

type SignalKind = "attention" | "running" | "failed" | "unread" | "time" | "none";

function compactWake(until: number, nowMs: number): string {
  const date = new Date(until);
  const now = new Date(nowMs);
  const dayStart = (value: Date) => new Date(value.getFullYear(), value.getMonth(), value.getDate()).getTime();
  const days = Math.round((dayStart(date) - dayStart(now)) / 86_400_000);
  if (days <= 0) return `${String(date.getHours()).padStart(2, "0")}:${String(date.getMinutes()).padStart(2, "0")}`;
  if (days === 1) return "明天";
  if (days < 7) return ["周日", "周一", "周二", "周三", "周四", "周五", "周六"][date.getDay()];
  return `${date.getMonth() + 1}/${date.getDate()}`;
}

function signalOf(item: NavItem, clockLabel: string): SignalKind {
  if (item.pending) return "attention";
  if (item.running) return "running";
  if (item.failed) return "failed";
  if (item.agentsActive) return "running";
  if (item.woke) return "unread";
  if (item.snoozedUntil) return clockLabel ? "time" : "none";
  if (item.unread) return "unread";
  return clockLabel ? "time" : "none";
}

export function rowClockLabel(item: NavItem, nowMs: number): string {
  if (item.running || item.pending || item.failed || item.agentsActive || item.woke) return "";
  if (item.snoozedUntil) return compactWake(item.snoozedUntil, nowMs);
  return formatCompactRelative(item.updatedAt, nowMs);
}

function signalDescription(item: NavItem, signal: SignalKind, exactTime?: string): string {
  if (signal === "attention") return item.pendingNote || (item.pending === "approval" ? "等待你审批工具调用" : "Agent 在等待你的回复");
  if (signal === "running") {
    const agents = item.agentsActive ? `${item.agentsActive} 个子代理进行中` : "";
    return item.running ? (agents ? `Agent 正在运行 · ${agents}` : "Agent 正在运行") : agents;
  }
  if (signal === "failed") return item.errorText || "对话异常";
  if (signal === "unread") return item.woke ? "稍后提醒时间已到" : "有未读更新";
  if (item.snoozedUntil) return `将于 ${new Date(item.snoozedUntil).toLocaleString()} 提醒`;
  return exactTime || "";
}

function StatusSlot({ item, clockLabel, exactTime }: { item: NavItem; clockLabel: string; exactTime?: string }) {
  const signal = signalOf(item, clockLabel);
  if (signal === "none") return null;
  const description = signalDescription(item, signal, exactTime);
  return (
    <span data-testid="thread-status-signal" data-signal={signal} title={description || undefined} className="flex h-5 items-center">
      {signal === "running" ? (
        <span className="grid size-4 place-items-center text-cx-accent" role="img" aria-label={description}>
          <Spinner size={12} />
        </span>
      ) : signal === "attention" ? (
        <StatusDot tone="warning" label={description} className="size-[7px]" />
      ) : signal === "failed" ? (
        <StatusDot tone="danger" label={description} className="size-[7px]" />
      ) : signal === "unread" ? (
        <StatusDot tone="accent" label={description} className="size-[7px]" />
      ) : (
        <span className="cx-tabular whitespace-nowrap text-cx-xs leading-none text-cx-fg-4">{clockLabel}</span>
      )}
    </span>
  );
}

function InlineRename({ item, indent, onDone }: { item: NavItem; indent: boolean; onDone: () => void }) {
  const [value, setValue] = useState(item.title ?? item.label);
  const inputRef = useRef<HTMLInputElement>(null);
  const finishedRef = useRef(false);
  useEffect(() => {
    const input = inputRef.current;
    if (!input) return;
    input.focus();
    input.select();
  }, []);
  const finish = (commit: boolean) => {
    if (finishedRef.current) return;
    finishedRef.current = true;
    const title = value.trim();
    if (commit && title && title !== (item.title ?? item.label)) item.onRenameCommit?.(title);
    onDone();
  };
  return (
    <div className={cn("flex h-9 items-center rounded-xl bg-cx-active pr-1.5", indent ? "pl-[26px]" : "pl-1.5")}>
      <input
        ref={inputRef}
        value={value}
        aria-label="对话标题"
        maxLength={200}
        onChange={(event) => setValue(event.target.value)}
        onKeyDown={(event) => {
          event.stopPropagation();
          if (event.nativeEvent.isComposing) return;
          if (event.key === "Enter") { event.preventDefault(); finish(true); }
          else if (event.key === "Escape") { event.preventDefault(); finish(false); }
        }}
        onBlur={() => finish(true)}
        className="h-7 min-w-0 flex-1 rounded-lg border border-[var(--cx-focus)] bg-cx-elevated px-1.5 text-cx-sm text-cx-fg outline-none"
      />
    </div>
  );
}

const GLYPH_WIDTH = 14;
const GLYPH_HEIGHT = 12;

function roundHalf(value: number): number {
  return Math.round(value * 2) / 2;
}

function PaneMapGlyph({ cells, threadId }: { cells: PaneMapCell[]; threadId: string }) {
  const matched = cells.find((cell) => cell.threadId === threadId);
  if (!matched || cells.length <= 1) return null;
  const label = `已在${describePanePlace(matched.rect)}打开`;
  return (
    <span
      data-testid="thread-pane-map-glyph"
      title={label}
      aria-label={label}
      className="relative block shrink-0"
      style={{ width: GLYPH_WIDTH, height: GLYPH_HEIGHT }}
    >
      {cells.map((cell) => {
        const left = roundHalf(cell.rect.x * GLYPH_WIDTH) + 0.5;
        const right = roundHalf((cell.rect.x + cell.rect.w) * GLYPH_WIDTH) - 0.5;
        const top = roundHalf(cell.rect.y * GLYPH_HEIGHT) + 0.5;
        const bottom = roundHalf((cell.rect.y + cell.rect.h) * GLYPH_HEIGHT) - 0.5;
        const own = cell.threadId === threadId;
        return (
          <span
            key={cell.paneId}
            aria-hidden="true"
            className={cn(
              "absolute rounded-[1.5px]",
              own ? (cell.active ? "bg-cx-accent" : "bg-cx-fg-2") : "bg-cx-fg-4/30",
            )}
            style={{
              left,
              top,
              width: Math.max(1, right - left),
              height: Math.max(1, bottom - top),
            }}
          />
        );
      })}
    </span>
  );
}

export interface ThreadRowProps {
  item: NavItem;
  sectionKey: string;
  index: number;
  active: boolean;
  paneShown?: boolean;
  paneMap?: PaneMapCell[];
  variant?: "default" | "activity";
  indent?: boolean;
  clockLabel: string;
  menuOpen: boolean;
  dragging: boolean;
  dragOver: boolean;
  reduced: boolean;
  suppressEnter?: boolean;
  selected?: boolean;
  jumpHint?: number;
  renaming?: boolean;
  didDragRef: RefObject<boolean>;
  drag?: RowDragHandlers;
  onSelect: (id: string, event: MouseEvent<HTMLElement>) => void;
  onOpenMenu: (item: NavItem, anchor: HTMLElement, sectionKey: string) => void;
  onContextMenu: (event: MouseEvent<HTMLElement>, item: NavItem, sectionKey: string) => void;
  onKeyDown: (event: KeyboardEvent<HTMLElement>, item: NavItem, sectionKey: string) => void;
  onStartRename?: (item: NavItem) => void;
  onRenameDone?: () => void;
  onHover?: (item: NavItem, element: HTMLElement | null) => void;
}

const SLOT_PADDING = 56;
const ACTIONS_BASE_PADDING = 36;
const ACTION_BUTTON_PADDING = 25;

function RowAction({ icon, label, shortcut, onClick }: {
  icon: IconName;
  label: string;
  shortcut?: string;
  onClick: () => void;
}) {
  return (
    <Tooltip content={label} shortcut={shortcut ? splitShortcut(shortcut) : undefined} placement="top">
      <button
        type="button"
        tabIndex={-1}
        aria-label={label}
        onClick={(event) => {
          event.preventDefault();
          event.stopPropagation();
          onClick();
        }}
        className="cx-press grid size-6 place-items-center rounded-lg text-cx-fg-3 outline-none hover:bg-cx-active hover:text-cx-fg"
      >
        <Icon name={icon} size={14} />
      </button>
    </Tooltip>
  );
}

export const ThreadRow = memo(function ThreadRow({
  item,
  sectionKey,
  index,
  active,
  paneShown = false,
  paneMap,
  variant = "default",
  indent = false,
  clockLabel,
  menuOpen,
  dragging,
  dragOver,
  reduced,
  suppressEnter = false,
  selected = false,
  jumpHint,
  renaming = false,
  didDragRef,
  drag,
  onSelect,
  onOpenMenu,
  onContextMenu,
  onKeyDown,
  onStartRename,
  onRenameDone,
  onHover,
}: ThreadRowProps) {
  const activity = variant === "activity";
  const receded = Boolean(item.snoozedUntil);
  const displayLabel = displayThreadTitle(item.label);
  const exactTime = item.updatedAt && Number.isFinite(Date.parse(item.updatedAt))
    ? new Date(item.updatedAt).toLocaleString()
    : undefined;
  const hinting = jumpHint !== undefined;
  const engaged = menuOpen;
  const quickActionCount = (item.onPin ? 1 : 0) + (item.onArchive || item.onUnarchive ? 1 : 0);

  return (
    <motion.div
      initial={reduced || suppressEnter ? false : { opacity: 0 }}
      animate={{ opacity: dragging ? 0.45 : 1 }}
      exit={
        suppressEnter
          ? { opacity: 0, transition: { duration: 0 } }
          : reduced
            ? { opacity: 0, transition: { duration: 0.08 } }
            : {
                opacity: 0,
                height: 0,
                overflow: "hidden",
                transition: {
                  opacity: { duration: 0.12, ease: EASE_OUT },
                  height: { duration: 0.2, ease: EASE_OUT },
                },
              }
      }
      transition={{ duration: reduced ? 0 : 0.12, ease: EASE_OUT }}
      className={cn(
        "group/row relative",
        dragOver && "before:pointer-events-none before:absolute before:inset-x-2 before:-top-px before:z-10 before:h-0.5 before:rounded-full before:bg-cx-accent",
      )}
      style={{
        "--cx-row-slot": `${hinting ? 56 : SLOT_PADDING}px`,
        "--cx-row-actions": `${hinting ? 44 : ACTIONS_BASE_PADDING + quickActionCount * ACTION_BUTTON_PADDING}px`,
      } as CSSProperties}
      data-sidebar-section={sectionKey}
      data-sidebar-item={item.id}
      data-sidebar-index={index}
      data-selected={active ? "true" : undefined}
      data-pane-shown={paneShown ? "true" : undefined}
      data-multi-selected={selected ? "true" : undefined}
      data-menu-open={engaged ? "true" : undefined}
      data-hinting={hinting ? "true" : undefined}
      onContextMenu={(event) => onContextMenu(event, item, sectionKey)}
      onPointerEnter={(event) => { if (event.pointerType === "mouse") onHover?.(item, event.currentTarget); }}
      onPointerLeave={() => onHover?.(item, null)}
    >
      {renaming ? (
        <InlineRename item={item} indent={indent} onDone={() => onRenameDone?.()} />
      ) : (
        <a
          href={item.href || "#"}
          draggable={false}
          data-cx-nav-row=""
          data-cx-openable=""
          aria-current={active ? "page" : undefined}
          aria-keyshortcuts="Shift+F10"
          onClick={(event) => {
            if (didDragRef.current) {
              event.preventDefault();
              return;
            }
            if (event.button !== 0) return;
            event.preventDefault();
            onSelect(item.id, event);
          }}
          onAuxClick={(event) => {
            if (event.button === 1 && item.href) return;
            event.preventDefault();
          }}
          onDoubleClick={(event) => {
            if (!item.onRenameCommit || event.metaKey || event.ctrlKey || event.shiftKey) return;
            event.preventDefault();
            onStartRename?.(item);
          }}
          onKeyDown={(event) => onKeyDown(event, item, sectionKey)}
          onPointerDown={drag?.onPointerDown}
          onPointerMove={drag?.onPointerMove}
          onPointerUp={drag?.onPointerUp}
          onPointerCancel={drag?.onPointerCancel}
          className={cn(
            "flex w-full min-w-0 select-none items-center rounded-xl text-cx-sm leading-5 no-underline outline-none",
            "pr-[var(--cx-row-slot)] group-hover/row:pr-[var(--cx-row-actions)] group-has-[:focus-visible]/row:pr-[var(--cx-row-actions)] group-data-[menu-open=true]/row:pr-[var(--cx-row-actions)]",
            "cx-press text-cx-fg-2 hover:bg-cx-hover hover:text-cx-fg",
            "focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--cx-focus)]",
            "group-data-[menu-open=true]/row:bg-cx-hover",
            activity ? "min-h-12 py-2" : "h-9",
            indent ? "pl-[30px]" : "pl-2.5",
            receded && !active && "text-cx-fg-3",
            paneShown && !active && !selected && "bg-cx-hover/70 text-cx-fg",
            active && "bg-cx-active font-medium text-cx-fg hover:bg-cx-active group-data-[menu-open=true]/row:bg-cx-active",
            selected && "bg-cx-accent-soft text-cx-fg hover:bg-cx-accent-soft group-data-[menu-open=true]/row:bg-cx-accent-soft",
          )}
        >
          {item.engine === undefined ? null : (
            <span aria-hidden="true" className={cn("mr-2 grid size-4 shrink-0 place-items-center", activity && "self-start mt-0.5")}>
              {item.engine ? <EngineLogo engine={item.engine} size={15} /> : null}
            </span>
          )}
          {activity ? (
            <span className="flex min-w-0 flex-1 flex-col">
              <span className="cx-sb-fade min-w-0 overflow-hidden whitespace-nowrap">{displayLabel}</span>
              {item.pendingNote ? (
                <span className="flex min-w-0 items-center gap-1 text-cx-xs font-normal leading-4 text-cx-warning">
                  <Icon name={item.pending === "input" ? "messageCircle" : "shieldAlert"} size={12} className="shrink-0" />
                  <span className="truncate">{item.pendingNote}</span>
                </span>
              ) : item.subtitle ? (
                <span className="flex min-w-0 items-center gap-1 text-cx-xs font-normal leading-4 text-cx-fg-4">
                  <Icon name="folder" size={12} className="shrink-0" />
                  <span className="truncate">{item.subtitle}</span>
                </span>
              ) : null}
            </span>
          ) : (
            <span className="cx-sb-fade min-w-0 flex-1 overflow-hidden whitespace-nowrap">{displayLabel}</span>
          )}
        </a>
      )}
      {renaming ? null : (
        <div className="pointer-events-none absolute inset-y-0 right-1 flex items-center">
          {hinting ? (
            <span className="pr-1"><Shortcut keys={`mod+${jumpHint}`} tone="default" /></span>
          ) : (
            <span className="relative flex h-6 items-center justify-end">
              <span
                className={cn(
                  "flex items-center gap-1.5 pr-1 transition-opacity duration-100",
                  "group-hover/row:opacity-0 group-has-[:focus-visible]/row:opacity-0 group-data-[menu-open=true]/row:opacity-0",
                  "[@media(hover:none)]:hidden",
                )}
              >
                {paneMap && paneMap.length > 1 ? <PaneMapGlyph cells={paneMap} threadId={item.id} /> : null}
                <StatusSlot item={item} clockLabel={clockLabel} exactTime={exactTime} />
              </span>
              <span
                className={cn(
                  "absolute right-0 flex items-center gap-0.5 opacity-0 transition-opacity duration-100",
                  "group-hover/row:opacity-100 group-has-[:focus-visible]/row:opacity-100 group-data-[menu-open=true]/row:opacity-100",
                  "[@media(hover:none)]:static [@media(hover:none)]:opacity-100",
                  "[&>*]:pointer-events-none group-hover/row:[&>*]:pointer-events-auto group-has-[:focus-visible]/row:[&>*]:pointer-events-auto group-data-[menu-open=true]/row:[&>*]:pointer-events-auto [@media(hover:none)]:[&>*]:pointer-events-auto",
                )}
              >
                {item.onPin ? (
                  <RowAction icon={item.pinned ? "pinOff" : "pin"} label={item.pinned ? "取消置顶" : "置顶"} shortcut="mod+shift+p" onClick={() => item.onPin?.()} />
                ) : null}
                {item.archived && item.onUnarchive ? (
                  <RowAction icon="undo" label="取消归档" onClick={() => item.onUnarchive?.()} />
                ) : item.onArchive ? (
                  <RowAction icon="archive" label="归档" shortcut="mod+shift+s" onClick={() => item.onArchive?.()} />
                ) : null}
                <button
                  type="button"
                  tabIndex={-1}
                  data-cx-row-more=""
                  aria-label={`${displayLabel} 的更多操作`}
                  aria-haspopup="menu"
                  aria-expanded={menuOpen}
                  onClick={(event) => {
                    event.preventDefault();
                    event.stopPropagation();
                    onOpenMenu(item, event.currentTarget, sectionKey);
                  }}
                  className={cn(
                    "cx-press grid size-6 place-items-center rounded-lg text-cx-fg-3 outline-none",
                    "hover:bg-cx-active hover:text-cx-fg aria-expanded:bg-cx-active aria-expanded:text-cx-fg",
                  )}
                >
                  <Icon name="more" size={16} />
                </button>
              </span>
            </span>
          )}
        </div>
      )}
    </motion.div>
  );
});

export function SectionLabel({
  title,
  collapsed,
  onToggle,
  controlsId,
  actions,
  className,
}: {
  title: ReactNode;
  collapsed: boolean;
  onToggle: () => void;
  controlsId: string;
  actions?: ReactNode;
  className?: string;
}) {
  return (
    <div data-cx-section-label="" className={cn("group/label flex h-9 items-center justify-between gap-1 pl-2.5 pr-1", className)}>
      <button
        type="button"
        data-cx-nav-row=""
        aria-expanded={!collapsed}
        aria-controls={controlsId}
        onClick={onToggle}
        className="-ml-1 flex h-6 min-w-0 items-center gap-1 rounded-md px-1 text-cx-xs font-medium text-cx-fg-3 outline-none transition-colors hover:text-cx-fg-2 focus-visible:outline-2 focus-visible:outline-[var(--cx-focus)]"
      >
        <span className="truncate">{title}</span>
        <Icon
          name="chevronRight"
          size={12}
          className={cn(
            "shrink-0 transition-[transform,opacity] duration-200 ease-cx-out",
            collapsed ? "rotate-0 opacity-100" : "rotate-90 opacity-0 group-hover/label:opacity-100 group-has-[:focus-visible]/label:opacity-100",
          )}
        />
      </button>
      {actions ? (
        <span className="flex items-center gap-0.5 opacity-0 transition-opacity duration-150 group-hover/label:opacity-100 group-has-[:focus-visible]/label:opacity-100 has-[[aria-expanded=true]]:opacity-100">
          {actions}
        </span>
      ) : null}
    </div>
  );
}

export const FolderHeader = memo(function FolderHeader({
  section,
  sectionKey,
  collapsed,
  count,
  menuOpen,
  dragOver,
  controlsId,
  didDragRef,
  drag,
  icon = "folder",
  openIcon = "folderOpen",
  newThreadLabel = "在此项目中新建对话",
  onToggle,
  onOpenMenu,
  onContextMenu,
  onKeyDown,
}: {
  section: NavSection;
  sectionKey: string;
  collapsed: boolean;
  count: number;
  menuOpen: boolean;
  dragOver: boolean;
  controlsId: string;
  didDragRef: RefObject<boolean>;
  drag?: RowDragHandlers;
  icon?: IconName;
  openIcon?: IconName;
  newThreadLabel?: string;
  onToggle: (sectionKey: string) => void;
  onOpenMenu: (anchor: HTMLElement, sectionKey: string) => void;
  onContextMenu: (event: MouseEvent<HTMLElement>, sectionKey: string) => void;
  onKeyDown: (event: KeyboardEvent<HTMLElement>, sectionKey: string, collapsed: boolean) => void;
}) {
  return (
    <div
      className={cn(
        "group/folder relative",
        dragOver && "before:pointer-events-none before:absolute before:inset-x-2 before:-top-px before:z-10 before:h-0.5 before:rounded-full before:bg-cx-accent",
      )}
      data-cx-folder-header=""
      data-sidebar-section={sectionKey}
      data-sidebar-label={section.title}
      data-menu-open={menuOpen ? "true" : undefined}
      onContextMenu={(event) => onContextMenu(event, sectionKey)}
    >
      <button
        type="button"
        data-cx-nav-row=""
        aria-expanded={!collapsed}
        aria-controls={controlsId}
        aria-keyshortcuts="Shift+F10"
        title={[section.title, section.subtitle].filter(Boolean).join(" · ")}
        aria-label={[section.title, section.subtitle].filter(Boolean).join(" · ")}
        onClick={() => {
          if (didDragRef.current) return;
          onToggle(sectionKey);
        }}
        onKeyDown={(event) => onKeyDown(event, sectionKey, collapsed)}
        onPointerDown={drag?.onPointerDown}
        onPointerMove={drag?.onPointerMove}
        onPointerUp={drag?.onPointerUp}
        onPointerCancel={drag?.onPointerCancel}
        className={cn(
          "flex min-h-9 w-full min-w-0 select-none items-center gap-2 rounded-xl pl-2.5 pr-[62px] text-left text-cx-sm leading-5 text-cx-fg-2 outline-none",
          "cx-press hover:bg-cx-hover hover:text-cx-fg group-data-[menu-open=true]/folder:bg-cx-hover",
          "focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-[var(--cx-focus)]",
        )}
      >
        <Icon name={collapsed ? icon : openIcon} size={16} className="shrink-0 text-cx-fg-3" />
        <span className="min-w-0 flex-1 py-1">
          <span className="block truncate">{section.title}</span>
        </span>
      </button>
      <div className="pointer-events-none absolute inset-y-0 right-1 flex items-center gap-0.5">
        {section.running ? (
          <span className="grid size-5 place-items-center text-cx-accent" title="项目中有任务正在运行">
            <Spinner size={12} />
            <span className="sr-only">项目中有任务正在运行</span>
          </span>
        ) : null}
        <span className="relative flex h-6 items-center">
          <span className="cx-tabular min-w-6 pr-1.5 text-right text-cx-xs text-cx-fg-4 transition-opacity duration-100 group-hover/folder:opacity-0 group-has-[:focus-visible]/folder:opacity-0 group-data-[menu-open=true]/folder:opacity-0">
            {count || ""}
          </span>
          <span className="pointer-events-auto absolute right-0 flex items-center gap-0.5 opacity-0 transition-opacity duration-100 group-hover/folder:opacity-100 group-has-[:focus-visible]/folder:opacity-100 group-data-[menu-open=true]/folder:opacity-100">
            {section.onNewChat ? (
              <button
                type="button"
                tabIndex={-1}
                aria-label={`在 ${section.title} 中${newThreadLabel}`}
                title={newThreadLabel}
                onClick={(event) => {
                  event.stopPropagation();
                  section.onNewChat?.();
                }}
                className="cx-press grid size-6 place-items-center rounded-lg text-cx-fg-3 hover:bg-cx-active hover:text-cx-fg"
              >
                <Icon name="edit" size={14} />
              </button>
            ) : null}
            <button
              type="button"
              tabIndex={-1}
              data-cx-row-more=""
              aria-label={`${section.title} 菜单`}
              aria-haspopup="menu"
              aria-expanded={menuOpen}
              onClick={(event) => {
                event.stopPropagation();
                onOpenMenu(event.currentTarget, sectionKey);
              }}
              className="cx-press grid size-6 place-items-center rounded-lg text-cx-fg-3 hover:bg-cx-active hover:text-cx-fg"
            >
              <Icon name="more" size={16} />
            </button>
          </span>
        </span>
      </div>
    </div>
  );
});

const SKELETON_WIDTHS = ["w-[72%]", "w-[54%]", "w-[80%]", "w-[62%]", "w-[46%]", "w-[68%]", "w-[58%]"];

export function SkeletonRows() {
  return (
    <div role="status" aria-label="正在加载对话" className="flex flex-col px-2.5 pt-2">
      <Skeleton className="mb-3 h-2.5 w-10" />
      {SKELETON_WIDTHS.map((width, index) => (
        <div key={index} className="flex h-9 items-center">
          <Skeleton className={cn("h-3", width)} />
        </div>
      ))}
    </div>
  );
}
