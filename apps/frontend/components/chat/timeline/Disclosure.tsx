"use client";

import type { ReactNode } from "react";
import { cn } from "@/lib/cn";
import { Icon } from "@muteki/ui";

export function DisclosureChevron({ open, className }: { open: boolean; className?: string }) {
  return (
    <span aria-hidden className={cn("cx-chevron inline-flex shrink-0", className)} data-open={open || undefined}>
      <Icon name="chevronRight" size={12} />
    </span>
  );
}

export function DisclosureRow({
  open,
  onToggle,
  children,
  leading = false,
  disabled = false,
  className,
  testId,
}: {
  open: boolean;
  onToggle: () => void;
  children: ReactNode;
  leading?: boolean;
  disabled?: boolean;
  className?: string;
  testId?: string;
}) {
  return (
    <button
      type="button"
      onClick={onToggle}
      disabled={disabled}
      aria-expanded={disabled ? undefined : open}
      data-testid={testId}
      className={cn(
        "flex h-7 min-w-0 max-w-full items-center gap-1.5 rounded-md text-left text-cx-sm text-cx-fg-3 outline-none transition-colors hover:text-cx-fg-2 focus-visible:ring-2 focus-visible:ring-cx-focus disabled:cursor-default",
        className,
      )}
    >
      {leading ? <DisclosureChevron open={open} /> : null}
      {children}
      {!leading ? <DisclosureChevron open={open} /> : null}
    </button>
  );
}
