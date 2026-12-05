"use client";

/* ─────────────────────────────────────────────────────────
 * STREAMING TEXT — Markdown stream with citations & message actions.
 *
 * Originally adapted from https://github.com/TurboKach/ai-native-react-components
 * (MIT, pinned 05dab2d2b5f1f3e40029776e339a486d70491079).
 * ───────────────────────────────────────────────────────── */

import React, { useCallback, useState } from "react";
import { cn } from "@/lib/cn";
import { Icon } from "@muteki/ui";
import { Collapse, IconButton, Menu, MenuItem, MenuSeparator, toast, useCopy, useContextMenu } from "@muteki/ui";
import { ChatMarkdown, type VisualizationSources } from "@/components/chat/markdown/ChatMarkdown";
import {
  CopyMessageButton,
  MessageActionBar,
  MessageActionButton,
  MessageVersionSwitcher,
  messageDeepLink,
} from "@/components/chat/timeline/MessageActions";
import type { ResourceLinkTarget } from "@/lib/resourcePreview";
import { useEver, useRestoredLength, useSmoothText } from "@/components/chat/timeline/turnMotion";

export interface Citation {
  id?: string;
  name: string;
  source?: string;
  url?: string;
  kind?: string;
  onClick?: () => void;
}

export type MessageViewMode = "rendered" | "source";

export interface MessageVersionControl {
  index: number;
  count: number;
  onSelect: (index: number) => void;
  disabled?: boolean;
}

export interface StreamingTextProps {
  text: string;
  isStreaming?: boolean;
  restoreKey?: object | true;
  citations?: Citation[];
  onCopy?: () => void;
  onRetry?: () => void;
  onFork?: () => void;
  onRewind?: () => void;
  versions?: MessageVersionControl;
  showActions?: boolean;
  actionsDisabled?: boolean;
  className?: string;
  onResourceLink?: (target: ResourceLinkTarget) => void;
  threadId?: string;
  messageId?: string;
  visualizationMessageId?: string;
  visualizationSources?: VisualizationSources;
  meta?: React.ReactNode;
  pinActions?: boolean;
}

export interface StreamingTextActionsProps {
  text?: string;
  onCopy?: () => void;
  onRetry?: () => void;
  onFork?: () => void;
  onRewind?: () => void;
  versions?: MessageVersionControl;
  disabled?: boolean;
  showCopy?: boolean;
  viewMode?: MessageViewMode;
  onToggleViewMode?: () => void;
  showViewModeToggle?: boolean;
  className?: string;
  messageId?: string;
  meta?: React.ReactNode;
  pinned?: boolean;
}

function StreamingTextMenuItems({
  text = "", onCopy, onRetry, onFork, onRewind,
  disabled = false, viewMode = "rendered", onToggleViewMode, showViewModeToggle, messageId,
  complete = false,
}: StreamingTextActionsProps & { complete?: boolean }) {
  const { copy } = useCopy();
  return <>
    {complete ? <MenuItem icon="copy" onSelect={() => { if (onCopy) onCopy(); else void copy(text); }}>复制回复</MenuItem> : null}
    {messageId ? <MenuItem icon="link" onSelect={() => {
      void copy(messageDeepLink(messageId)).then((ok) => { if (ok) toast({ title: "已复制消息链接", tone: "success" }); });
    }}>复制消息链接</MenuItem> : null}
    {showViewModeToggle && onToggleViewMode ? <MenuItem icon={viewMode === "rendered" ? "code" : "eye"} onSelect={onToggleViewMode}>
      {viewMode === "rendered" ? "查看 Markdown 原文" : "查看渲染结果"}
    </MenuItem> : null}
    {(complete && (onRetry || onFork)) || onRewind ? <MenuSeparator /> : null}
    {complete && onRetry ? <MenuItem icon="retry" disabled={disabled} onSelect={onRetry}>重新生成</MenuItem> : null}
    {complete && onFork ? <MenuItem icon="gitFork" disabled={disabled} onSelect={onFork}>从这里分叉</MenuItem> : null}
    {onRewind ? <MenuItem icon="undo" disabled={disabled} onSelect={onRewind}>回退到这里</MenuItem> : null}
  </>;
}

function StreamingTextActions({
  text = "",
  onCopy,
  onRetry,
  onFork,
  onRewind,
  versions,
  disabled = false,
  showCopy = true,
  viewMode = "rendered",
  onToggleViewMode,
  showViewModeToggle = false,
  className = "",
  messageId,
  meta,
  pinned = false,
}: StreamingTextActionsProps) {
  const hasMore = Boolean(onRewind || messageId || (showViewModeToggle && onToggleViewMode));
  return (
    <MessageActionBar className={className} meta={meta} pinned={pinned}>
      {showCopy ? <CopyMessageButton text={text} label="复制回复" disabled={disabled} onCopy={onCopy} testId="message-copy" /> : null}
      {onRetry ? (
        <MessageActionButton icon="retry" label="重新生成" onClick={onRetry} disabled={disabled} testId="c11-retry" />
      ) : null}
      {onFork ? (
        <MessageActionButton icon="gitFork" label="从这里分叉" onClick={onFork} disabled={disabled} testId="message-fork" />
      ) : null}
      {hasMore ? (
        <Menu
          placement="top-start"
          ariaLabel="更多消息操作"
          trigger={<IconButton icon="more" label="更多消息操作" size="sm" className="size-7 rounded-lg" />}
        >
          <StreamingTextMenuItems {...{ text, onCopy, onRetry, onFork, onRewind, disabled, viewMode, onToggleViewMode, showViewModeToggle, messageId }} />
        </Menu>
      ) : null}
      {versions && versions.count > 1 ? (
        <MessageVersionSwitcher index={versions.index} count={versions.count} onSelect={versions.onSelect} disabled={versions.disabled} />
      ) : null}
    </MessageActionBar>
  );
}

