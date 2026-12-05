"use client";

import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState, type ReactNode, type UIEvent } from "react";
import { cn } from "@/lib/cn";
import { Icon } from "@muteki/ui";
import { Collapse, ScrollArea, ShimmerText, Spinner } from "@muteki/ui";
import { ChatMarkdown } from "@/components/chat/markdown/ChatMarkdown";
import { ElapsedTimer } from "@/components/chat/timeline/ElapsedTimer";
import { ToolStreamRow, toolEntries, type ToolEntry } from "@/components/chat/timeline/ToolActivityGroup";
import { WebSearchBlock } from "@/components/chat/timeline/WebSearchBlock";
import { DisclosureChevron, DisclosureRow } from "@/components/chat/timeline/Disclosure";
import { SwapText, useEver, useFollowBottom, useFreshKeys, WorkingGlyph } from "@/components/chat/timeline/turnMotion";
import {
  countActivity,
  countFailedTools,
  formatTurnDuration,
  formatTurnHeader,
  isWebResearchTool,
  isWebSearchTool,
  reasoningSummaryTitle,
  summarizeToolActivity,
  toolActivityRows,
  unqualifiedToolName,
  type PresentableTool,
} from "@/components/chat/timeline/toolPresentation";
import { ConversationMessage, type ConversationMessageProps } from "./ConversationMessage";
import { toolDrawerPayload } from "./toolDrawerPayload";
import { groupWork, type ReasoningSegment, type WorkPart, type WorkUnit } from "./turnWorkGroups";
import { ConversationSubagentGroup } from "./ConversationSubagentGroup";
import { compactNumber } from "../chat/composer/format";
import { isDelegationTool, type ConversationAgentNodeView } from "./conversationAgentTree";
import type { DrawerDetailPayload } from "./ConversationDetailsDrawer";
import {
  resolveConversationTurnDurationMs,
  type ConversationToolRecord,
  type ConversationTurnSegment,
  type ConversationTurnTiming,
  type ConversationTextSpan,
} from "./conversationEventViews";

type CompactionSegment = Extract<ConversationTurnSegment, { kind: "compaction" }>;

const STREAM_WINDOW = 60;
const STREAM_GROW_EDGE_PX = 120;
const formatThinkingClock = (ms: number) => formatTurnDuration(Math.max(1000, ms));

function isActiveTool(tool: PresentableTool): boolean {
  return tool.status === "running" || tool.status === "pending";
}

function FailedCount({ count }: { count: number }) {
  return <span className="inline-flex h-5 shrink-0 items-center rounded-full bg-cx-danger/10 px-1.5 text-cx-xs leading-5 text-cx-danger">{count} 条失败</span>;
}

function LiveThinkingLine({ label }: { label: string }) {
  return (
    <div className="cx-enter flex h-7 items-center text-cx-sm text-cx-fg-3" data-testid="turn-process-live">
      <SwapText value={label} className="min-w-0"><ShimmerText className="inline">{label}</ShimmerText></SwapText>
    </div>
  );
}

function ThinkingBlock({ segment, live, fresh, threadId }: { segment: ReasoningSegment; live: boolean; fresh: boolean; threadId?: string }) {
  const [manualOpen, setManualOpen] = useState<boolean | null>(null);
  const [startedAt] = useState(() => Date.now());
  const [observedMs, setObservedMs] = useState<number | null>(null);
  const sawLive = useEver(live);
  useEffect(() => {
    if (!live && sawLive && observedMs == null) setObservedMs(Date.now() - startedAt);
  }, [live, sawLive, observedMs, startedAt]);
  const hasText = Boolean(segment.text.trim());
  const open = hasText && (live || (manualOpen ?? true));
  const ms = segment.durationMs ?? observedMs;
  const doneLabel = ms ? `已思考 ${formatThinkingClock(ms)}` : "已思考";
  return (
    <div className={cn("min-w-0 pb-1 pt-0.5", fresh && "cx-enter")} data-fresh={fresh || undefined} data-testid="turn-process-thinking" data-live={live || undefined}>
      <button
        type="button"
        onClick={() => setManualOpen(!open)}
        disabled={!hasText || live}
        aria-expanded={hasText ? open : undefined}
        data-testid="turn-process-thinking-toggle"
        className="cx-row-hit group/think flex h-7 min-w-0 max-w-full items-center gap-1.5 rounded-md text-left text-cx-sm text-cx-fg-3 outline-none transition-colors hover:text-cx-fg-2 focus-visible:ring-2 focus-visible:ring-cx-focus disabled:cursor-default disabled:hover:text-cx-fg-3"
      >
        <SwapText value={live ? "live" : doneLabel} className="min-w-0">
          {live ? <ShimmerText className="inline">思考中 · <ElapsedTimer startMs={startedAt} format={formatThinkingClock} /></ShimmerText> : doneLabel}
        </SwapText>
        {hasText ? <DisclosureChevron open={open} /> : null}
      </button>
      {hasText ? (
        <Collapse open={open} enterDuration={0.26} exitDuration={0.2}>
          <div className="min-w-0 pb-1.5 pl-[18px] text-cx-fg-2">
            <ChatMarkdown text={segment.text} streaming={live} size="sm" threadId={threadId} />
          </div>
        </Collapse>
      ) : null}
    </div>
  );
}

