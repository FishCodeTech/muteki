"use client";

import { useEffect, useLayoutEffect, useRef } from "react";
import { desktopChatBridge, type DesktopPreviewEvent } from "@/lib/desktopChatBridge";
import { onPaneResizeEnd, paneResizing } from "@/lib/paneResize";
import {
  type BoxRect,
  type Hole,
  disjoint,
  intersectBoxes,
  isFullyCoveredByHoles,
  sameHoles,
} from "./nativePreviewGeometry";

const transparent = (color: string) => color === "transparent" || /^rgba\(.*,\s*0\)$/.test(color);

function paints(el: Element, style: CSSStyleDeclaration) {
  if (el instanceof HTMLImageElement || el instanceof HTMLCanvasElement || el instanceof HTMLVideoElement || el instanceof SVGSVGElement) return true;
  if (!transparent(style.backgroundColor) || style.backgroundImage !== "none" || style.boxShadow !== "none") return true;
  if (style.backdropFilter && style.backdropFilter !== "none") return true;
  if (parseFloat(style.borderTopWidth) > 0 && !transparent(style.borderTopColor)) return true;
  return Array.from(el.childNodes).some((child) => child.nodeType === Node.TEXT_NODE && Boolean(child.textContent?.trim()));
}

function collect(el: Element, out: Array<{ rect: DOMRect; el: Element }>, budget: { left: number }) {
  if (--budget.left < 0) return;
  const style = getComputedStyle(el);
  if (style.display === "none" || style.visibility === "hidden" || Number(style.opacity) === 0) return;
  const rect = el.getBoundingClientRect();
  if (rect.width >= 1 && rect.height >= 1 && (paints(el, style) || budget.left === 0)) { out.push({ rect, el }); return; }
  for (const child of Array.from(el.children)) collect(child, out, budget);
}

const positioned = (el: Element) => { const position = getComputedStyle(el).position; return position === "absolute" || position === "fixed"; };

const CLIPPING_OVERFLOW = /(hidden|clip|scroll|auto)/;

function visibleClipBox(node: HTMLElement, rect: DOMRect): BoxRect | null {
  let clip = intersectBoxes(rect, { left: 0, top: 0, right: window.innerWidth, bottom: window.innerHeight });
  if (!clip) return null;
  for (let el: HTMLElement | null = node.parentElement; el; el = el.parentElement) {
    const style = getComputedStyle(el);
    if (style.display === "none" || style.visibility === "hidden" || Number(style.opacity) === 0) return null;
    if (el.getAttribute("aria-hidden") === "true" || el.inert) return null;
    const clipX = CLIPPING_OVERFLOW.test(style.overflowX);
    const clipY = CLIPPING_OVERFLOW.test(style.overflowY);
    if (clipX || clipY) {
      const bounds = el.getBoundingClientRect();
      clip = intersectBoxes(clip, {
        left: clipX ? bounds.left : -Infinity,
        top: clipY ? bounds.top : -Infinity,
        right: clipX ? bounds.right : Infinity,
        bottom: clipY ? bounds.bottom : Infinity,
      });
      if (!clip) return null;
    }
  }
  return clip;
}

function overlaps(target: Element, area: DOMRect) {
  const rect = target.getBoundingClientRect();
  return rect.width >= 1 && rect.height >= 1
    && rect.left < area.right && area.left < rect.right
    && rect.top < area.bottom && area.top < rect.bottom;
}

function infiniteAnimation(el: Element) {
  return getComputedStyle(el).animationIterationCount.split(",").some((value) => value.trim() === "infinite");
}

