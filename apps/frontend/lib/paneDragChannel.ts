"use client";

import { useSyncExternalStore } from "react";
import type { PaneBoxRect, PaneDropKind } from "./paneDrop";
import type { PaneDropPlacement } from "./paneLayoutStore";

export interface PaneDragSession {
  threadId: string;
  title: string;
  x: number;
  y: number;
}

export interface PaneDropHit {
  paneId: string;
  placement: PaneDropPlacement;
  kind: PaneDropKind;
  label: string;
  viewportRect: PaneBoxRect;
}

export interface PaneDropCommitResult {
  applied: boolean;
  landingRect: PaneBoxRect | null;
  announcement: string;
}

export interface PaneDropController {
  update: (session: PaneDragSession) => PaneDropHit | null;
  commit: (session: PaneDragSession) => PaneDropCommitResult | null;
  cancel: () => void;
}

const controllers = new Map<string, PaneDropController>();
const hoveredByWorkspace = new Map<string, string | null>();
const hoverListeners = new Set<() => void>();

export function registerPaneDropController(
  workspace: string,
  controller: PaneDropController,
): () => void {
  controllers.set(workspace, controller);
  return () => {
    if (controllers.get(workspace) === controller) controllers.delete(workspace);
  };
}

export function updatePaneDrag(workspace: string, session: PaneDragSession): PaneDropHit | null {
  return controllers.get(workspace)?.update(session) ?? null;
}

export function commitPaneDrag(
  workspace: string,
  session: PaneDragSession,
): PaneDropCommitResult | null {
  return controllers.get(workspace)?.commit(session) ?? null;
}

export function cancelPaneDrag(workspace: string): void {
  controllers.get(workspace)?.cancel();
}

export function setHoveredSidebarThread(
  workspace: string,
  threadId: string | null,
  onlyIfCurrent?: string,
): void {
  if (!workspace) return;
  const current = hoveredByWorkspace.get(workspace) ?? null;
  if (onlyIfCurrent !== undefined && current !== onlyIfCurrent) return;
  if (current === threadId) return;
  if (threadId === null) hoveredByWorkspace.delete(workspace);
  else hoveredByWorkspace.set(workspace, threadId);
  for (const listener of [...hoverListeners]) listener();
}

function subscribeHover(listener: () => void): () => void {
  hoverListeners.add(listener);
  return () => {
    hoverListeners.delete(listener);
  };
}

export function useHoveredSidebarThread(workspace: string): string | null {
  return useSyncExternalStore(
    subscribeHover,
    () => (workspace ? hoveredByWorkspace.get(workspace) ?? null : null),
    () => null,
  );
}