type StreamItem =
  | { kind: "thinking"; key: string; segment: ReasoningSegment; live: boolean }
  | { kind: "search"; key: string; tool: ConversationToolRecord }
  | { kind: "tool"; key: string; entry: ToolEntry };

function streamItems(parts: readonly WorkPart[], live: boolean): StreamItem[] {
  const items: StreamItem[] = [];
  parts.forEach((part, index) => {
    if (part.kind === "thinking") {
      const streaming = live && index === parts.length - 1 && part.segment.durationMs == null;
      items.push({ kind: "thinking", key: `thinking-${index}`, segment: part.segment, live: streaming });
      return;
    }
    let run: ConversationToolRecord[] = [];
    const flush = () => {
      for (const entry of toolEntries(run)) items.push({ kind: "tool", key: `tool-${entry.row.key}`, entry });
      run = [];
    };
    for (const tool of part.tools) {
      if (isWebSearchTool(tool) && !tool.resources?.length) {
        flush();
        items.push({ kind: "search", key: `search-${tool.id}`, tool });
      } else {
        run.push(tool);
      }
    }
    flush();
  });
  return items;
}

function WorkStream({ parts, live, startAtLatest, threadId, onSelectTool, onOpenDiff }: {
  parts: WorkPart[];
  live: boolean;
  startAtLatest: boolean;
  threadId?: string;
  onSelectTool: (tool: PresentableTool) => void;
  onOpenDiff?: (filePath?: string) => void;
}) {
  const items = useMemo(() => streamItems(parts, live), [parts, live]);
  const anyActive = items.some((item) => (item.kind === "tool" ? isActiveTool(item.entry.tool) : item.kind === "search" ? isActiveTool(item.tool) : item.live));
  const isFresh = useFreshKeys(items.map((item) => item.key), live || anyActive);
  const follow = useFollowBottom(live);
  const [limit, setLimit] = useState(STREAM_WINDOW);
  const [detachedAnchor, setDetachedAnchor] = useState<{ start: number; key: string | null } | null>(null);
  const [prevState, setPrevState] = useState(() => ({
    detached: follow.detached,
    live,
    start: Math.max(0, items.length - STREAM_WINDOW),
    firstKey: items[Math.max(0, items.length - STREAM_WINDOW)]?.key ?? null,
  }));
  const resolveStart = (anchor: { start: number; key: string | null } | null, currentLimit: number) => {
    if (!anchor) return Math.max(0, items.length - currentLimit);
    if (anchor.key) {
      const index = items.findIndex((item) => item.key === anchor.key);
      if (index >= 0) return index;
    }
    return Math.min(anchor.start, items.length);
  };
  let effectiveAnchor = detachedAnchor;
  let effectiveLimit = limit;
  if (follow.detached && !prevState.detached) {
    effectiveAnchor = { start: prevState.start, key: prevState.firstKey };
    setDetachedAnchor(effectiveAnchor);
  } else if (!follow.detached && prevState.detached) {
    if (!live && detachedAnchor) {
      const preservedStart = resolveStart(detachedAnchor, limit);
      effectiveLimit = Math.max(limit, items.length - preservedStart);
      setLimit(effectiveLimit);
    } else if (live) {
      effectiveLimit = STREAM_WINDOW;
      setLimit(effectiveLimit);
    }
    effectiveAnchor = null;
    setDetachedAnchor(null);
  }
  const start = resolveStart(effectiveAnchor, effectiveLimit);
  const firstKey = items[start]?.key ?? null;
  if (
    follow.detached !== prevState.detached ||
    live !== prevState.live ||
    start !== prevState.start ||
    firstKey !== prevState.firstKey
  ) {
    setPrevState({ detached: follow.detached, live, start, firstKey });
  }
  const shown = start > 0 ? items.slice(start) : items;
  const followRef = follow.ref;
  const node = useRef<HTMLDivElement | null>(null);
  const heightBeforeGrow = useRef<number | null>(null);
  const setNode = useCallback((el: HTMLDivElement | null) => {
    node.current = el;
    followRef(el);
  }, [followRef]);
  useLayoutEffect(() => {
    const el = node.current;
    if (el && startAtLatest) el.scrollTop = el.scrollHeight;
  }, [startAtLatest]);
  useLayoutEffect(() => {
    const el = node.current;
    if (!el || heightBeforeGrow.current == null) return;
    el.scrollTop += el.scrollHeight - heightBeforeGrow.current;
    heightBeforeGrow.current = null;
  }, [start]);
  const onScroll = (event: UIEvent<HTMLDivElement>) => {
    const el = event.currentTarget;
    if (el.scrollTop > STREAM_GROW_EDGE_PX || start <= 0 || heightBeforeGrow.current != null) return;
    heightBeforeGrow.current = el.scrollHeight;
    if (effectiveAnchor) {
      const nextStart = Math.max(0, start - STREAM_WINDOW);
      setDetachedAnchor({ start: nextStart, key: items[nextStart]?.key ?? null });
    } else {
      setLimit((value) => value + STREAM_WINDOW);
    }
  };
  const lastPart = parts.at(-1);
  const waiting = live && lastPart?.kind === "tools" && !lastPart.tools.some(isActiveTool);
  return (
    <div className="relative min-w-0" data-testid="turn-process-work-body">
      <ScrollArea
        ref={setNode}
        onScroll={onScroll}
        data-live={live || undefined}
        className={cn("cx-work-stream pl-3 pr-2", live ? "cx-no-scrollbar max-h-52" : "max-h-[min(26rem,55dvh)]")}
      >
        <div className="flex min-w-0 flex-col">
          {shown.map((item) => {
            const fresh = isFresh(item.key);
            if (item.kind === "thinking") return <ThinkingBlock key={item.key} segment={item.segment} live={item.live} fresh={fresh} threadId={threadId} />;
            if (item.kind === "search") return <WebSearchBlock key={item.key} tool={item.tool} fresh={fresh} onSelect={onSelectTool} />;
            return (
              <ToolStreamRow
                key={item.key}
                row={item.entry.row}
                tool={item.entry.tool}
                tools={item.entry.tools}
                threadId={threadId}
                onSelectTool={onSelectTool}
                onOpenDiff={onOpenDiff}
                fresh={fresh}
                peek={live && isActiveTool(item.entry.tool)}
              />
            );
          })}
          {waiting ? <LiveThinkingLine label="正在思考" /> : null}
        </div>
      </ScrollArea>
      <button
        type="button"
        onClick={follow.jump}
        tabIndex={follow.detached ? undefined : -1}
        aria-hidden={follow.detached ? undefined : true}
        data-on={follow.detached || undefined}
        className="cx-jump cx-press inline-flex h-[26px] items-center gap-1 whitespace-nowrap rounded-full bg-cx-elevated px-2.5 text-cx-xs text-cx-fg-3 shadow-cx-pop outline-none hover:text-cx-fg focus-visible:ring-2 focus-visible:ring-cx-focus"
        data-testid="turn-process-jump-latest"
      >
        <Icon name="arrowDown" size={12} />
        回到最新
      </button>
    </div>
  );
}

