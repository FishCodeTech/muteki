"use client";

import { memo, useEffect, useMemo, useState, type CSSProperties, type ReactNode } from "react";
import { useChatPreferences } from "@/lib/chatPreferences";
import { cn } from "@/lib/cn";
import { Icon } from "@muteki/ui";
import { Button, Collapse, ScrollArea, ShimmerText } from "@muteki/ui";
import { ToolResultOutput } from "@muteki/ui/agent";
import { LocalUrlChips } from "./LocalUrlChips";
import { ToolFileLinks } from "./ToolFileLinks";
import { SourceFavicon, toSourceViews } from "./SourceChips";
import { CountUp, SwapText, useEver, useStickToBottom } from "./turnMotion";
import { DisclosureChevron } from "./Disclosure";
import {
  formatToolDuration,
  mergeRepeatedReads,
  toolActivityRows,
  toolActivityText,
  toolEditLines,
  toolEditStat,
  toolImages,
  toolOutputText,
  toolTimedOut,
  type PresentableTool,
  type ToolActivityRow,
} from "./toolPresentation";

const MAX_OUTPUT_CHARS = 20_000;
const GROUP_MAX_HEIGHT = "max-h-56";
const PEEK_LINES = 40;
const PEEK_DELAY_MS = 700;

function isActive(tool: PresentableTool): boolean {
  return tool.status === "running" || tool.status === "pending";
}

const toolFieldJson = new WeakMap<object, string>();

function jsonOf(value: object): string {
  let text = toolFieldJson.get(value);
  if (text === undefined) {
    text = JSON.stringify(value);
    toolFieldJson.set(value, text);
  }
  return text;
}

export function sameToolRecord(a: PresentableTool, b: PresentableTool): boolean {
  if (a === b) return true;
  const left = a as unknown as Record<string, unknown>;
  const right = b as unknown as Record<string, unknown>;
  const leftKeys = Object.keys(left);
  if (leftKeys.length !== Object.keys(right).length) return false;
  for (const key of leftKeys) {
    const l = left[key];
    const r = right[key];
    if (!(key in right)) return false;
    if (Object.is(l, r)) continue;
    if (typeof l !== "object" || typeof r !== "object" || !l || !r) return false;
    if (jsonOf(l) !== jsonOf(r)) return false;
  }
  return true;
}

function sameTools(a: readonly PresentableTool[] = [], b: readonly PresentableTool[] = []): boolean {
  return a === b || (a.length === b.length && a.every((tool, index) => sameToolRecord(tool, b[index])));
}

function useHeld(value: boolean, ms: number): boolean {
  const [held, setHeld] = useState(false);
  useEffect(() => {
    if (!value) {
      setHeld(false);
      return;
    }
    const timer = window.setTimeout(() => setHeld(true), ms);
    return () => window.clearTimeout(timer);
  }, [value, ms]);
  return value && held;
}

function RowParts({ row }: { row: ToolActivityRow }) {
  return (
    <>
      {row.parts.map((part, index) => (
        <span
          key={index}
          className={cn(
            part.tone === "verb" && "text-cx-fg-2",
            part.tone === "mono" && "font-cx-mono text-cx-xs",
            part.tone === "muted" && "text-cx-fg-4",
          )}
        >
          {part.text}
        </span>
      ))}
    </>
  );
}

function FailureTag({ children, pop = false, testId }: { children: ReactNode; pop?: boolean; testId: string }) {
  return (
    <span
      className={cn("inline-flex h-5 shrink-0 items-center rounded-full bg-cx-danger/10 px-1.5 text-cx-xs leading-5 text-cx-danger", pop && "cx-pop")}
      data-testid={testId}
    >
      {children}
    </span>
  );
}

function StatusMark({ tool, pop }: { tool: PresentableTool; pop: boolean }) {
  const status = tool.status;
  if (status === "failed") return <FailureTag pop={pop} testId="cx-tool-failed">{toolTimedOut(tool) ? "超时" : "失败"}</FailureTag>;
  const mark = status === "declined" ? <Icon name="minus" size={12} className="text-cx-warning" title="已拒绝" />
      : status === "cancelled" ? <Icon name="minus" size={12} className="text-cx-fg-4" title="已取消" />
        : null;
  if (!mark) return null;
  return <span className={cn("inline-flex shrink-0", pop && "cx-pop")}>{mark}</span>;
}

