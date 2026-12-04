"use client";

import React, { useEffect, useState } from "react";
import { cn } from "@/lib/cn";
import { Icon } from "@muteki/ui";
import type { ContextWindowState } from "@/lib/useConversation";
import { compactNumber, relativeTime } from "../chat/composer/format";

export type ContextZone = ContextWindowState["zones"][number];
export type CompactionRecord = ContextWindowState["compacted"][number];

interface ZoneMeta { name: string; color: string }

const hue = (h: number) => `oklch(0.66 0.13 ${h})`;
const ZONE_META: Record<string, ZoneMeta> = {
  "chat messages": { name: "对话消息", color: hue(262) },
  tools: { name: "工具定义", color: hue(160) },
  "system prompt": { name: "系统提示", color: hue(75) },
  "mcp tools": { name: "MCP 工具", color: hue(310) },
  skills: { name: "技能", color: hue(205) },
  subagents: { name: "子 Agent", color: hue(25) },
  rules: { name: "规则", color: hue(120) },
  unspecified: { name: "未归类", color: "var(--cx-fg-4)" },
};
const FALLBACK_HUES = [340, 50, 185, 235, 95];

export function zoneMeta(label: string): ZoneMeta {
  const known = ZONE_META[label.trim().toLowerCase()];
  if (known) return known;
  let h = 0;
  for (const ch of label) h = (h * 31 + ch.charCodeAt(0)) >>> 0;
  return { name: label, color: hue(FALLBACK_HUES[h % FALLBACK_HUES.length]) };
}

export function cleanSummary(raw: string): string {
  return raw.replace(/<\/?summary>/gi, "").trim();
}

const MIN_SEGMENT_PX = 3;

export function ZoneBar({
  zones,
  total,
  limit,
  barClass,
  running,
  active,
  onActive,
  label,
}: {
  zones: ContextZone[];
  total: number | null;
  limit: number | null;
  barClass: string;
  running: boolean;
  active: string | null;
  onActive: (label: string | null) => void;
  label: string;
}) {
  const known = limit != null && limit > 0;
  const zoneSum = zones.reduce((sum, z) => sum + z.tokens, 0);
  const segments = zones.filter((z) => z.tokens > 0);
  const hasZones = known && segments.length > 0 && zoneSum > 0;
  const rest = hasZones && total != null && total > zoneSum ? total - zoneSum : 0;

  return (
    <div
      role="img"
      aria-label={label}
      className={cn(
        "flex h-2 w-full gap-px overflow-hidden rounded-full bg-cx-hover",
        running && "motion-safe:animate-pulse",
      )}
      onPointerLeave={() => onActive(null)}
    >
      {hasZones ? (
        <>
          {segments.map((zone) => (
            <span
              key={zone.label}
              data-zone={zone.label}
              onPointerEnter={() => onActive(zone.label)}
              className="h-full first:rounded-l-full last:rounded-r-full transition-[width,opacity] duration-[240ms] ease-cx-out motion-reduce:transition-none"
              style={{
                width: `${Math.min(100, (zone.tokens / limit!) * 100)}%`,
                minWidth: MIN_SEGMENT_PX,
                background: zoneMeta(zone.label).color,
                opacity: active && active !== zone.label ? 0.35 : 1,
              }}
            />
          ))}
          {rest > 0 ? (
            <span
              className="h-full rounded-r-full bg-cx-border-strong transition-[width] duration-[240ms] ease-cx-out"
              style={{ width: `${Math.min(100, (rest / limit!) * 100)}%`, opacity: active ? 0.35 : 1 }}
            />
          ) : null}
        </>
      ) : known && total != null ? (
        <span
          className={cn("h-full rounded-full transition-[width] duration-[240ms] ease-cx-out", barClass)}
          style={{ width: `${Math.min(100, (total / limit!) * 100)}%` }}
        />
      ) : null}
    </div>
  );
}