type PrepareWorkGroupReveal = (group: HTMLElement, active: boolean) => {
  finish: () => void;
  cancel: () => void;
} | undefined;

const WORK_GROUP_ENTER_EASE = [0.25, 0.2, 0.2, 1] as const;

function WorkGroupRow({ unit, active, threadId, prepareWorkGroupReveal, onSelectTool, onOpenDiff }: {
  unit: WorkUnit;
  active: boolean;
  threadId?: string;
  prepareWorkGroupReveal?: PrepareWorkGroupReveal;
  onSelectTool: (tool: PresentableTool) => void;
  onOpenDiff?: (filePath?: string) => void;
}) {
  const [manualOpen, setManualOpen] = useState<boolean | null>(null);
  const groupRef = useRef<HTMLDivElement>(null);
  const revealRef = useRef<ReturnType<PrepareWorkGroupReveal>>(undefined);
  useEffect(() => () => revealRef.current?.cancel(), []);
  const open = manualOpen ?? active;
  const allTools = useMemo(() => unit.parts.flatMap((part) => (part.kind === "tools" ? part.tools : [])), [unit.parts]);
  const rows = useMemo(() => allTools.flatMap(toolActivityRows), [allTools]);
  const thoughts = unit.parts.flatMap((part) => (part.kind === "thinking" ? [part.segment] : []));
  const title = thoughts.reduce((latest, segment) => reasoningSummaryTitle(segment.text) || latest, "");
  const thinkingMs = thoughts.reduce((sum, segment) => sum + (segment.durationMs ?? 0), 0);
  const failed = countFailedTools(allTools);
  const counts = summarizeToolActivity(rows, active);
  const thinkingLabel = thinkingMs > 0 ? `已思考 ${formatTurnDuration(thinkingMs)}` : "已思考";
  const label = title || counts || (active ? "正在思考" : thinkingLabel);
  const hint = [label, counts && counts !== label ? counts : "", !active && thinkingMs > 0 && label !== thinkingLabel ? `思考 ${formatTurnDuration(thinkingMs)}` : ""]
    .filter(Boolean).join("\n");
  return (
    <div ref={groupRef} className="min-w-0" data-testid="turn-process-work" data-active={active || undefined}>
      <button
        type="button"
        onClick={() => {
          revealRef.current?.cancel();
          revealRef.current = !open && groupRef.current ? prepareWorkGroupReveal?.(groupRef.current, active) : undefined;
          setManualOpen(!open);
        }}
        aria-expanded={open}
        title={hint}
        data-testid="turn-process-work-toggle"
        className="cx-row-hit group/work flex h-7 min-w-0 max-w-full items-center gap-1.5 rounded-md text-left text-cx-sm text-cx-fg-3 outline-none transition-colors hover:text-cx-fg-2 focus-visible:ring-2 focus-visible:ring-cx-focus"
      >
        <SwapText value={`${active ? "live" : "done"}:${label}`} className="min-w-0">
          {active ? <ShimmerText className="inline">{label}</ShimmerText> : label}
        </SwapText>
        {failed ? <FailedCount count={failed} /> : null}
        <DisclosureChevron
          open={open}
          className={cn(!open && "opacity-0 group-hover/work:opacity-100 group-focus-visible/work:opacity-100 [@media(hover:none)]:opacity-100")}
        />
      </button>
      <Collapse open={open} stableGeometry enterDuration={0.32} enterEase={WORK_GROUP_ENTER_EASE} exitDuration={0.2} onOpened={() => {
        revealRef.current?.finish();
        revealRef.current = undefined;
      }}>
        <WorkStream parts={unit.parts} live={active} startAtLatest={manualOpen === true} threadId={threadId} onSelectTool={onSelectTool} onOpenDiff={onOpenDiff} />
      </Collapse>
    </div>
  );
}