function LiveLabel({ text }: { text: string }) {
  return <ShimmerText className="inline">{text}</ShimmerText>;
}

function RowBody({ children, footer, follow = false }: { children: ReactNode; footer?: ReactNode; follow?: boolean }) {
  const stick = useStickToBottom(follow);
  return (
    <div className="cx-term mb-1 mt-0.5 overflow-hidden rounded-lg">
      <ScrollArea ref={stick} className={cn(GROUP_MAX_HEIGHT, "px-3 py-2")}>{children}</ScrollArea>
      {footer ? <div className="flex items-center gap-2 px-2 pb-1 text-cx-xs text-cx-fg-4">{footer}</div> : null}
    </div>
  );
}

function LiveOutputPeek({ tool }: { tool: PresentableTool }) {
  const stick = useStickToBottom(true);
  const raw = toolOutputText(tool);
  const lines = raw ? raw.split("\n") : [];
  if (!lines.length) return null;
  const tail = lines.length > PEEK_LINES ? lines.slice(-PEEK_LINES) : lines;
  return (
    <div className="cx-term mb-1 mt-0.5 overflow-hidden rounded-lg" data-testid="cx-tool-peek">
      <div
        ref={stick}
        className={cn(
          "max-h-[5.25rem] overflow-hidden whitespace-pre-wrap break-all px-3 py-1.5 font-cx-mono text-cx-xs leading-[1.6] text-cx-fg-3",
          lines.length > 3 && "cx-peek-mask",
        )}
      >
        {tail.join("\n")}
      </div>
    </div>
  );
}

function CommandOutput({ tool, threadId, onSelect, showCommand = false }: { tool: PresentableTool; threadId?: string; onSelect?: () => void; showCommand?: boolean }) {
  const command = useMemo(() => (showCommand ? toolActivityRows(tool)[0]?.command : undefined), [tool, showCommand]);
  const raw = toolOutputText(tool)
    || (tool.status !== "completed" && tool.error ? String(tool.error) : "");
  const output = raw.length > MAX_OUTPUT_CHARS ? `${raw.slice(0, MAX_OUTPUT_CHARS)}\n…` : raw;
  const active = isActive(tool);
  const duration = formatToolDuration(tool.durationMs);
  const state = active ? "正在运行" : toolTimedOut(tool) ? "已超时" : tool.status === "failed" ? "执行失败"
    : tool.status === "declined" ? "未执行" : tool.status === "cancelled" ? "已停止" : "已完成";
  const stateLabel = [state, duration].filter(Boolean).join(" · ");
  return (
    <>
      <RowBody
        follow={active}
        footer={(
          <>
            <span className={cn("px-1", tool.status === "failed" && "text-cx-danger")}>
              <SwapText value={stateLabel}>{stateLabel}</SwapText>
            </span>
            <span className="flex-1" />
            {onSelect ? <Button size="xs" variant="ghost" onClick={onSelect} className="text-cx-fg-3">查看详情</Button> : null}
          </>
        )}
      >
        {command ? (
          <div className="mb-1.5 whitespace-pre-wrap break-all font-cx-mono text-cx-xs leading-[1.6] text-cx-fg-2" data-testid="cx-tool-command">
            <span className="select-none text-cx-fg-4">$ </span>{command}
          </div>
        ) : null}
        {output ? (
          <ToolResultOutput language="text" className="text-cx-xs leading-[1.6]">{output}</ToolResultOutput>
        ) : (
          <span className="font-cx-mono text-cx-xs text-cx-fg-4">
            {active ? <ShimmerText>等待输出…</ShimmerText> : tool.status === "declined" ? "未执行" : "没有输出"}
          </span>
        )}
      </RowBody>
      <LocalUrlChips threadId={threadId} text={tool.outputSummary || ""} source="tool" disabled={active} className="mb-1" />
    </>
  );
}