export function ZoneLegend({
  zones,
  active,
  onActive,
}: {
  zones: ContextZone[];
  active: string | null;
  onActive: (label: string | null) => void;
}) {
  const sum = zones.reduce((s, z) => s + z.tokens, 0);
  const rows = zones.filter((z) => z.tokens > 0);
  return (
    <ul className="flex flex-col" onPointerLeave={() => onActive(null)}>
      {rows.map((zone) => {
        const meta = zoneMeta(zone.label);
        const share = sum > 0 ? (zone.tokens / sum) * 100 : 0;
        return (
          <li
            key={zone.label}
            title={zone.label}
            onPointerEnter={() => onActive(zone.label)}
            className={cn(
              "-mx-1.5 flex items-center gap-2 rounded-md px-1.5 py-[3px] text-cx-xs transition-colors duration-150",
              active === zone.label && "bg-cx-hover",
              active && active !== zone.label && "opacity-60",
            )}
          >
            <span aria-hidden="true" className="size-2 shrink-0 rounded-[3px]" style={{ background: meta.color }} />
            <span className="min-w-0 flex-1 truncate text-cx-fg-2">{meta.name}</span>
            <span className="cx-tabular w-9 shrink-0 text-right text-cx-fg-4">
              {share >= 10 ? Math.round(share) : share >= 0.1 ? share.toFixed(1) : "<0.1"}%
            </span>
            <span className="cx-tabular w-11 shrink-0 text-right font-cx-mono text-cx-fg-2">{compactNumber(zone.tokens)}</span>
          </li>
        );
      })}
    </ul>
  );
}

function FoldBars({ before, after, limit }: { before: number; after: number; limit: number | null }) {
  const [folded, setFolded] = useState(false);
  useEffect(() => {
    const id = requestAnimationFrame(() => setFolded(true));
    return () => cancelAnimationFrame(id);
  }, []);
  const scale = limit && limit > 0 ? Math.min(1, before / limit) : 1;
  const ratio = before > 0 ? Math.min(1, after / before) : 0;
  return (
    <div className="flex flex-col gap-[3px]" aria-hidden="true">
      <div className="h-1 rounded-full bg-cx-border-strong" style={{ width: `${scale * 100}%` }} />
      <div style={{ width: `${scale * 100}%` }}>
        <div
          className="h-1 origin-left rounded-full bg-cx-accent transition-transform duration-500 ease-cx-out motion-reduce:transition-none"
          style={{ transform: `scaleX(${folded ? ratio : 1})` }}
        />
      </div>
    </div>
  );
}

export function CompactionEntry({ rec, limit, fresh }: { rec: CompactionRecord; limit: number | null; fresh: boolean }) {
  const [open, setOpen] = useState(false);
  const summary = rec.summary ? cleanSummary(rec.summary) : "";
  const failed = rec.status === "failed";
  const statusText = failed ? "失败"
    : rec.status === "interrupted" ? "已中断"
      : rec.confirmed === false ? "结果未确认（引擎未上报压缩结果）" : "完成";
  const hasNumbers = rec.tokens_before != null && rec.tokens_after != null && rec.tokens_before > 0;
  const saved = hasNumbers ? Math.max(0, Math.round((1 - rec.tokens_after! / rec.tokens_before!) * 100)) : null;

  return (
    <div className="flex flex-col gap-1.5 rounded-lg bg-cx-bg-subtle px-2.5 py-2 text-cx-xs shadow-[0_0_0_1px_var(--cx-border-subtle)]">
      <div className="flex items-center gap-1.5 text-cx-fg-3">
        <span>{rec.trigger === "auto" ? "自动压缩" : "手动压缩"}</span>
        <span className={failed ? "text-cx-danger" : "text-cx-fg-4"}>{statusText}</span>
        {rec.occurred_at ? <span className="ml-auto text-cx-fg-4">{relativeTime(rec.occurred_at)}</span> : null}
      </div>

      {hasNumbers ? (
        <>
          <FoldBars before={rec.tokens_before!} after={rec.tokens_after!} limit={limit} key={fresh ? "fresh" : "settled"} />
          <div className="cx-tabular flex items-baseline gap-1.5 font-cx-mono text-cx-fg-3">
            <span>{compactNumber(rec.tokens_before!)}</span>
            <span aria-hidden="true" className="text-cx-fg-4">→</span>
            <span className="text-cx-fg">{compactNumber(rec.tokens_after!)}</span>
            {saved ? <span className="ml-auto font-sans text-cx-success">释放 {saved}%</span> : null}
          </div>
        </>
      ) : rec.tokens_before != null ? (
        <div className="cx-tabular font-cx-mono text-cx-fg-3">{compactNumber(rec.tokens_before)} → ?</div>
      ) : null}

      {summary ? (
        <>
          <p
            className={cn(
              "whitespace-pre-wrap break-words leading-snug text-cx-fg-2",
              open ? "max-h-48 overflow-y-auto pr-1" : "line-clamp-2",
            )}
          >
            {summary}
          </p>
          <button
            type="button"
            aria-expanded={open}
            onClick={() => setOpen((v) => !v)}
            className="cx-press -mx-1 self-start rounded px-1 text-cx-fg-4 outline-none hover:text-cx-fg-2 focus-visible:outline-2 focus-visible:outline-[var(--cx-focus)]"
          >
            {open ? "收起摘要" : "展开完整摘要"}
          </button>
        </>
      ) : null}
      {rec.message ? <p className="leading-snug text-cx-fg-3">{rec.message}</p> : null}
    </div>
  );
}

