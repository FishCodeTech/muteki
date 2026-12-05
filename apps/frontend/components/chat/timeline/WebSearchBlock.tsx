"use client";

import { memo, useMemo, useState, type CSSProperties } from "react";
import { cn } from "@/lib/cn";
import { Icon, ShimmerText, Tooltip } from "@muteki/ui";
import { SourceFavicon, toSourceViews, type SourceView } from "./SourceChips";
import { SwapText, useEver } from "./turnMotion";
import { parseToolArgs, toolWebSources, type PresentableTool } from "./toolPresentation";

const VISIBLE_SOURCES = 5;
const STACK_SIZE = 3;
const STAGGER_MS = 45;
const MAX_STAGGER_MS = 320;
const HOVER_CARD_DELAY_MS = 450;
const numberFormat = new Intl.NumberFormat("zh-CN");

function isActive(tool: PresentableTool): boolean {
  return tool.status === "running" || tool.status === "pending";
}

function searchQuery(tool: PresentableTool): string {
  const args = parseToolArgs(tool.argsSummary);
  for (const key of ["query", "search_term", "q", "queries"]) {
    const value = args[key];
    if (typeof value === "string" && value.trim()) return value.trim();
    if (Array.isArray(value) && typeof value[0] === "string") return value.filter((item) => typeof item === "string").join(" · ");
  }
  return "";
}

function SourceTile({ source, size = 22 }: { source: SourceView; size?: number }) {
  return (
    <span
      aria-hidden
      className="cx-src-tile grid shrink-0 place-items-center rounded-md bg-cx-elevated ring-1 ring-cx-border-subtle"
      style={{ width: size, height: size }}
    >
      <SourceFavicon source={source} size={size - 6} className="rounded-[4px]" />
    </span>
  );
}

function SourcePreview({ source }: { source: SourceView }) {
  return (
    <span className="flex min-w-0 flex-col">
      <span className="flex items-center gap-2 text-cx-xs text-cx-fg-3">
        <SourceTile source={source} size={18} />
        <span className="truncate">{source.host}</span>
      </span>
      {source.title ? <span className="mt-1.5 line-clamp-2 break-words text-cx-sm font-medium leading-snug text-cx-fg">{source.title}</span> : null}
      <span className="mt-0.5 truncate font-cx-mono text-cx-2xs text-cx-fg-4">{source.label}</span>
    </span>
  );
}

function SourceCard({ source, style, animate }: { source: SourceView; style?: CSSProperties; animate: boolean }) {
  const name = source.title ? `${source.host} – ${source.title}` : source.host;
  return (
    <Tooltip
      delay={HOVER_CARD_DELAY_MS}
      placement="bottom-start"
      content={<SourcePreview source={source} />}
      className="block w-max max-w-[min(340px,calc(100vw-24px))]! rounded-xl! bg-cx-elevated! px-3! pb-2! pt-2.5! text-cx-fg! shadow-cx-pop ring-cx-border-subtle!"
    >
      <a
        href={source.url}
        target="_blank"
        rel="noreferrer"
        aria-label={name}
        className={cn(
          "cx-press cx-src-chip inline-flex h-8 min-w-0 max-w-[min(300px,100%)] items-center gap-2 rounded-[10px] bg-cx-hover pl-[5px] pr-3 text-cx-sm text-cx-fg-2 outline-none transition-colors hover:bg-cx-active hover:text-cx-fg focus-visible:ring-2 focus-visible:ring-cx-focus",
          animate && "cx-source-chip",
        )}
        style={style}
        data-testid="cx-search-source"
      >
        <SourceTile source={source} />
        <span className="min-w-0 truncate">
          <span>{source.host}</span>
          {source.title ? <span className="text-cx-fg-3"> – {source.title}</span> : null}
        </span>
      </a>
    </Tooltip>
  );
}