function ImagePreview({ tool, onSelect }: { tool: PresentableTool; onSelect?: () => void }) {
  const images = useMemo(() => toolImages(tool), [tool]);
  if (images.length === 0) return null;
  return (
    <RowBody
      footer={(
        <>
          <span className="px-1 text-cx-fg-3">{images.length} 张图片</span>
          <span className="flex-1" />
          {onSelect ? <Button size="xs" variant="ghost" onClick={onSelect} className="text-cx-fg-3">查看详情</Button> : null}
        </>
      )}
    >
      <div className="flex flex-wrap gap-2 py-1" data-testid="cx-tool-image-preview">
        {images.map((img, index) => (
          <a
            key={`${img.src.slice(0, 48)}:${index}`}
            href={img.src}
            target="_blank"
            rel="noreferrer"
            className="block overflow-hidden rounded-lg border border-cx-border bg-cx-bg-subtle transition-opacity hover:opacity-90"
            title={img.alt || "点击查看大图"}
          >
            <img
              src={img.src}
              alt={img.alt || "工具图片预览"}
              className="max-h-40 max-w-[260px] object-contain"
              loading="lazy"
            />
          </a>
        ))}
      </div>
    </RowBody>
  );
}

function EditDiff({ tool, onSelect, onOpenDiff }: { tool: PresentableTool; onSelect?: () => void; onOpenDiff?: (filePath?: string) => void }) {
  const lines = useMemo(() => toolEditLines(tool) ?? [], [tool]);
  const path = toolEditStat(tool)?.paths[0];
  return (
    <RowBody
      footer={(
        <>
          <span className="flex-1" />
          {onOpenDiff && !isActive(tool) ? <Button size="xs" variant="ghost" onClick={() => onOpenDiff(path)} className="text-cx-fg-3">在变更中查看</Button> : null}
          {onSelect ? <Button size="xs" variant="ghost" onClick={onSelect} className="text-cx-fg-3">查看详情</Button> : null}
        </>
      )}
    >
      <div className="font-cx-mono text-cx-xs leading-5">
        {lines.map((line, index) => (
          <div
            key={line.id}
            className={cn(
              "-mx-3 whitespace-pre-wrap break-all px-3",
              index < 24 && "cx-diff-in",
              line.type === "added" && "bg-cx-success/[0.08] text-cx-success",
              line.type === "removed" && "bg-cx-danger/[0.08] text-cx-danger",
              line.type === "context" && "text-cx-fg-3",
            )}
            style={index < 24 ? { animationDelay: `${index * 14}ms` } : undefined}
          >
            <span className="inline-block w-4 select-none">{line.type === "added" ? "+" : line.type === "removed" ? "−" : " "}</span>
            {line.content}
          </div>
        ))}
      </div>
    </RowBody>
  );
}