function CompactionEntry({ segment, active }: { segment: CompactionSegment; active: boolean }) {
  const [summaryOpen, setSummaryOpen] = useState(false);
  const kind = segment.trigger === "auto" ? "自动压缩上下文" : "压缩上下文";
  const title = active ? `正在${kind}`
    : segment.status === "started" ? `${kind}未收到结束信号`
      : segment.status === "failed" ? `${kind}失败`
        : segment.status === "interrupted" ? `${kind}已中断`
          : segment.confirmed ? `已${kind}` : "压缩命令已结束（引擎未上报压缩结果）";
  const tokens = segment.tokensBefore != null
    ? `${compactNumber(segment.tokensBefore)} → ${segment.tokensAfter != null ? compactNumber(segment.tokensAfter) : "?"} tok`
    : "";
  return (
    <div className="min-w-0 text-cx-sm" data-testid="conversation-compaction-entry">
      <div className={cn("flex min-h-7 flex-wrap items-center gap-x-2", segment.status === "failed" ? "text-cx-danger" : "text-cx-fg-3")}>
        {active ? <ShimmerText>{title}</ShimmerText> : <span>{title}</span>}
        {tokens ? <span className="cx-tabular font-cx-mono text-cx-xs text-cx-fg-4">{tokens}</span> : null}
      </div>
      {segment.message ? (
        <p className={cn("text-cx-xs leading-snug", segment.status === "failed" ? "text-cx-danger" : "text-cx-fg-4")}>{segment.message}</p>
      ) : null}
      {segment.summary ? (
        <div className="mt-0.5 text-cx-xs text-cx-fg-3">
          <DisclosureRow open={summaryOpen} onToggle={() => setSummaryOpen((value) => !value)} className="h-6 text-cx-xs text-cx-fg-4" testId="turn-process-compaction-toggle">
            压缩摘要
          </DisclosureRow>
          <Collapse open={summaryOpen} enterDuration={0.26} exitDuration={0.18}>
            <p className="whitespace-pre-wrap pb-1 leading-snug text-cx-fg-2">{segment.summary}</p>
          </Collapse>
        </div>
      ) : null}
    </div>
  );
}

type CitationActions = Pick<ConversationMessageProps, "onCiteSelection" | "onAskSideChat">;

const Narration = memo(function Narration({ text, streaming, restoreKey, threadId, turnId, spans, sourceMessages, onCiteSelection, onAskSideChat }: CitationActions & { text: string; streaming: boolean; restoreKey?: object | true; threadId?: string; turnId: string; spans?: ConversationTextSpan[]; sourceMessages?: ConversationMessageProps["sourceMessages"] }) {
  return (
    <ConversationMessage
      role="assistant"
      turnId={turnId}
      text={text}
      isStreaming={streaming}
      restoreKey={restoreKey}
      showIdentity={false}
      showActions={false}
      threadId={threadId}
      citationSources={spans || []}
      sourceMessages={sourceMessages}
      onCiteSelection={onCiteSelection}
      onAskSideChat={onAskSideChat}
    />
  );
});

export interface ConversationTurnProcessProps extends CitationActions {
  prepareWorkGroupReveal?: PrepareWorkGroupReveal;
  turnId: string;
  status: string;
  segments: ConversationTurnSegment[];
  running?: boolean;
  restoreKey?: object | true;
  liveIndicator?: boolean;
  processRecorded?: boolean;
  timing?: ConversationTurnTiming;
  turnCreatedAt?: string;
  turnCompletedAt?: string;
  forceOpen?: boolean | null;
  onOpenChange?: (open: boolean) => void;
  planSummary?: string;
  onOpenDrawer: (payload: DrawerDetailPayload) => void;
  threadId?: string;
  onOpenToolDiff?: (turnId: string, filePath?: string) => void;
  agentRoots?: ConversationAgentNodeView[];
  agentTools?: Record<string, ConversationToolRecord[]>;
  onOpenThread?: (threadId: string) => void;
  onCancelSubagent?: (subagentId: string) => void | Promise<void>;
  answerText?: string;
  sourceMessages?: ConversationMessageProps["sourceMessages"];
}

