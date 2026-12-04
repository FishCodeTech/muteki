import type { ConversationToolRecord, ConversationTurnSegment } from "./conversationEventViews";

export type ReasoningSegment = Extract<ConversationTurnSegment, { kind: "thinking" }>;
export type WorkPart = { kind: "thinking"; segment: ReasoningSegment } | { kind: "tools"; tools: ConversationToolRecord[] };
export type WorkUnit = { kind: "work"; key: string; parts: WorkPart[] };

type ThinkingUnit = { kind: "thinking"; key: string; segments: ReasoningSegment[] };
type ToolsUnit = { kind: "tools"; key: string; tools: ConversationToolRecord[] };
type Keyed = { kind: string; key: string };

export function appendWorkParts(target: WorkUnit, parts: readonly WorkPart[]): void {
  for (const part of parts) {
    const last = target.parts.at(-1);
    if (part.kind === "tools" && last?.kind === "tools") last.tools.push(...part.tools);
    else target.parts.push(part.kind === "tools" ? { kind: "tools", tools: [...part.tools] } : part);
  }
}

export function groupWork<U extends Keyed>(units: readonly U[]): Array<Exclude<U, { kind: "thinking" | "tools" }> | WorkUnit> {
  const grouped: Array<Exclude<U, { kind: "thinking" | "tools" }> | WorkUnit> = [];
  let current: WorkUnit | null = null;
  for (const unit of units) {
    if (unit.kind !== "thinking" && unit.kind !== "tools") {
      current = null;
      grouped.push(unit as Exclude<U, { kind: "thinking" | "tools" }>);
      continue;
    }
    if (!current) {
      current = { kind: "work", key: `work-${unit.key}`, parts: [] };
      grouped.push(current);
    }
    appendWorkParts(current, unit.kind === "thinking"
      ? (unit as unknown as ThinkingUnit).segments.map((segment): WorkPart => ({ kind: "thinking", segment }))
      : [{ kind: "tools", tools: (unit as unknown as ToolsUnit).tools }]);
  }
  return grouped;
}

export function liveThoughtLine(markdown: string): string {
  const heading = /^\s*\*\*([^*\r\n]+)\*\*[ \t]*\r?(?:\n|$)/.exec(markdown)?.[1];
  const text = (heading ?? markdown)
    .replace(/!?\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/^[ \t]*(?:#{1,6}|[-*+]|\d+\.)[ \t]+/gm, "")
    .replace(/`+|\*\*|~~/g, "")
    .replace(/\s+/g, " ")
    .trim();
  if (heading !== undefined) return text;
  const end = /[.?!]["'”’)]?(?=\s)|[。！？]["'”’）」』]?/.exec(text);
  return end ? text.slice(0, end.index + end[0].length) : text;
}