export const WebSearchBlock = memo(function WebSearchBlock({
  tool,
  fresh = false,
  onSelect,
}: {
  tool: PresentableTool;
  fresh?: boolean;
  onSelect?: (tool: PresentableTool) => void;
}) {
  const [showAll, setShowAll] = useState(false);
  const active = isActive(tool);
  const failed = tool.status === "failed";
  const sawActive = useEver(active);
  const animate = fresh || sawActive;
  const query = searchQuery(tool);
  const sources = useMemo(() => (active || failed ? [] : toSourceViews(toolWebSources(tool))), [tool, active, failed]);
  const shown = showAll ? sources : sources.slice(0, VISIBLE_SOURCES);
  const rest = sources.slice(shown.length);
  const delay = (index: number): CSSProperties | undefined => (
    animate ? { animationDelay: `${Math.min(index * STAGGER_MS, MAX_STAGGER_MS)}ms` } : undefined
  );
  const verb = active ? "正在搜索" : failed ? "搜索失败" : "已搜索";
  const quoted = query ? `“${query}”` : "网页";
  return (
    <div className={cn("min-w-0 pb-1 pt-0.5", fresh && "cx-enter")} data-fresh={fresh || undefined} data-testid="cx-web-search" data-status={tool.status}>
      <button
        type="button"
        onClick={onSelect ? () => onSelect(tool) : undefined}
        disabled={!onSelect}
        title={query || undefined}
        className="cx-row-hit flex h-8 min-w-0 max-w-full items-center gap-1.5 rounded-md text-left text-cx-sm text-cx-fg-3 outline-none transition-colors hover:text-cx-fg-2 focus-visible:ring-2 focus-visible:ring-cx-focus disabled:cursor-default"
      >
        <SwapText value={verb} className="shrink-0">
          {active ? <ShimmerText className="inline">{verb}</ShimmerText> : verb}
        </SwapText>
        <Icon name="globe" size={14} className="shrink-0 text-cx-fg-4" />
        <span className="min-w-0 truncate text-cx-fg-2">
          {active ? <ShimmerText className="inline">{quoted}</ShimmerText> : quoted}
        </span>
        {failed ? (
          <span className={cn("inline-flex h-5 shrink-0 items-center rounded-full bg-cx-danger/10 px-1.5 text-cx-xs leading-5 text-cx-danger", sawActive && "cx-pop")}>失败</span>
        ) : active ? null : (
          <span className="cx-tabular shrink-0 whitespace-nowrap text-cx-xs text-cx-fg-4">
            · {sources.length ? `${numberFormat.format(sources.length)} 个来源` : "未找到来源"}
          </span>
        )}
      </button>
      {failed && tool.error ? (
        <p className={cn("mb-1 line-clamp-2 break-words font-cx-mono text-cx-xs leading-5 text-cx-danger", sawActive && "cx-enter")}>{String(tool.error)}</p>
      ) : null}
      {sources.length ? (
        <div className="ml-[7px] mt-0.5 flex min-w-0 flex-wrap items-center gap-2 border-l border-cx-border pb-1.5 pl-3.5 pt-1" data-testid="cx-search-sources">
          {shown.map((source, index) => (
            <SourceCard key={source.url} source={source} animate={animate || index >= VISIBLE_SOURCES} style={delay(index >= VISIBLE_SOURCES ? index - VISIBLE_SOURCES : index)} />
          ))}
          {rest.length ? (
            <button
              type="button"
              onClick={() => setShowAll(true)}
              aria-expanded={false}
              className={cn(
                "cx-press cx-src-more inline-flex h-8 shrink-0 items-center gap-2 rounded-[10px] bg-cx-hover pl-1.5 pr-3 text-cx-sm text-cx-fg-3 outline-none transition-colors hover:bg-cx-active hover:text-cx-fg focus-visible:ring-2 focus-visible:ring-cx-focus",
                animate && "cx-source-chip",
              )}
              style={delay(shown.length)}
            >
              <span aria-hidden className="flex -space-x-1.5">
                {rest.slice(0, STACK_SIZE).map((source) => (
                  <span key={source.url} className="rounded-md ring-[1.5px] ring-cx-hover">
                    <SourceTile source={source} size={18} />
                  </span>
                ))}
              </span>
              <span className="cx-tabular whitespace-nowrap">+{numberFormat.format(rest.length)} 个来源</span>
            </button>
          ) : showAll && sources.length > VISIBLE_SOURCES ? (
            <button
              type="button"
              onClick={() => setShowAll(false)}
              aria-expanded
              className="cx-press cx-src-more inline-flex h-8 shrink-0 items-center rounded-md px-1.5 text-cx-sm text-cx-fg-4 outline-none transition-colors hover:text-cx-fg-2 focus-visible:ring-2 focus-visible:ring-cx-focus"
            >
              收起
            </button>
          ) : null}
        </div>
      ) : null}
    </div>
  );
});