const NO_AGENTS: ConversationAgentNodeView[] = [];
const NO_AGENT_TOOLS: Record<string, ConversationToolRecord[]> = {};

type NarrationUnit = { kind: "narration"; key: string; text: string; streaming: boolean; turnId: string; spans?: ConversationTextSpan[] };

type RawTurnUnit =
  | NarrationUnit
  | { kind: "tools"; key: string; tools: ConversationToolRecord[]; research: boolean }
  | { kind: "subagents"; key: string; agentIds: string[] }
  | { kind: "compaction"; key: string; segment: CompactionSegment; active: boolean }
  | { kind: "thinking"; key: string; segments: ReasoningSegment[] };

type TurnUnit =
  | NarrationUnit
  | { kind: "subagents"; key: string; agentIds: string[] }
  | { kind: "compaction"; key: string; segment: CompactionSegment; active: boolean }
  | WorkUnit;

function isPlatformSpawnTool(tool: ConversationToolRecord): boolean {
  const name = unqualifiedToolName(tool.name || "");
  return name === "muteki_start_thread" || name === "muteki_spawn_subagent";
}

function isNativeDelegationTool(tool: ConversationToolRecord): boolean {
  if (unqualifiedToolName(tool.name || "").startsWith("muteki_")) return false;
  return isDelegationTool(tool);
}

function toolMentionsAgent(tool: ConversationToolRecord, agentId: string): boolean {
  if (agentId.length < 8) return false;
  return `${tool.argsSummary || ""}\n${tool.outputSummary || ""}`.includes(agentId);
}

function anchorSubagentTools(
  segments: ConversationTurnSegment[],
  roots: ConversationAgentNodeView[],
): Map<ConversationToolRecord, string[]> {
  const anchors = new Map<ConversationToolRecord, string[]>();
  const used = new Set<string>();
  const tools: ConversationToolRecord[] = [];
  for (const segment of segments) {
    if (segment.kind === "tools") tools.push(...segment.tools);
  }
  const claim = (tool: ConversationToolRecord, agent: ConversationAgentNodeView) => {
    if (used.has(agent.agentId)) return;
    used.add(agent.agentId);
    const list = anchors.get(tool) ?? [];
    list.push(agent.agentId);
    anchors.set(tool, list);
  };

  for (const tool of tools) {
    for (const agent of roots) {
      if (used.has(agent.agentId)) continue;
      if (agent.agentId === tool.id || (agent.callId != null && agent.callId === tool.id)) {
        claim(tool, agent);
      }
    }
  }

  for (const tool of tools) {
    if (!isPlatformSpawnTool(tool) && !isNativeDelegationTool(tool)) continue;
    for (const agent of roots) {
      if (used.has(agent.agentId)) continue;
      if (toolMentionsAgent(tool, agent.agentId)) claim(tool, agent);
    }
  }

  return anchors;
}

function countActiveAgents(roots: ConversationAgentNodeView[]): number {
  let active = 0;
  const walk = (nodes: ConversationAgentNodeView[]) => {
    for (const node of nodes) {
      const status = String(node.status || "").toLowerCase();
      const delivery = String(node.delivery || "").toLowerCase();
      const settledDelivery = delivery === "awaiting_settle" || delivery === "settled" || delivery === "not_delivered";
      if (!settledDelivery && (status === "running" || status === "pending")) {
        active += 1;
      }
      walk(node.children);
    }
  };
  walk(roots);
  return active;
}

function subagentUnit(agentIds: string[]): Extract<RawTurnUnit, { kind: "subagents" }> {
  return { kind: "subagents", key: `subagents-${agentIds[0] || "empty"}`, agentIds };
}

function appendTurnUnit(target: RawTurnUnit[], unit: RawTurnUnit): void {
  const prev = target.at(-1);
  if (unit.kind === "thinking" && prev?.kind === "thinking") {
    target[target.length - 1] = { ...prev, segments: [...prev.segments, ...unit.segments] };
    return;
  }
  if (unit.kind === "subagents" && prev?.kind === "subagents") {
    const merged = [...prev.agentIds];
    for (const id of unit.agentIds) {
      if (!merged.includes(id)) merged.push(id);
    }
    target[target.length - 1] = {
      kind: "subagents",
      key: `subagents-${merged[0] || "empty"}`,
      agentIds: merged,
    };
    return;
  }
  target.push(unit);
}

