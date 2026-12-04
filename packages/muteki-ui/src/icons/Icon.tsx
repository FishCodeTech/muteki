"use client";

import { useRef, type CSSProperties, type ReactElement } from "react";
import type { IconName } from "./iconNames";
import { GLYPHS, ICON_STROKE_WIDTH, type Glyph, type GlyphNode } from "./glyphs.generated";

export type { IconName };
export type IconSize = 12 | 14 | 16 | 20 | 24;

const SIZES: readonly IconSize[] = [12, 14, 16, 20, 24];

export function snapIconSize(px: number): IconSize {
  let best: IconSize = SIZES[0];
  for (const s of SIZES) {
    if (Math.abs(s - px) < Math.abs(best - px) || (Math.abs(s - px) === Math.abs(best - px) && s < best)) best = s;
  }
  return best;
}

type MotionKind =
  | "rotate" | "spin" | "spin-ccw" | "swing" | "turn"
  | "nudge-right" | "nudge-left" | "nudge-up" | "nudge-down" | "nudge-ne"
  | "pin-press" | "pop" | "shrink" | "wiggle" | "twinkle" | "beat"
  | "part-compass" | "part-sparkles" | "part-moon" | "part-trash"
  | "part-lock" | "part-bot" | "part-terminal" | "part-shield";

const MOTIONS: Partial<Record<IconName, MotionKind>> = {
  gear: "rotate", settings2: "rotate", sun: "rotate",
  refresh: "spin", rotateCw: "spin", retry: "spin-ccw",
  bell: "swing",
  wrench: "turn",
  arrowRight: "nudge-right", chevronRight: "nudge-right", redo: "nudge-right",
  arrowLeft: "nudge-left", chevronLeft: "nudge-left", undo: "nudge-left", cornerDownLeft: "nudge-left",
  arrowUp: "nudge-up", sendUp: "nudge-up", upload: "nudge-up",
  arrowDown: "nudge-down", download: "nudge-down", arrowDownToLine: "nudge-down", fileDown: "nudge-down",
  send: "nudge-ne", arrowUpRight: "nudge-ne", externalLink: "nudge-ne",
  pin: "pin-press",
  plus: "pop", zap: "pop", newChat: "pop", filePlus: "pop", folderPlus: "pop", bookmark: "pop",
  copy: "pop", search: "pop", zoomIn: "pop", brain: "pop",
  zoomOut: "shrink",
  user: "wiggle",
  star: "twinkle", flag: "twinkle", mousePointer: "twinkle",
  shieldAlert: "beat",
  compass: "part-compass",
  sparkles: "part-sparkles",
  moon: "part-moon",
  trash: "part-trash",
  lock: "part-lock",
  bot: "part-bot",
  terminal: "part-terminal",
  shield: "part-shield",
};

function renderNode([tag, attrs, dot]: GlyphNode, i: number, solid: boolean): ReactElement {
  const props: Record<string, string | number> = { ...attrs };
  if (!solid) props.pathLength = 1;
  if (dot) props["data-dot"] = "true";
  return tag === "path" ? <path key={i} {...props} />
    : tag === "circle" ? <circle key={i} {...props} />
    : tag === "rect" ? <rect key={i} {...props} />
    : tag === "line" ? <line key={i} {...props} />
    : tag === "polyline" ? <polyline key={i} {...props} />
    : tag === "polygon" ? <polygon key={i} {...props} />
    : <ellipse key={i} {...props} />;
}

function pickGlyph(name: IconName, size: IconSize, filled: boolean): Glyph {
  const set = GLYPHS[name];
  if (filled && set.filled) return set.filled;
  if (size <= 16 && set.small) return set.small;
  return set.base;
}

export function Icon({
  name,
  size = 16,
  className,
  style,
  title,
  filled: filledProp,
}: {
  name: IconName;
  size?: IconSize;
  className?: string;
  style?: CSSProperties;
  title?: string;
  filled?: boolean;
}) {
  const firstName = useRef(name);
  const hasChanged = name !== firstName.current;
  const filled = name === "dot" || Boolean(filledProp);
  const glyph = pickGlyph(name, size, filled);
  const solid = Boolean(glyph.solid);
  const motion = MOTIONS[name];
  const mergedClassName = className ? `muteki-icon ${className}` : "muteki-icon";
  return (
    <svg
      viewBox="0 0 24 24"
      width={size}
      height={size}
      fill="none"
      stroke="currentColor"
      strokeWidth={ICON_STROKE_WIDTH}
      strokeLinecap="round"
      strokeLinejoin="round"
      className={mergedClassName}
      aria-hidden={title ? undefined : true}
      aria-label={title}
      role={title ? "img" : undefined}
      data-filled={filled ? "true" : undefined}
      data-glyph={name}
      data-motion={motion}
      style={{ flex: "none", display: "inline-flex", verticalAlign: "text-bottom", ...style }}
    >
      <g key={name} className={hasChanged ? "muteki-icon-swap" : undefined}>
        <g className={hasChanged ? "muteki-icon-draw" : undefined} fill={solid ? "currentColor" : undefined}>
          {glyph.nodes.map((n, i) => renderNode(n, i, solid))}
        </g>
      </g>
    </svg>
  );
}