function findHoles(node: HTMLElement, area: DOMRect, remembered: Set<Element>, probe: boolean): Hole[] {
  const boxes: Array<{ rect: DOMRect; el: Element }> = [];
  const add = (el: Element) => {
    collect(el, boxes, { left: 200 });
  };
  for (const child of Array.from(document.body.children)) {
    if (child.contains(node) || child instanceof HTMLScriptElement || child instanceof HTMLStyleElement) continue;
    add(child);
  }
  for (let current: Element = node; current.parentElement && current !== document.body; current = current.parentElement) {
    for (const sibling of Array.from(current.parentElement.children)) {
      if (sibling !== current && positioned(sibling)) add(sibling);
    }
  }
  for (const el of Array.from(remembered)) {
    if (!el.isConnected || el.contains(node)) { remembered.delete(el); continue; }
    const before = boxes.length;
    add(el);
    if (boxes.length === before) remembered.delete(el);
  }
  if (probe) {
    const STEP = 24;
    const inBoxes = (x: number, y: number) => boxes.some(({ rect }) => x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom);
    const bottom = Math.min(area.bottom, window.innerHeight), right = Math.min(area.right, window.innerWidth);
    for (let y = Math.max(area.top, 0) + STEP / 2; y < bottom; y += STEP) {
      for (let x = Math.max(area.left, 0) + STEP / 2; x < right; x += STEP) {
        if (inBoxes(x, y)) continue;
        const hit = document.elementFromPoint(x, y);
        if (!hit || hit === node || node.contains(hit)) continue;
        let cover: Element = hit;
        for (let el = hit.parentElement; el && !el.contains(node); el = el.parentElement) {
          const rect = el.getBoundingClientRect();
          if (positioned(el) && x >= rect.left && x < rect.right && y >= rect.top && y < rect.bottom) cover = el;
        }
        remembered.add(cover);
        boxes.push({ rect: cover.getBoundingClientRect(), el: cover });
      }
    }
  }
  const holes: Hole[] = [];
  for (const { rect, el } of boxes) {
    const left = Math.max(rect.left, area.left), top = Math.max(rect.top, area.top);
    const width = Math.min(rect.right, area.right) - left, height = Math.min(rect.bottom, area.bottom) - top;
    if (width < 1 || height < 1) continue;
    holes.push({ x: left, y: top, width, height, radius: parseFloat(getComputedStyle(el).borderTopLeftRadius) || 0 });
  }
  return disjoint(holes);
}

const PROBE_GAP = 200;
const HOLES_THROTTLE_MS = 80;
const OVERLAY_SELECTOR = '[data-cx-layer], .cx-portal, [data-portal-scope], [role="dialog"], [role="menu"], [role="listbox"], [role="tooltip"], [aria-modal="true"], [popover], [data-slot="popover-content"], [data-slot="menu-content"], [data-slot="select-content"], [data-slot="tooltip-content"], [data-slot="hover-card-content"], [data-slot="dialog-content"], [data-slot="drawer-content"], [data-slot="toaster"]';
const RELEVANT_ATTRS = new Set(["aria-modal", "hidden", "style", "class", "inert", "data-open", "data-ending-style", "data-collapsed"]);

function hasVisibleModalDialog(node: HTMLElement): boolean {
  const dialogs = document.querySelectorAll<HTMLElement>('[role="dialog"][aria-modal="true"]');
  for (let i = 0; i < dialogs.length; i += 1) {
    const dialog = dialogs[i];
    if (dialog.getClientRects().length > 0 && !dialog.contains(node)) return true;
  }
  return false;
}

function isOverlayNode(node: Node): boolean {
  if (!(node instanceof Element)) return false;
  return node.matches(OVERLAY_SELECTOR) || Boolean(node.querySelector(OVERLAY_SELECTOR));
}

function hasRelevantMutation(records: MutationRecord[], previewNode: HTMLElement): boolean {
  for (let i = 0; i < records.length; i += 1) {
    const record = records[i];
    const target = record.target;
    if (target === document.body) return true;
    if (!(target instanceof Element)) continue;
    if (target.contains(previewNode) || previewNode.contains(target)) return true;
    if (record.attributeName === "aria-modal") return true;
    if (record.attributeName && RELEVANT_ATTRS.has(record.attributeName) && target.parentElement?.contains(previewNode)) return true;
    if (target.closest(OVERLAY_SELECTOR)) return true;
    if (target.parentElement === document.body) return true;
    if (record.type === "childList") {
      for (let j = 0; j < record.addedNodes.length; j += 1) {
        if (isOverlayNode(record.addedNodes[j])) return true;
      }
      for (let j = 0; j < record.removedNodes.length; j += 1) {
        if (isOverlayNode(record.removedNodes[j])) return true;
      }
    }
  }
  return false;
}