function lastNumbers(records: CompactionRecord[]) {
  const latest = records.at(-1);
  return latest && latest.tokens_before != null && latest.tokens_after != null ? latest : null;
}

export function CompactionHistoryLink({ records, onOpen }: { records: CompactionRecord[]; onOpen: () => void }) {
  const latest = lastNumbers(records);
  return (
    <button
      type="button"
      onClick={onOpen}
      className="cx-press flex w-full items-center gap-2 rounded-lg bg-cx-bg-subtle px-2.5 py-2 text-left text-cx-xs shadow-[0_0_0_1px_var(--cx-border-subtle)] outline-none transition-colors hover:bg-cx-hover focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--cx-focus)]"
    >
      <span className="font-medium text-cx-fg-2">压缩历史</span>
      <span className="text-cx-fg-4">{records.length} 次</span>
      {latest ? (
        <span className="cx-tabular ml-auto font-cx-mono text-cx-fg-3">
          {compactNumber(latest.tokens_before!)} → {compactNumber(latest.tokens_after!)}
        </span>
      ) : <span className="ml-auto" />}
      <Icon name="chevronRight" size={12} />
    </button>
  );
}

export function CompactionHistoryPage({
  records,
  limit,
  freshLatest,
  onBack,
}: {
  records: CompactionRecord[];
  limit: number | null;
  freshLatest: boolean;
  onBack: () => void;
}) {
  const reclaimed = records.reduce(
    (sum, r) => (r.status === "failed" || r.tokens_before == null || r.tokens_after == null ? sum : sum + Math.max(0, r.tokens_before - r.tokens_after)),
    0,
  );
  return (
    <div className="flex h-full min-h-0 flex-col gap-2.5">
      <div className="flex items-center gap-1.5">
        <button
          type="button"
          onClick={onBack}
          aria-label="返回上下文窗口"
          className="cx-press -ml-1 inline-flex h-6 items-center gap-0.5 rounded-md pl-0.5 pr-1.5 text-cx-xs text-cx-fg-3 outline-none hover:bg-cx-hover hover:text-cx-fg focus-visible:outline-2 focus-visible:outline-[var(--cx-focus)]"
        >
          <Icon name="arrowLeft" size={12} />
          返回
        </button>
        <h3 className="text-cx-sm font-semibold text-cx-fg">压缩历史</h3>
        <span className="ml-auto text-cx-xs text-cx-fg-4">
          {records.length} 次{reclaimed > 0 ? ` · 累计释放 ${compactNumber(reclaimed)}` : ""}
        </span>
      </div>
      <div className="-mx-px flex min-h-0 flex-1 flex-col gap-1.5 overflow-y-auto px-px py-px">
        {records.slice().reverse().map((rec, i) => (
          <CompactionEntry key={records.length - i} rec={rec} limit={limit} fresh={i === 0 && freshLatest} />
        ))}
      </div>
    </div>
  );
}
