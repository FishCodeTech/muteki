"use client";

import { useId } from "react";
import { Icon, type IconSize } from "@muteki/ui";
import { cn } from "@/lib/cn";
import type { ConversationServiceTier } from "@/lib/useConversation";

export type ComposerSpeedLevel = "standard" | "fast" | "ultrafast";

export function serviceTierSpeedLevel(tier: ConversationServiceTier): ComposerSpeedLevel {
  return [tier.name, tier.id].some((value) => value.trim().toLowerCase() === "ultrafast") ? "ultrafast" : "fast";
}

export function ComposerSpeedIcon({ tier, level, size = 16, className }: {
  tier?: ConversationServiceTier;
  level?: ComposerSpeedLevel;
  size?: IconSize;
  className?: string;
}) {
  const separationMaskId = useId().replace(/[^a-zA-Z0-9_-]/g, "_");
  const resolved = level ?? (tier ? serviceTierSpeedLevel(tier) : "standard");
  const ultrafast = resolved === "ultrafast";
  const filled = resolved !== "standard";
  return (
    <span aria-hidden className={cn("inline-flex shrink-0 items-center justify-center", className)} style={{ width: size, height: size }}>
      {!ultrafast ? <Icon name="zap" size={size} filled={filled} /> : (
        <svg width={size} height={size} viewBox="0 0 28 26" focusable="false">
          <defs>
            <mask id={separationMaskId} x="0" y="0" width="28" height="26" maskUnits="userSpaceOnUse">
              <rect width="28" height="26" fill="white" />
              <Icon name="zap" size={24} filled style={{ color: "black", strokeWidth: 5 }} />
            </mask>
          </defs>
          <g mask={`url(#${separationMaskId})`}>
            <g transform="translate(4 1)">
              <Icon name="zap" size={24} filled={filled} />
            </g>
          </g>
          <Icon name="zap" size={24} filled={filled} />
        </svg>
      )}
    </span>
  );
}