function ToolActivityRowView({
  row,
  tool,
  tools: rowTools,
  threadId,
  onSelectTool,
  onOpenDiff,
  fresh = false,
  enterDelay,
  peek = false,
  tree = false,
}: {
  row: ToolActivityRow;
  tool: PresentableTool;
  tools?: PresentableTool[];
  threadId?: string;
  onSelectTool?: (tool: PresentableTool) => void;
  onOpenDiff?: (filePath?: string) => void;
  fresh?: boolean;
  enterDelay?: number;
  peek?: boolean;
  tree?: boolean;
}) {
  const {liveCommandPanelDisabled, shortenLongCommands} = useChatPreferences();
  const [open, setOpen] = useState(false);
  const active = isActive(tool);
  const sawActive = useEver(active);
  const justFailed = tool.status === "failed" && sawActive;
  useEffect(() => {
    if (justFailed && row.body === "output") setOpen(true);
  }, [justFailed, row.body]);
  const expandable = Boolean(row.body) && !(row.body === "diff" && tool.status === "failed");
  if (!shortenLongCommands && row.command) row = {...row, parts: [{text: active ? "正在运行" : "运行", tone: "verb"}, {text: " "}, {text: row.command, tone: "mono"}]};
  const text = toolActivityText(row);
  const page = row.category === "browse" && row.title ? toSourceViews([{ url: row.title }])[0] : undefined;
  const showPeek = useHeld(!liveCommandPanelDisabled && peek && active && !open && row.body === "output", PEEK_DELAY_MS);
  const repeatPart = row.count && row.count > 1 ? row.parts.find((part) => part.tone === "muted" && part.text.endsWith(" 处")) : undefined;
  const enterStyle: CSSProperties | undefined = enterDelay != null ? { animationDelay: `${enterDelay}ms` } : undefined;
  return (
    <div
      className={cn("min-w-0", tree && "cx-tree-item", fresh ? (tree ? "cx-reveal" : "cx-enter") : enterDelay != null && "cx-enter-soft")}
      style={enterStyle}
      data-testid="cx-tool-row"
      data-status={tool.status}
      data-category={row.category}
      data-fresh={fresh || undefined}
    >
      <div className="min-w-0">
      <div className="flex min-w-0 flex-wrap items-center gap-x-2">
      <button
        type="button"
        onClick={expandable ? () => setOpen((value) => !value) : (onSelectTool ? () => onSelectTool(tool) : undefined)}
        disabled={!expandable && !onSelectTool}
        aria-expanded={expandable ? open : undefined}
        aria-label={expandable ? undefined : `${text}，查看详情`}
        title={row.title}
        className="cx-row-hit group/row flex h-7 min-w-0 max-w-full items-center gap-1.5 rounded-md text-left text-cx-sm text-cx-fg-3 outline-none transition-colors hover:text-cx-fg-2 focus-visible:ring-2 focus-visible:ring-cx-focus disabled:cursor-default"
      >
        {page ? <SourceFavicon source={page} size={14} /> : null}
        <SwapText value={`${active ? "active" : tool.status}:${text}`} className="min-w-0">
          {active ? <LiveLabel text={text} /> : <RowParts row={tool.resources?.length
            ? { ...row, parts: row.parts.filter((part) => part !== repeatPart && !tool.resources?.some((file) => file.name === part.text.trim())) }
            : row} />}
        </SwapText>
        {row.additions ? (
          <CountUp value={row.additions} from={sawActive || fresh ? 0 : undefined} prefix="+" className="shrink-0 font-cx-mono text-cx-xs text-cx-success" />
        ) : null}
        {row.deletions ? (
          <CountUp value={row.deletions} from={sawActive || fresh ? 0 : undefined} prefix="−" className="shrink-0 font-cx-mono text-cx-xs text-cx-danger" />
        ) : null}
        <StatusMark tool={tool} pop={sawActive} />
        {expandable ? (
          <DisclosureChevron open={open} className={cn(!open && "opacity-0 group-hover/row:opacity-100 group-focus-visible/row:opacity-100 [@media(hover:none)]:opacity-100")} />
        ) : null}
      </button>
      <ToolFileLinks files={tool.resources} />
      {repeatPart && tool.resources?.length ? <span className="shrink-0 text-cx-sm text-cx-fg-4">{repeatPart.text.trim()}</span> : null}
      </div>
      {expandable ? (
        <Collapse open={open} enterDuration={0.26} exitDuration={0.18}>
          {row.body === "output" ? (rowTools?.length ? rowTools : [tool]).map((item) => (
            <CommandOutput key={item.id} tool={item} threadId={threadId} onSelect={onSelectTool ? () => onSelectTool(item) : undefined} showCommand={Boolean(row.command)} />
          )) : null}
          {row.body === "diff" ? <EditDiff tool={tool} onSelect={onSelectTool ? () => onSelectTool(tool) : undefined} onOpenDiff={onOpenDiff} /> : null}
          {row.body === "image" ? <ImagePreview tool={tool} onSelect={onSelectTool ? () => onSelectTool(tool) : undefined} /> : null}
        </Collapse>
      ) : null}
      {row.body === "output" ? (
        <Collapse open={showPeek} enterDuration={0.26} exitDuration={0.34}>
          <LiveOutputPeek tool={tool} />
        </Collapse>
      ) : null}
      {!expandable && tool.status === "failed" && tool.error ? (
        <p className={cn("mb-1 line-clamp-2 break-words font-cx-mono text-cx-xs leading-5 text-cx-danger", sawActive && "cx-enter")}>{String(tool.error)}</p>
      ) : null}
      </div>
    </div>
  );
}

export type ToolEntry = { row: ToolActivityRow; tool: PresentableTool; tools: PresentableTool[] };

export function toolEntries(tools: readonly PresentableTool[]): ToolEntry[] {
  return mergeRepeatedReads(tools.flatMap((tool) => toolActivityRows(tool).map((row) => ({ row, tool }))));
}

export const ToolStreamRow = memo(ToolActivityRowView, (prev, next) => (
  prev.row.key === next.row.key
  && prev.fresh === next.fresh
  && prev.peek === next.peek
  && prev.tree === next.tree
  && prev.enterDelay === next.enterDelay
  && prev.threadId === next.threadId
  && prev.onSelectTool === next.onSelectTool
  && prev.onOpenDiff === next.onOpenDiff
  && sameToolRecord(prev.tool, next.tool)
  && sameTools(prev.tools, next.tools)
));