function buildTurnUnits(
  segments: ConversationTurnSegment[],
  running: boolean,
  roots: ConversationAgentNodeView[],
  pins: Map<string, number>,
): { units: TurnUnit[]; reasoningTitle: string; reasoningSummaries: ReasoningSegment[] } {
  const anchors = anchorSubagentTools(segments, roots);
  const chunks: RawTurnUnit[][] = [];
  let group: Extract<RawTurnUnit, { kind: "tools" }> | null = null;
  let reasoningTitle = "";
  const reasoningSummaries: ReasoningSegment[] = [];
  const placed = new Set<string>();
  segments.forEach((segment, index) => {
    const chunk: RawTurnUnit[] = [];
    chunks.push(chunk);
    const last = index === segments.length - 1;
    if (segment.kind === "thinking") {
      reasoningTitle = reasoningSummaryTitle(segment.text) || reasoningTitle;
      if (segment.text.trim()) {
        reasoningSummaries.push(segment);
        group = null;
        appendTurnUnit(chunk, { kind: "thinking", key: `thinking-${index}`, segments: [segment] });
      }
      return;
    }
    if (segment.kind === "text") {
      if (!segment.text.trim()) return;
      group = null;
      appendTurnUnit(chunk, { kind: "narration", key: `text-${index}`, text: segment.text, streaming: running && last, turnId: segment.turnId, spans: segment.spans });
      return;
    }
    if (segment.kind === "compaction") {
      group = null;
      appendTurnUnit(chunk, { kind: "compaction", key: `compaction-${index}`, segment, active: running && segment.status === "started" });
      return;
    }
    for (const tool of segment.tools) {
      const agentIds = anchors.get(tool);
      if (agentIds?.length) {
        group = null;
        for (const agentId of agentIds) placed.add(agentId);
        appendTurnUnit(chunk, subagentUnit(agentIds));
        continue;
      }
      const research = isWebResearchTool(tool);
      if (!group || group.research !== research) {
        group = { kind: "tools", key: `tools-${tool.id}`, tools: [], research };
        appendTurnUnit(chunk, group);
      }
      group.tools.push(tool);
    }
  });

  const byPin = new Map<number, string[]>();
  for (const agent of roots) {
    if (placed.has(agent.agentId)) continue;
    let pin = pins.get(agent.agentId);
    if (pin == null) {
      pin = segments.length > 0 ? segments.length - 1 : -1;
      pins.set(agent.agentId, pin);
    }
    if (segments.length === 0) pin = -1;
    else pin = Math.min(Math.max(pin, 0), segments.length - 1);
    const list = byPin.get(pin) ?? [];
    list.push(agent.agentId);
    byPin.set(pin, list);
  }

  const units: RawTurnUnit[] = [];
  const untimed = byPin.get(-1);
  if (untimed?.length) appendTurnUnit(units, subagentUnit(untimed));
  chunks.forEach((chunk, index) => {
    for (const unit of chunk) appendTurnUnit(units, unit);
    const extra = byPin.get(index);
    if (extra?.length) appendTurnUnit(units, subagentUnit(extra));
  });
  return { units: groupWork(units), reasoningTitle, reasoningSummaries };
}

function parseStart(value?: string): number | null {
  if (!value) return null;
  const parsed = Date.parse(value);
  return Number.isFinite(parsed) ? parsed : null;
}

interface TurnBodyProps extends CitationActions {
  prepareWorkGroupReveal?: PrepareWorkGroupReveal;
  units: TurnUnit[];
  running: boolean;
  restoreKey?: object | true;
  live: boolean;
  liveFallback: string;
  trailingLive: boolean;
  threadId?: string;
  sourceMessages?: ConversationMessageProps["sourceMessages"];
  agentRoots: ConversationAgentNodeView[];
  agentTools: Record<string, ConversationToolRecord[]>;
  onOpenDrawer: (payload: DrawerDetailPayload) => void;
  onOpenThread?: (threadId: string) => void;
  onCancelSubagent?: (subagentId: string) => void | Promise<void>;
  onSelectTool: (tool: PresentableTool) => void;
  onOpenDiff?: (filePath?: string) => void;
}

function TurnBody({
  prepareWorkGroupReveal,
  units,
  running,
  restoreKey,
  live,
  liveFallback,
  trailingLive,
  threadId,
  sourceMessages,
  agentRoots,
  agentTools,
  onOpenDrawer,
  onOpenThread,
  onCancelSubagent,
  onSelectTool,
  onOpenDiff,
  onCiteSelection,
  onAskSideChat,
}: TurnBodyProps) {
  const isFresh = useFreshKeys(units.map((unit) => unit.key), running);
  const rootsById = new Map(agentRoots.map((agent) => [agent.agentId, agent]));
  return (
    <div className="mt-2 flex min-w-0 flex-col gap-3" data-testid="turn-process-body">
      {units.map((unit, index) => {
        let content: ReactNode;
        if (unit.kind === "narration") {
          content = <Narration text={unit.text} streaming={unit.streaming} restoreKey={restoreKey} threadId={threadId} turnId={unit.turnId} spans={unit.spans} sourceMessages={sourceMessages} onCiteSelection={onCiteSelection} onAskSideChat={onAskSideChat} />;
        } else if (unit.kind === "work") {
          content = <WorkGroupRow unit={unit} active={live && index === units.length - 1} threadId={threadId} prepareWorkGroupReveal={prepareWorkGroupReveal} onSelectTool={onSelectTool} onOpenDiff={onOpenDiff} />;
        } else if (unit.kind === "compaction") {
          content = <CompactionEntry segment={unit.segment} active={unit.active} />;
        } else if (unit.kind === "subagents") {
          const roots = unit.agentIds.flatMap((agentId) => {
            const agent = rootsById.get(agentId);
            return agent ? [agent] : [];
          });
          content = (
            <ConversationSubagentGroup
              roots={roots}
              toolsByAgent={agentTools}
              threadId={threadId}
              onOpenDrawer={onOpenDrawer}
              onOpenThread={onOpenThread}
              onCancelSubagent={onCancelSubagent}
            />
          );
        }
        const fresh = isFresh(unit.key);
        return <div key={unit.key} className={cn("min-w-0", fresh && "cx-enter")} data-fresh={(fresh && unit.kind !== "work") || undefined}>{content}</div>;
      })}
      {trailingLive ? <LiveThinkingLine label={liveFallback} /> : null}
    </div>
  );
}