export function StreamingText({
  text,
  isStreaming = false,
  restoreKey,
  citations = [],
  onCopy,
  onRetry,
  onFork,
  onRewind,
  versions,
  showActions = true,
  actionsDisabled = false,
  className = "",
  onResourceLink,
  threadId,
  messageId,
  visualizationMessageId,
  visualizationSources,
  meta,
  pinActions = false,
}: StreamingTextProps) {
  const [sourcesOpen, setSourcesOpen] = useState(false);
  const [viewMode, setViewMode] = useState<MessageViewMode>("rendered");
  const contextMenu = useContextMenu();
  const toggleViewMode = useCallback(() => {
    setViewMode((current) => (current === "rendered" ? "source" : "rendered"));
  }, []);
  const shownText = useSmoothText(text, isStreaming, restoreKey);
  const settledChars = useRestoredLength(text, restoreKey);
  const revealing = isStreaming || shownText.length < text.length;
  const streamed = useEver(isStreaming);
  const hasText = Boolean(text.trim());
  const showMessageActions = showActions && !revealing;

  return (
    <div
      className={cn("group/msg flex w-full flex-col rounded-lg focus-visible:outline focus-visible:outline-2 focus-visible:outline-cx-accent", className)}
      tabIndex={hasText && showMessageActions ? 0 : undefined}
      aria-label="助手消息"
      aria-haspopup={hasText && showMessageActions ? "menu" : undefined}
      onContextMenu={hasText && showMessageActions ? (event) => {
        if (event.target instanceof Element && event.target.closest("a[href], img, video, audio")) return;
        contextMenu.onContextMenu(event);
      } : undefined}
      onKeyDown={hasText && showMessageActions ? contextMenu.onKeyDown : undefined}
    >
      <div aria-busy={isStreaming || undefined}>
        {viewMode === "source" && !revealing ? (
          <pre data-message-source="1" className="m-0 whitespace-pre-wrap break-words rounded-xl bg-cx-sunken px-4 py-3 font-cx-mono text-cx-sm leading-6 text-cx-fg-2">
            {text}
          </pre>
        ) : (
          <ChatMarkdown text={shownText} streaming={revealing} settledChars={settledChars} threadId={threadId} messageId={visualizationMessageId ?? messageId} visualizationSources={visualizationSources} onResourceLink={onResourceLink} />
        )}
      </div>

      {citations.length > 0 ? (
        <div className="mt-3 flex flex-col gap-1.5">
          <button
            type="button"
            aria-expanded={sourcesOpen}
            onClick={() => setSourcesOpen((current) => !current)}
            className="cx-press inline-flex h-7 w-fit items-center gap-1.5 rounded-full border border-cx-border px-2.5 text-cx-xs font-medium text-cx-fg-2 hover:bg-cx-hover hover:text-cx-fg"
          >
            <Icon name="book" size={14} />
            {citations.length} 个参考来源
            <Icon name="chevronDown" size={12} className={cn("transition-transform duration-150", sourcesOpen && "rotate-180")} />
          </button>
          <Collapse open={sourcesOpen}>
            <ul className="m-0 flex list-none flex-col rounded-xl border border-cx-border-subtle p-1">
              {citations.map((citation, index) => (
                <li key={citation.id || index} className="flex items-center gap-2 rounded-lg px-2 py-1.5 text-cx-sm hover:bg-cx-hover">
                  <span className="min-w-0 flex-1 truncate font-medium text-cx-fg">{citation.name}</span>
                  {citation.source ? <span className="font-cx-mono text-cx-xs text-cx-fg-4">{citation.source}</span> : null}
                  {citation.onClick ? (
                    <button type="button" onClick={citation.onClick} className="text-cx-xs font-medium text-cx-accent hover:underline">
                      查看
                    </button>
                  ) : null}
                </li>
              ))}
            </ul>
          </Collapse>
        </div>
      ) : null}

      {hasText && showMessageActions ? contextMenu.render(
        <StreamingTextMenuItems {...{ text, onCopy, onRetry, onFork, onRewind, messageId, viewMode }} complete disabled={actionsDisabled} onToggleViewMode={toggleViewMode} showViewModeToggle />,
        "助手消息操作",
      ) : null}
      {hasText && showMessageActions ? (
        <StreamingTextActions
          text={text}
          onCopy={onCopy}
          onRetry={onRetry}
          onFork={onFork}
          onRewind={onRewind}
          versions={versions}
          disabled={actionsDisabled}
          viewMode={viewMode}
          onToggleViewMode={toggleViewMode}
          showViewModeToggle
          messageId={messageId}
          meta={meta}
          pinned={pinActions}
          className={cn("mt-1.5 -ml-1.5", streamed && "cx-enter")}
        />
      ) : null}
    </div>
  );
}
