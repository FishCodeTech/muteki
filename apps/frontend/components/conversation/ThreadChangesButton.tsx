"use client";

import type { ConversationView } from "@/lib/useConversation";
import { useSharedGitStatus } from "@/lib/threadGitStatusStore";
import { useWorktreeChanges, worktreeChangesRevision } from "@/lib/threadWorktreeChangesStore";
import { Button, DiffStat, IconButton } from "@muteki/ui";

export function ThreadChangesButton({
  view,
  active,
  disabled,
  onClick,
}: {
  view: ConversationView;
  active: boolean;
  disabled: boolean;
  onClick: () => void;
}) {
  const threadId = view.thread.thread_id;
  const projectId = view.thread.project_id || view.workspace?.project_id || undefined;
  const git = useSharedGitStatus(threadId, projectId);
  const workspacePath = view.workspace?.root_path || "";
  const watching = Boolean(workspacePath) && Boolean(git.status?.is_repo);
  const changes = useWorktreeChanges(threadId, watching, worktreeChangesRevision(view, git.revision), workspacePath);

  if (changes.phase === "ready" && changes.files > 0) {
    const files = `${changes.files} 个文件`;
    return (
      <Button
        size="md"
        variant="ghost"
        icon="fileDiff"
        active={active}
        disabled={disabled}
        shortcut="mod+alt+d"
        tooltip={`${files} +${changes.additions} −${changes.deletions}`}
        aria-label={`变更：${files} +${changes.additions} −${changes.deletions}`}
        data-testid="thread-changes-button"
        data-changes-files={changes.files}
        className="text-cx-fg-2"
        onClick={onClick}
      >
        <span className="hidden cx-tabular @[760px]/header:inline">{files}</span>
        <DiffStat additions={changes.additions} deletions={changes.deletions} className="hidden @[620px]/header:inline-flex" />
      </Button>
    );
  }
  return (
    <IconButton
      size="md"
      icon="fileDiff"
      label={changes.phase === "ready" ? "工作树无改动" : "变更"}
      shortcut="mod+alt+d"
      active={active}
      disabled={disabled}
      data-testid="thread-changes-button"
      data-changes-files={changes.phase === "ready" ? 0 : undefined}
      onClick={onClick}
    />
  );
}