const EMPTY_TURN_STATS = { explore: 0, command: 0, agents: 0 };
const settledTurnStats = new Map<string, typeof EMPTY_TURN_STATS>();
const SETTLED_TURN_STATS_LIMIT = 500;

function rememberTurnStats(key: string, stats: typeof EMPTY_TURN_STATS) {
  settledTurnStats.delete(key);
  settledTurnStats.set(key, stats);
  if (settledTurnStats.size > SETTLED_TURN_STATS_LIMIT) {
    const oldest = settledTurnStats.keys().next().value;
    if (oldest != null) settledTurnStats.delete(oldest);
  }
}

export function ConversationTurnProcess({
  prepareWorkGroupReveal,
  turnId,
  status,
  segments,
  running = false,
  restoreKey,
  liveIndicator = true,
  processRecorded = false,
  timing,
  turnCreatedAt,
  turnCompletedAt,
  forceOpen = null,
  onOpenChange,
  planSummary = "",
  onOpenDrawer,
  threadId,
  onOpenToolDiff,
  agentRoots = NO_AGENTS,
  agentTools = NO_AGENT_TOOLS,
  onOpenThread,
  onCancelSubagent,
  answerText = "",
  sourceMessages,
  onCiteSelection,
  onAskSideChat,
}: ConversationTurnProcessProps) {
  const [manualOpen, setManualOpen] = useState<boolean | null>(null);
  const [answerStartedAt, setAnswerStartedAt] = useState<number | null>(null);
  const settledDurationMs = resolveConversationTurnDurationMs({
    timing,
    createdAt: turnCreatedAt,
    completedAt: turnCompletedAt,
  });
  const liveStart = running && settledDurationMs == null ? parseStart(timing?.startedAt || turnCreatedAt) : null;
  const answerStarted = Boolean(answerText.trim());
  const sawRunning = useEver(running);

  useEffect(() => {
    setManualOpen(null);
    setAnswerStartedAt(null);
  }, [turnId]);

  useLayoutEffect(() => {
    if (running && answerStarted && answerStartedAt == null) setAnswerStartedAt(Date.now());
  }, [running, answerStarted, answerStartedAt]);

  const activeAgentCount = useMemo(() => countActiveAgents(agentRoots), [agentRoots]);
  const subagentPins = useRef<{ turnId: string; pins: Map<string, number> }>({
    turnId: "",
    pins: new Map(),
  });
  if (subagentPins.current.turnId !== turnId) {
    subagentPins.current = { turnId, pins: new Map() };
  }
  const subagentPinMap = subagentPins.current.pins;
  const { units, reasoningTitle, reasoningSummaries } = useMemo(
    () => buildTurnUnits(segments, running, agentRoots, subagentPinMap),
    [segments, running, agentRoots, subagentPinMap],
  );

  const stats = useMemo(() => {
    const cacheKey = `${threadId ?? ""}:${turnId}`;
    const rows = units.flatMap((unit) => {
      if (unit.kind === "work") return unit.parts.flatMap((part) => (part.kind === "tools" ? part.tools.flatMap(toolActivityRows) : []));
      return [];
    });
    if (!rows.length && !agentRoots.length) return settledTurnStats.get(cacheKey) ?? EMPTY_TURN_STATS;
    const counts = countActivity(rows);
    const next = { explore: counts.explore, command: counts.command, agents: agentRoots.length };
    if (!running) rememberTurnStats(cacheKey, next);
    return next;
  }, [units, agentRoots, running, threadId, turnId]);

  const failedTools = useMemo(
    () => countFailedTools(units.flatMap((unit) => (unit.kind === "work" ? unit.parts.flatMap((part) => (part.kind === "tools" ? part.tools : [])) : []))),
    [units],
  );

  const handlersRef = useRef({ onOpenDrawer, onOpenToolDiff, turnId });
  useLayoutEffect(() => {
    handlersRef.current = { onOpenDrawer, onOpenToolDiff, turnId };
  });
  const selectTool = useCallback((tool: PresentableTool) => {
    handlersRef.current.onOpenDrawer(toolDrawerPayload(tool as ConversationToolRecord));
  }, []);
  const canOpenDiff = Boolean(onOpenToolDiff);
  const openDiff = useCallback((filePath?: string) => {
    handlersRef.current.onOpenToolDiff?.(handlersRef.current.turnId, filePath);
  }, []);

  const subagentsActive = activeAgentCount > 0;
  const collapsible = (!running || answerStarted) && !(running && subagentsActive);
  const open = collapsible ? (forceOpen ?? manualOpen ?? false) : true;
  const live = running && liveIndicator && !answerStarted;
  const lastUnit = units.at(-1);
  const lastSegment = segments.at(-1);
  const liveFallback = reasoningTitle || "正在思考";
  const trailingLive = live
    && lastUnit?.kind !== "work"
    && lastSegment?.kind !== "text"
    && !(lastUnit?.kind === "compaction" && lastUnit.active);

  if (!running && !units.length && !reasoningSummaries.length && !processRecorded) return null;

  const waitingAgents = !running && subagentsActive ? activeAgentCount : 0;
  const failedTurn = !running && status === "failed";
  const timeSplit = !running && timing?.toolMs != null && settledDurationMs != null
    ? `模型思考与回答 ${formatTurnDuration(Math.max(0, settledDurationMs - timing.toolMs))} · 工具调用 ${formatTurnDuration(timing.toolMs)}`
    : "";
  const frozenMs = answerStartedAt != null && liveStart != null ? Math.max(0, answerStartedAt - liveStart) : undefined;
  const headerStatus = running ? "completed" : status;
  const headerMs = running ? frozenMs : settledDurationMs;
  const collapsedLabel = formatTurnHeader(headerStatus, headerMs, EMPTY_TURN_STATS);
  const headerHint = collapsible ? [formatTurnHeader(headerStatus, headerMs, stats), timeSplit].filter(Boolean).join("\n") : undefined;

  const toggle = () => {
    const next = !open;
    setManualOpen(next);
    onOpenChange?.(next);
  };

  const popHeader = sawRunning;
  const headerKey = collapsible ? collapsedLabel : "working";
  const workingLabel = liveStart != null
    ? <>正在工作 · <ElapsedTimer startMs={liveStart} format={formatTurnDuration} /></>
    : "正在工作";
  const headerContent = collapsible ? collapsedLabel
    : live ? <ShimmerText className="inline">{workingLabel}</ShimmerText> : workingLabel;

  return (
    <section className="mb-3 mt-1 min-w-0" aria-label="本轮工作过程" data-running={running || undefined} data-testid="turn-process">
      <div className="flex min-h-7 flex-wrap items-center gap-2 text-cx-sm text-cx-fg-3">
        <button
          type="button"
          onClick={collapsible ? toggle : undefined}
          disabled={!collapsible}
          aria-expanded={collapsible ? open : undefined}
          title={headerHint}
          className={cn(
            "cx-press -ml-1 inline-flex min-w-0 max-w-full items-center gap-1.5 rounded-md px-1 py-0.5 outline-none transition-colors focus-visible:ring-2 focus-visible:ring-cx-focus",
            collapsible ? "hover:bg-cx-hover hover:text-cx-fg-2" : "cursor-default",
          )}
          data-testid={collapsible ? "turn-process-toggle" : "turn-process-working"}
        >
          {running && !collapsible ? <WorkingGlyph paused={!live} className="cx-enter" /> : null}
          {failedTurn ? <Icon name="circleAlert" size={14} className={cn("shrink-0 text-cx-danger", popHeader && "cx-pop")} /> : null}
          <SwapText value={headerKey} className={cn("min-w-0", failedTurn && "text-cx-danger")}>{headerContent}</SwapText>
          {collapsible ? <DisclosureChevron open={open} className={cn("-ml-0.5", popHeader && "cx-pop")} /> : null}
        </button>
        {planSummary ? (
          <span className="shrink-0 rounded-md bg-cx-hover px-1.5 text-cx-xs font-medium leading-5 text-cx-fg-3">{planSummary}</span>
        ) : null}
        {waitingAgents ? (
          <span className="inline-flex shrink-0 items-center gap-1 rounded-md bg-cx-accent-soft px-1.5 text-cx-xs font-medium leading-5 text-cx-accent" data-testid="turn-waiting-subagents">
            <Spinner size={10} />
            等待 {waitingAgents} 个委派线程
          </span>
        ) : null}
        {collapsible && failedTools ? <FailedCount count={failedTools} /> : null}
      </div>
      {sawRunning ? <div className="cx-work-rule" data-on={(running && !collapsible) || undefined} data-live={live || undefined} /> : null}
      <Collapse open={open} enterDuration={0.26} exitDuration={0.2}>
        <TurnBody
          prepareWorkGroupReveal={prepareWorkGroupReveal}
          units={units}
          running={running}
          restoreKey={restoreKey}
          live={live}
          liveFallback={liveFallback}
          trailingLive={trailingLive}
          threadId={threadId}
          sourceMessages={sourceMessages}
          agentRoots={agentRoots}
          agentTools={agentTools}
          onOpenDrawer={onOpenDrawer}
          onOpenThread={onOpenThread}
          onCancelSubagent={onCancelSubagent}
          onSelectTool={selectTool}
          onOpenDiff={canOpenDiff ? openDiff : undefined}
          onCiteSelection={onCiteSelection}
          onAskSideChat={onAskSideChat}
        />
      </Collapse>
    </section>
  );
}