const shownPreviews = new Map<string, string>();

export function shownNativePreview(threadId: string): string | undefined {
  return shownPreviews.get(threadId);
}

export function NativePreview({ surfaceId, threadId, url, active, revision, persistent = false, viewport = null, cornerRadius = 0, onEvent, onShown }: {
  surfaceId: string; threadId: string; url: string; active: boolean; revision: number;
  persistent?: boolean;
  viewport?: { width: number; height: number } | null;
  cornerRadius?: number;
  onEvent: (event: DesktopPreviewEvent) => void;
  onShown?: (id: string) => void;
}) {
  const element = useRef<HTMLDivElement>(null);
  const currentId = useRef("");
  const hiddenRef = useRef(true);
  const latest = useRef({ url, active, revision, persistent, viewport, cornerRadius, onEvent, onShown });
  latest.current = { url, active, revision, persistent, viewport, cornerRadius, onEvent, onShown };
  const controlsRef = useRef<{
    schedule: (forceHoles?: boolean) => void;
    update: (forceHoles?: boolean) => void;
    requestProbe: () => void;
  } | null>(null);

  useEffect(() => {
    const bridge = desktopChatBridge();
    if (!bridge?.openPreview || !bridge.closePreview || !bridge.onPreview) {
      latest.current.onEvent({ id: "", threadId, url: latest.current.url, status: "error", message: "desktop.preview.unavailable: 桌面预览传输未配置" });
      return;
    }
    let disposed = false;
    let scheduled = 0;
    let scheduledForceHoles = false;
    let lastRevision = latest.current.revision;
    let requestGeneration = 0;
    hiddenRef.current = true;
    let needsShown = true;
    let opening = false;
    const remembered = new Set<Element>();
    let probeDue = false;
    let lastProbe = -Infinity;
    let probeTimer = 0;
    let lastHolesAt = -Infinity;
    let holesTimer = 0;
    let lastOpened: { x: number; y: number; width: number; height: number; viewportWidth: number; viewportHeight: number; cornerRadius: number; holes: Hole[]; url: string; persistent: boolean } | null = null;
    const pending: DesktopPreviewEvent[] = [];
    const receive = (event: DesktopPreviewEvent) => {
      if (disposed || event.threadId !== threadId) return;
      if (event.status === "pointerdown") {
        const node = element.current;
        if (node) for (const type of ["pointerdown", "mousedown"]) node.dispatchEvent(new (type === "pointerdown" && typeof PointerEvent === "function" ? PointerEvent : MouseEvent)(type, { bubbles: true, cancelable: true, composed: true }));
        return;
      }
      if (opening || !currentId.current) { pending.push(event); return; }
      if (event.id === currentId.current) latest.current.onEvent(event);
    };
    const unsubscribe = bridge.onPreview(receive);
    const update = (forceHoles = false) => {
      if (disposed) return;
      const node = element.current;
      if (!node) return;
      const state = latest.current;
      const hidePreview = () => {
        if (hiddenRef.current) return;
        ++requestGeneration;
        hiddenRef.current = true;
        needsShown = true;
        opening = false;
        lastOpened = null;
        pending.length = 0;
        if (holesTimer) {
          window.clearTimeout(holesTimer);
          holesTimer = 0;
        }
        if (shownPreviews.get(threadId) === currentId.current) shownPreviews.delete(threadId);
        void bridge.closePreview!({ id: currentId.current || undefined, surfaceId, hide: true }).catch((error) => receive({ id: currentId.current, threadId, url: state.url, status: "error", message: String(error) }));
      };
      if (!state.active || document.hidden) {
        hidePreview();
        return;
      }
      const rect = node.getBoundingClientRect();
      const dialogVisible = hasVisibleModalDialog(node);
      const clipped = visibleClipBox(node, rect);
      if (dialogVisible || rect.width < 1 || rect.height < 1 || !clipped) {
        hidePreview();
        return;
      }
      const now = performance.now();
      const resizing = paneResizing();
      const canReuseHoles = !hiddenRef.current && Boolean(lastOpened) && (resizing || (!forceHoles && !probeDue && now - lastHolesAt < HOLES_THROTTLE_MS));
      let holes: Hole[];
      if (canReuseHoles && lastOpened) {
        holes = lastOpened.holes;
        if (!resizing && !holesTimer) {
          holesTimer = window.setTimeout(() => {
            holesTimer = 0;
            schedule(true);
          }, Math.max(16, HOLES_THROTTLE_MS - (now - lastHolesAt)));
        }
      } else {
        if (holesTimer) {
          window.clearTimeout(holesTimer);
          holesTimer = 0;
        }
        const probe = probeDue && !resizing;
        if (probe) { probeDue = false; lastProbe = now; }
        lastHolesAt = now;
        holes = findHoles(node, rect, remembered, probe);
      }
      if (isFullyCoveredByHoles(rect, holes)) {
        hidePreview();
        return;
      }
      hiddenRef.current = false;
      const reload = state.revision !== lastRevision;
      lastRevision = state.revision;
      const viewportWidth = state.viewport?.width ?? rect.width;
      const viewportHeight = state.viewport?.height ?? rect.height;
      const nextCornerRadius = state.cornerRadius ?? 0;
      const next = { x: rect.x, y: rect.y, width: rect.width, height: rect.height, viewportWidth, viewportHeight, cornerRadius: nextCornerRadius, holes, url: state.url, persistent: state.persistent };
      if (
        !reload
        && lastOpened
        && lastOpened.x === next.x
        && lastOpened.y === next.y
        && lastOpened.width === next.width
        && lastOpened.height === next.height
        && lastOpened.viewportWidth === next.viewportWidth
        && lastOpened.viewportHeight === next.viewportHeight
        && lastOpened.cornerRadius === next.cornerRadius
        && lastOpened.url === next.url
        && lastOpened.persistent === next.persistent
        && sameHoles(lastOpened.holes, holes)
      ) return;
      lastOpened = next;
      const generation = ++requestGeneration;
      opening = true;
      void bridge.openPreview!({
        surfaceId,
        threadId,
        url: state.url,
        rect: { x: rect.x, y: rect.y, width: rect.width, height: rect.height },
        viewport: state.viewport ? { width: state.viewport.width, height: state.viewport.height } : undefined,
        cornerRadius: nextCornerRadius,
        holes,
        reload,
        persistent: state.persistent,
      }).then((opened) => {
        if (!opened || typeof opened.id !== "string" || !opened.id) throw new Error("desktop.preview.invalid_reply: 预览缺少身份");
        if (disposed) { void bridge.closePreview!({ id: opened.id, surfaceId }).catch((error) => console.error("desktop.preview.cleanup_failed", error)); return; }
        if (generation !== requestGeneration) {
          if (hiddenRef.current) void bridge.closePreview!({ id: opened.id, surfaceId, hide: true }).catch((error) => console.error("desktop.preview.hide_failed", error));
          return;
        }
        opening = false;
        currentId.current = opened.id;
        shownPreviews.set(threadId, opened.id);
        if (needsShown) {
          needsShown = false;
          latest.current.onShown?.(opened.id);
        }
        for (const event of pending.splice(0)) receive(event);
      }).catch((error) => {
        if (!disposed && generation === requestGeneration) {
          opening = false;
          lastOpened = null;
          pending.length = 0;
          if (!currentId.current) hiddenRef.current = true;
          latest.current.onEvent({ id: currentId.current, threadId, url: state.url, status: "error", message: error instanceof Error ? error.message : String(error) });
        }
      });
    };
    const run = () => {
      scheduled = 0;
      const force = scheduledForceHoles;
      scheduledForceHoles = false;
      update(force);
    };
    const schedule = (forceHoles = false) => {
      if (forceHoles) scheduledForceHoles = true;
      if (!scheduled) scheduled = requestAnimationFrame(run);
    };
    const flush = (forceHoles = false) => {
      if (scheduled) {
        cancelAnimationFrame(scheduled);
        scheduled = 0;
      }
      const force = forceHoles || scheduledForceHoles;
      scheduledForceHoles = false;
      update(force);
    };
    const requestProbe = () => {
      if (!latest.current.active || document.hidden) return;
      const wait = lastProbe + PROBE_GAP - performance.now();
      if (wait > 0) {
        if (!probeTimer) probeTimer = window.setTimeout(() => { probeTimer = 0; requestProbe(); }, wait);
        return;
      }
      probeDue = true;
      schedule(true);
    };
    controlsRef.current = { schedule, update: flush, requestProbe };
    schedule(true);
    return () => {
      disposed = true;
      ++requestGeneration;
      hiddenRef.current = true;
      cancelAnimationFrame(scheduled);
      window.clearTimeout(probeTimer);
      window.clearTimeout(holesTimer);
      unsubscribe();
      controlsRef.current = null;
      if (shownPreviews.get(threadId) === currentId.current) shownPreviews.delete(threadId);
      void bridge.closePreview!({ id: currentId.current || undefined, surfaceId }).catch((error) => console.error("desktop.preview.cleanup_failed", error));
      currentId.current = "";
    };
  }, [surfaceId, threadId]);

  useLayoutEffect(() => {
    if (!active) controlsRef.current?.update(false);
  }, [active]);

  useEffect(() => {
    const controls = controlsRef.current;
    if (!controls) return;
    if (!active) {
      controls.update(false);
      return;
    }
    const schedule = () => controls.schedule(false);
    const scheduleForced = () => controls.schedule(true);
    const resized = () => controls.update(true);
    const offResizeEnd = onPaneResizeEnd(scheduleForced);
    const running = new Map<Element, Set<string>>();
    let tracking = 0;
    let trackUntil = 0;
    const track = () => {
      controls.update(false);
      tracking = running.size && performance.now() < trackUntil ? requestAnimationFrame(track) : 0;
      if (!tracking) running.clear();
    };
    const LAYOUT = /^(width|height|min-width|max-width|left|right|top|bottom|inset|margin|padding|flex|grid|transform|translate|scale)/;
    const ANCESTOR_LAYOUT = /^(width|height|min-width|max-width|left|right|top|bottom|inset|margin|padding|flex|grid|transform|translate|scale|opacity)/;
    const isOverlayTarget = (target: Element) => target.matches(OVERLAY_SELECTOR) || Boolean(target.closest(OVERLAY_SELECTOR));
    const ancestor = (event: TransitionEvent) => {
      const node = element.current;
      const target = event.target;
      if (!node || !(target instanceof Element)) return null;
      if (target.contains(node)) return ANCESTOR_LAYOUT.test(event.propertyName) ? target : null;
      if (LAYOUT.test(event.propertyName) && target.parentElement?.contains(node)) return target;
      return LAYOUT.test(event.propertyName) && (isOverlayTarget(target) || overlaps(target, node.getBoundingClientRect())) ? target : null;
    };
    const follow = (event: TransitionEvent) => {
      const target = ancestor(event);
      if (!target) return;
      const properties = running.get(target) ?? new Set<string>();
      properties.add(event.propertyName);
      running.set(target, properties);
      trackUntil = performance.now() + 2000;
      if (!tracking) tracking = requestAnimationFrame(track);
    };
    const settle = (event: TransitionEvent) => {
      const target = ancestor(event);
      const properties = target && running.get(target);
      if (!properties) return;
      properties.delete(event.propertyName);
      if (!properties.size) running.delete(target);
      if (!running.size) scheduleForced();
    };
    const animating = (event: AnimationEvent) => {
      const target = event.target;
      const node = element.current;
      if (!(target instanceof Element) || !node || target.contains(node) || node.contains(target)) return;
      if (infiniteAnimation(target)) return;
      if (!isOverlayTarget(target) && !overlaps(target, node.getBoundingClientRect())) return;
      const properties = running.get(target) ?? new Set<string>();
      properties.add(`animation:${event.animationName}`);
      running.set(target, properties);
      trackUntil = performance.now() + 2000;
      if (!tracking) tracking = requestAnimationFrame(track);
    };
    const animated = (event: AnimationEvent) => {
      const target = event.target;
      const node = element.current;
      const properties = target instanceof Element ? running.get(target) : undefined;
      if (properties) {
        properties.delete(`animation:${event.animationName}`);
        if (!properties.size) running.delete(target as Element);
        scheduleForced();
        return;
      }
      if (target instanceof Element && node && !node.contains(target) && (isOverlayTarget(target) || overlaps(target, node.getBoundingClientRect()))) {
        scheduleForced();
      }
    };
    const inputTimers = new Set<number>();
    const input = () => {
      controls.requestProbe();
      for (const delay of [250, 620]) {
        const id = window.setTimeout(() => {
          inputTimers.delete(id);
          controls.requestProbe();
        }, delay);
        inputTimers.add(id);
      }
    };
    document.addEventListener("transitionrun", follow, true);
    document.addEventListener("transitionend", settle, true);
    document.addEventListener("transitioncancel", settle, true);
    document.addEventListener("animationstart", animating, true);
    document.addEventListener("animationend", animated, true);
    document.addEventListener("animationcancel", animated, true);
    for (const type of ["pointerup", "keyup", "focusin"]) document.addEventListener(type, input, true);
    const resize = new ResizeObserver(resized);
    const observed = new Set<Element>();
    for (const candidate of [
      element.current,
      element.current?.closest('[data-testid="preview-surface"]'),
      element.current?.closest("aside, main"),
      element.current?.closest(".ai-conv-shell"),
    ]) {
      if (candidate && !observed.has(candidate)) {
        observed.add(candidate);
        resize.observe(candidate);
      }
    }
    const mutations = new MutationObserver((records) => {
      const node = element.current;
      if (!node || !hasRelevantMutation(records, node)) return;
      controls.schedule(false);
    });
    mutations.observe(document.body, {
      childList: true,
      subtree: true,
      attributes: true,
      attributeFilter: ["aria-modal", "hidden", "style", "class", "inert", "data-open", "data-ending-style", "data-collapsed"],
    });
    window.addEventListener("resize", scheduleForced);
    window.addEventListener("scroll", schedule, true);
    document.addEventListener("visibilitychange", scheduleForced);
    controls.schedule(true);
    return () => {
      cancelAnimationFrame(tracking);
      for (const id of inputTimers) window.clearTimeout(id);
      inputTimers.clear();
      document.removeEventListener("transitionrun", follow, true);
      document.removeEventListener("transitionend", settle, true);
      document.removeEventListener("transitioncancel", settle, true);
      document.removeEventListener("animationstart", animating, true);
      document.removeEventListener("animationend", animated, true);
      document.removeEventListener("animationcancel", animated, true);
      for (const type of ["pointerup", "keyup", "focusin"]) document.removeEventListener(type, input, true);
      resize.disconnect();
      mutations.disconnect();
      offResizeEnd();
      window.removeEventListener("resize", scheduleForced);
      window.removeEventListener("scroll", schedule, true);
      document.removeEventListener("visibilitychange", scheduleForced);
    };
  }, [surfaceId, threadId, active]);

  useEffect(() => { controlsRef.current?.schedule(false); }, [url, active, revision, persistent, viewport?.width, viewport?.height, cornerRadius]);
  return <div ref={element} className="h-full w-full bg-white" role="region" aria-label="隔离的桌面网页预览" />;
}
