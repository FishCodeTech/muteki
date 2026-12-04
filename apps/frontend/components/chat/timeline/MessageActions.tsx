"use client";

import { useEffect, useRef, useState, type ReactNode } from "react";
import { cn } from "@/lib/cn";
import type { IconName } from "@muteki/ui";
import { IconButton, useCopy } from "@muteki/ui";

export function messageDeepLink(messageId: string): string {
  const url = new URL(window.location.href);
  url.searchParams.set("message", messageId);
  url.hash = "";
  return url.toString();
}

let timeFormat: Intl.DateTimeFormat | null = null;
let dayFormat: Intl.DateTimeFormat | null = null;

export function formatMessageTime(value?: string): string {
  if (!value) return "";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return "";
  const now = new Date();
  const sameDay = date.toDateString() === now.toDateString();
  timeFormat ??= new Intl.DateTimeFormat([], { hour: "2-digit", minute: "2-digit" });
  const time = timeFormat.format(date);
  if (sameDay) return time;
  dayFormat ??= new Intl.DateTimeFormat([], { month: "numeric", day: "numeric" });
  return `${dayFormat.format(date)} ${time}`;
}

export function formatMessageFullTime(value?: string): string {
  if (!value) return "";
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return "";
  const pad = (part: number) => String(part).padStart(2, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

export function MessageTime({ value }: { value?: string }) {
  const label = formatMessageTime(value);
  if (!label || !value) return null;
  return <time dateTime={new Date(value).toISOString()} title={formatMessageFullTime(value)}>{label}</time>;
}

export function MessageVersionSwitcher({
  index,
  count,
  onSelect,
  disabled = false,
}: {
  index: number;
  count: number;
  onSelect: (index: number) => void;
  disabled?: boolean;
}) {
  return (
    <span className="mx-0.5 inline-flex items-center gap-0.5" data-testid="message-version-switcher">
      <MessageActionButton
        icon="chevronLeft"
        label="上一个版本"
        onClick={() => onSelect(index - 1)}
        disabled={disabled || index <= 0}
        testId="message-version-prev"
        className="size-6"
      />
      <span className="cx-tabular select-none px-0.5 text-cx-xs text-cx-fg-3" data-testid="message-version-label" aria-live="polite">
        {index + 1} / {count}
      </span>
      <MessageActionButton
        icon="chevronRight"
        label="下一个版本"
        onClick={() => onSelect(index + 1)}
        disabled={disabled || index >= count - 1}
        testId="message-version-next"
        className="size-6"
      />
    </span>
  );
}

export function MessageActionButton({
  icon,
  label,
  onClick,
  disabled = false,
  disabledReason,
  testId,
  className,
}: {
  icon: IconName;
  label: string;
  onClick: () => void;
  disabled?: boolean;
  disabledReason?: string;
  testId?: string;
  className?: string;
}) {
  return (
    <IconButton
      size="sm"
      icon={icon}
      label={label}
      tooltip={disabled && disabledReason ? disabledReason : label}
      aria-disabled={disabled || undefined}
      data-testid={testId}
      onClick={() => {
        if (!disabled) onClick();
      }}
      className={cn(
        "size-7 rounded-lg",
        disabled && "cursor-not-allowed opacity-40 hover:bg-transparent hover:text-cx-fg-3",
        className,
      )}
    />
  );
}

export function CopyMessageButton({
  text,
  label = "复制",
  disabled,
  onCopy,
  testId,
}: {
  text: string;
  label?: string;
  disabled?: boolean;
  onCopy?: () => void;
  testId?: string;
}) {
  const { copied: copiedByClipboard, copy } = useCopy();
  const [handled, setHandled] = useState(false);
  const timer = useRef<ReturnType<typeof setTimeout> | null>(null);
  useEffect(() => () => { if (timer.current) clearTimeout(timer.current); }, []);
  const copied = copiedByClipboard || handled;
  return (
    <IconButton
      size="sm"
      icon={copied ? "check" : "copy"}
      label={copied ? "已复制" : label}
      aria-disabled={disabled || undefined}
      data-testid={testId}
      onClick={() => {
        if (disabled) return;
        if (onCopy) {
          onCopy();
          setHandled(true);
          if (timer.current) clearTimeout(timer.current);
          timer.current = setTimeout(() => setHandled(false), 1600);
          return;
        }
        if (text) void copy(text);
      }}
      className={cn("size-7 rounded-lg", copied && "text-cx-success hover:text-cx-success")}
    />
  );
}

export function MessageActionBar({
  align = "start",
  pinned = false,
  meta,
  children,
  className,
}: {
  align?: "start" | "end";
  pinned?: boolean;
  meta?: ReactNode;
  children: ReactNode;
  className?: string;
}) {
  return (
    <div
      className={cn(
        "cx-msg-actions flex h-8 items-center gap-0.5 text-cx-fg-3 transition-opacity duration-150 ease-cx-out",
        align === "end" ? "flex-row-reverse self-end" : "self-start",
        pinned
          ? "opacity-100"
          : "opacity-0 group-hover/msg:opacity-100 group-focus-within/msg:opacity-100 has-[[aria-expanded=true]]:opacity-100 [@media(hover:none)]:opacity-100",
        className,
      )}
      data-pinned={pinned || undefined}
    >
      <div className={cn("flex items-center gap-0.5", align === "end" && "flex-row-reverse")}>{children}</div>
      {meta ? (
        <span className={cn("cx-tabular select-none px-1.5 text-cx-xs text-cx-fg-4", align === "end" ? "mr-0.5" : "ml-0.5")}>
          {meta}
        </span>
      ) : null}
    </div>
  );
}
