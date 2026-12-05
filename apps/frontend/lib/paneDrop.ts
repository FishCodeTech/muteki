import {
  countPanes,
  findPaneLeaf,
  insertPaneLeaf,
  listPaneLeaves,
  MAX_PANES,
  removePaneLeaf,
  type PaneAxis,
  type PaneDirection,
  type PaneDropPlacement,
  type PaneLayoutState,
  type PaneLeaf,
  type PaneNode,
  type PanePlacement,
  type PaneSplit,
} from "./paneLayoutStore";

export const PANE_MIN_WIDTH = 340;
export const PANE_MIN_HEIGHT = 220;
export const PANE_SEPARATOR_PX = 3;
export const PANE_DROP_EDGE_RATIO = 0.35;

export type PaneRect = { x: number; y: number; w: number; h: number };
export type PaneEdges = { left: boolean; right: boolean; top: boolean; bottom: boolean };
export type PaneLeafBox = { leaf: PaneLeaf; rect: PaneRect; edges: PaneEdges };
export type PaneSeparatorBox = { split: PaneSplit; rect: PaneRect; ratio: number; min: number; max: number };
export type PaneBoxRect = { left: number; top: number; width: number; height: number };
export type PaneMapCell = { paneId: string; threadId: string; active: boolean; rect: PaneRect };
export type PaneDropKind = "split" | "replace" | "move" | "swap";

export interface ResolvedPaneDrop {
  paneId: string;
  placement: PaneDropPlacement;
  kind: PaneDropKind;
  label: string;
  preview: PaneBoxRect;
  viewportRect: PaneBoxRect;
}

export function minExtent(node: PaneNode, axis: PaneAxis): number {
  if (node.kind === "leaf") return axis === "horizontal" ? PANE_MIN_WIDTH : PANE_MIN_HEIGHT;
  const first = minExtent(node.first, axis);
  const second = minExtent(node.second, axis);
  return node.axis === axis ? first + second + PANE_SEPARATOR_PX : Math.max(first, second);
}

export function ratioBounds(split: PaneSplit, totalPx: number): { min: number; max: number } {
  const first = minExtent(split.first, split.axis);
  const second = minExtent(split.second, split.axis);
  if (totalPx <= 0) return { min: 0.05, max: 0.95 };
  if (totalPx < first + second) {
    const fixed = first / (first + second);
    return { min: fixed, max: fixed };
  }
  return { min: first / totalPx, max: 1 - second / totalPx };
}

export function computePaneLayout(
  root: PaneNode,
  size: { width: number; height: number },
): { leaves: PaneLeafBox[]; separators: PaneSeparatorBox[] } {
  const leaves: PaneLeafBox[] = [];
  const separators: PaneSeparatorBox[] = [];
  const visit = (node: PaneNode, rect: PaneRect, edges: PaneEdges) => {
    if (node.kind === "leaf") {
      leaves.push({ leaf: node, rect, edges });
      return;
    }
    const horizontal = node.axis === "horizontal";
    const total = horizontal ? rect.w * size.width : rect.h * size.height;
    const bounds = ratioBounds(node, total);
    const ratio = Math.min(bounds.max, Math.max(bounds.min, node.ratio));
    separators.push({ split: node, rect, ratio, ...bounds });
    if (horizontal) {
      visit(node.first, { ...rect, w: rect.w * ratio }, { ...edges, right: true });
      visit(node.second, { ...rect, x: rect.x + rect.w * ratio, w: rect.w * (1 - ratio) }, { ...edges, left: true });
    } else {
      visit(node.first, { ...rect, h: rect.h * ratio }, { ...edges, bottom: true });
      visit(node.second, { ...rect, y: rect.y + rect.h * ratio, h: rect.h * (1 - ratio) }, { ...edges, top: true });
    }
  };
  visit(root, { x: 0, y: 0, w: 1, h: 1 }, { left: false, right: false, top: false, bottom: false });
  return { leaves, separators };
}

function layoutFitsWorkspace(node: PaneNode, workspaceSize: { width: number; height: number }): boolean {
  if (workspaceSize.width > 0 && minExtent(node, "horizontal") > workspaceSize.width) return false;
  if (workspaceSize.height > 0 && minExtent(node, "vertical") > workspaceSize.height) return false;
  return true;
}

export function canSplitLayoutAt(
  root: PaneNode,
  paneId: string,
  placement: PanePlacement,
  workspaceSize: { width: number; height: number },
): boolean {
  if (countPanes(root) >= MAX_PANES || !findPaneLeaf(root, paneId)) return false;
  const candidate = insertPaneLeaf(
    root,
    paneId,
    placement,
    { kind: "leaf", id: "__probe__", threadId: "" },
    (axis, first, second) => ({ kind: "split", id: "__probe_split__", axis, ratio: 0.5, first, second }),
  );
  return layoutFitsWorkspace(candidate, workspaceSize);
}

export function canMoveLayoutTo(
  root: PaneNode,
  sourcePaneId: string,
  targetPaneId: string,
  placement: PanePlacement,
  workspaceSize: { width: number; height: number },
): boolean {
  if (sourcePaneId === targetPaneId || countPanes(root) < 2) return false;
  const source = findPaneLeaf(root, sourcePaneId);
  if (!source) return false;
  const without = removePaneLeaf(root, sourcePaneId);
  if (!without || !findPaneLeaf(without, targetPaneId)) return false;
  const candidate = insertPaneLeaf(
    without,
    targetPaneId,
    placement,
    source,
    (axis, first, second) => ({ kind: "split", id: "__probe_split__", axis, ratio: 0.5, first, second }),
  );
  return layoutFitsWorkspace(candidate, workspaceSize);
}

export function resolvePaneDropPlacement(
  rect: PaneBoxRect,
  point: { x: number; y: number },
): PaneDropPlacement | null {
  if (rect.width <= 0 || rect.height <= 0) return null;
  if (
    point.x < rect.left
    || point.x > rect.left + rect.width
    || point.y < rect.top
    || point.y > rect.top + rect.height
  ) {
    return null;
  }
  if (point.x < rect.left + rect.width * PANE_DROP_EDGE_RATIO) return "left";
  if (point.x > rect.left + rect.width * (1 - PANE_DROP_EDGE_RATIO)) return "right";
  if (point.y < rect.top + rect.height * PANE_DROP_EDGE_RATIO) return "top";
  if (point.y > rect.top + rect.height * (1 - PANE_DROP_EDGE_RATIO)) return "bottom";
  return "center";
}

export function dropPreviewBox(rect: PaneBoxRect, placement: PaneDropPlacement): PaneBoxRect {
  const halfW = rect.width / 2;
  const halfH = rect.height / 2;
  switch (placement) {
    case "left":
      return { left: rect.left, top: rect.top, width: halfW, height: rect.height };
    case "right":
      return { left: rect.left + halfW, top: rect.top, width: halfW, height: rect.height };
    case "top":
      return { left: rect.left, top: rect.top, width: rect.width, height: halfH };
    case "bottom":
      return { left: rect.left, top: rect.top + halfH, width: rect.width, height: halfH };
    case "center":
      return { left: rect.left, top: rect.top, width: rect.width, height: rect.height };
  }
}

const SPLIT_LABELS: Record<PanePlacement, string> = {
  left: "左侧分屏",
  right: "右侧分屏",
  top: "上方分屏",
  bottom: "下方分屏",
};

const MOVE_LABELS: Record<PanePlacement, string> = {
  left: "移至左侧",
  right: "移至右侧",
  top: "移至上方",
  bottom: "移至下方",
};

export function resolveWorkspaceDrop({
  state,
  workspaceRect,
  leaves,
  draggedThreadId,
  point,
}: {
  state: PaneLayoutState;
  workspaceRect: PaneBoxRect;
  leaves: PaneLeafBox[];
  draggedThreadId: string;
  point: { x: number; y: number };
}): ResolvedPaneDrop | null {
  if (!draggedThreadId || state.zoomedPaneId !== null || workspaceRect.width <= 0 || workspaceRect.height <= 0) {
    return null;
  }
  const lx = point.x - workspaceRect.left;
  const ly = point.y - workspaceRect.top;
  if (lx < 0 || lx > workspaceRect.width || ly < 0 || ly > workspaceRect.height) return null;

  const boxOf = (leafBox: PaneLeafBox): PaneBoxRect => ({
    left: leafBox.rect.x * workspaceRect.width,
    top: leafBox.rect.y * workspaceRect.height,
    width: leafBox.rect.w * workspaceRect.width,
    height: leafBox.rect.h * workspaceRect.height,
  });

  let hovered: PaneLeafBox | null = null;
  let hoveredBox: PaneBoxRect | null = null;
  for (const item of leaves) {
    const box = boxOf(item);
    if (lx >= box.left && lx <= box.left + box.width && ly >= box.top && ly <= box.top + box.height) {
      hovered = item;
      hoveredBox = box;
      break;
    }
  }
  if (!hovered) {
    const eps = 0.5;
    for (const item of leaves) {
      const box = boxOf(item);
      if (
        lx >= box.left - eps
        && lx <= box.left + box.width + eps
        && ly >= box.top - eps
        && ly <= box.top + box.height + eps
      ) {
        hovered = item;
        hoveredBox = box;
        break;
      }
    }
  }
  if (!hovered || !hoveredBox) return null;

  const clampedPoint = {
    x: Math.min(hoveredBox.left + hoveredBox.width, Math.max(hoveredBox.left, lx)),
    y: Math.min(hoveredBox.top + hoveredBox.height, Math.max(hoveredBox.top, ly)),
  };
  const placement = resolvePaneDropPlacement(hoveredBox, clampedPoint);
  if (!placement) return null;

  const existing = listPaneLeaves(state.root).find((leaf) => leaf.threadId === draggedThreadId) ?? null;
  if (existing && existing.id === hovered.leaf.id) return null;

  const workspaceSize = { width: workspaceRect.width, height: workspaceRect.height };
  let kind: PaneDropKind;
  let label: string;
  if (existing) {
    if (placement === "center") {
      kind = "swap";
      label = "交换窗格";
    } else {
      if (!canMoveLayoutTo(state.root, existing.id, hovered.leaf.id, placement, workspaceSize)) return null;
      kind = "move";
      label = MOVE_LABELS[placement];
    }
  } else if (placement === "center") {
    kind = "replace";
    label = hovered.leaf.threadId ? "替换此窗格" : "在此窗格打开";
  } else {
    if (!canSplitLayoutAt(state.root, hovered.leaf.id, placement, workspaceSize)) return null;
    kind = "split";
    label = SPLIT_LABELS[placement];
  }

  const preview = dropPreviewBox(hoveredBox, placement);
  const viewportRect: PaneBoxRect = {
    left: workspaceRect.left + preview.left,
    top: workspaceRect.top + preview.top,
    width: preview.width,
    height: preview.height,
  };
  return {
    paneId: hovered.leaf.id,
    placement,
    kind,
    label,
    preview,
    viewportRect,
  };
}

export function findSpatialNeighbour(
  leaves: PaneLeafBox[],
  fromPaneId: string,
  dir: PaneDirection,
): string | null {
  const from = leaves.find((item) => item.leaf.id === fromPaneId);
  if (!from) return null;
  const f = from.rect;
  const fromCx = f.x + f.w / 2;
  const fromCy = f.y + f.h / 2;
  const eps = 1e-4;
  let best: { id: string; gap: number; offset: number } | null = null;

  for (const candidate of leaves) {
    if (candidate.leaf.id === fromPaneId) continue;
    const t = candidate.rect;
    const acrossRows = t.y < f.y + f.h - eps && t.y + t.h > f.y + eps;
    const acrossCols = t.x < f.x + f.w - eps && t.x + t.w > f.x + eps;
    let gap: number | null = null;
    if (dir === "left" && acrossRows) gap = f.x - (t.x + t.w);
    else if (dir === "right" && acrossRows) gap = t.x - (f.x + f.w);
    else if (dir === "up" && acrossCols) gap = f.y - (t.y + t.h);
    else if (dir === "down" && acrossCols) gap = t.y - (f.y + f.h);
    if (gap === null || gap < -0.002) continue;

    const offset = Math.abs(t.x + t.w / 2 - fromCx) + Math.abs(t.y + t.h / 2 - fromCy);
    if (
      !best
      || gap < best.gap - 1e-5
      || (Math.abs(gap - best.gap) <= 1e-5 && offset < best.offset)
    ) {
      best = { id: candidate.leaf.id, gap, offset };
    }
  }
  return best ? best.id : null;
}

export function buildPaneMap(state: PaneLayoutState): PaneMapCell[] {
  if (state.zoomedPaneId !== null) return [];
  const { leaves } = computePaneLayout(state.root, { width: 0, height: 0 });
  if (leaves.length <= 1) return [];
  return leaves.map(({ leaf, rect }) => ({
    paneId: leaf.id,
    threadId: leaf.threadId,
    active: leaf.id === state.activePaneId,
    rect,
  }));
}

export function describePanePlace(rect: PaneRect): string {
  const side = (start: number, length: number): -1 | 0 | 1 | null => {
    if (length >= 0.8) return null;
    const center = start + length / 2;
    if (center < 0.4) return -1;
    if (center > 0.6) return 1;
    return 0;
  };
  const across = side(rect.x, rect.w);
  const down = side(rect.y, rect.h);
  if (down === null) {
    if (across === -1) return "左侧窗格";
    if (across === 1) return "右侧窗格";
    return "中间窗格";
  }
  if (across === null) {
    if (down === -1) return "上方窗格";
    if (down === 1) return "下方窗格";
    return "中间窗格";
  }
  if (across === -1 && down === -1) return "左上窗格";
  if (across === 1 && down === -1) return "右上窗格";
  if (across === -1 && down === 1) return "左下窗格";
  if (across === 1 && down === 1) return "右下窗格";
  if (across === 0 && down === -1) return "中上窗格";
  if (across === 0 && down === 1) return "中下窗格";
  if (across === -1 && down === 0) return "左中窗格";
  if (across === 1 && down === 0) return "右中窗格";
  return "中间窗格";
}
