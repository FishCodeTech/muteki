"use client";

import {
  useCallback,
  useEffect,
  useRef,
  useState,
  useSyncExternalStore,
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
} from "react";
import { AnimatePresence, motion } from "motion/react";
import { cn } from "../utils/cn";
import { useReducedMotion } from "../utils/reducedMotion";
import { Icon, type IconName } from "../icons/Icon";
import { EASE_OUT } from "./motion";
import { Portal } from "./Portal";

export type ToastTone = "neutral" | "success" | "danger" | "warning" | "info";

export interface ToastInput {
  title: ReactNode;
  description?: ReactNode;
  tone?: ToastTone;
  icon?: IconName;
  action?: { label: string; onClick: () => void };
  duration?: number;
}

export interface ToastItem extends ToastInput {
  id: number;
  tone: ToastTone;
  duration: number;
}

let items: ToastItem[] = [];
let seq = 0;
const listeners = new Set<() => void>();
const emit = () => listeners.forEach((listener) => listener());

let toasterSeq = 0;
const mountedToasters = new Set<number>();
const toasterOwnerListeners = new Set<() => void>();
const emitToasterOwners = () => toasterOwnerListeners.forEach((listener) => listener());

function activeToasterId(): number | null {
  for (const id of mountedToasters) return id;
  return null;
}

function enqueue(input: string | ToastInput, defaults?: Partial<ToastInput>): number {
  seq += 1;
  const normalized: ToastInput = typeof input === "string" ? { title: input } : input;
  const item: ToastItem = {
    tone: "neutral",
    duration: 3600,
    ...defaults,
    ...normalized,
    id: seq,
  };
  items = [...items, item].slice(-4);
  emit();
  return item.id;
}

export function dismissToast(id: number) {
  items = items.filter((item) => item.id !== id);
  emit();
}

export type ToastOptionsArg = Omit<ToastInput, "title">;

function toastFn(input: string | ToastInput, options?: ToastOptionsArg): number {
  const payload = typeof input === "string" ? { ...options, title: input } : { ...options, ...input };
  return enqueue(payload);
}

export const toast = Object.assign(toastFn, {
  success: (input: string | ToastInput, options?: ToastOptionsArg) =>
    enqueue(typeof input === "string" ? { ...options, title: input } : { ...options, ...input }, { tone: "success" }),
  danger: (input: string | ToastInput, options?: ToastOptionsArg) =>
    enqueue(typeof input === "string" ? { ...options, title: input } : { ...options, ...input }, { tone: "danger" }),
  error: (input: string | ToastInput, options?: ToastOptionsArg) =>
    enqueue(typeof input === "string" ? { ...options, title: input } : { ...options, ...input }, { tone: "danger" }),
  warning: (input: string | ToastInput, options?: ToastOptionsArg) =>
    enqueue(typeof input === "string" ? { ...options, title: input } : { ...options, ...input }, { tone: "warning" }),
  info: (input: string | ToastInput, options?: ToastOptionsArg) =>
    enqueue(typeof input === "string" ? { ...options, title: input } : { ...options, ...input }, { tone: "info" }),
  dismiss: dismissToast,
});

function useToasts(): ToastItem[] {
  return useSyncExternalStore(
    (listener) => { listeners.add(listener); return () => listeners.delete(listener); },
    () => items,
    () => items,
  );
}

const TONE_ICON: Record<ToastTone, { icon: IconName; className: string }> = {
  neutral: { icon: "info", className: "text-cx-fg-3" },
  info: { icon: "info", className: "text-[var(--ui-info)]" },
  success: { icon: "checkCircle", className: "text-cx-success" },
  danger: { icon: "circleAlert", className: "text-cx-danger" },
  warning: { icon: "alert", className: "text-cx-warning" },
};

const SWIPE_DISMISS_DISTANCE = 80;
const SWIPE_VELOCITY_THRESHOLD = 0.11;

function ToastCard({ item, reduced }: { item: ToastItem; reduced: boolean }) {
  const [hovered, setHovered] = useState(false);
  const [focused, setFocused] = useState(false);
  const [pageHidden, setPageHidden] = useState(() => (typeof document !== "undefined" ? document.hidden : false));
  const [dragOffset, setDragOffset] = useState(0);
  const [dragging, setDragging] = useState(false);

  const remainingRef = useRef(item.duration);
  const startedAtRef = useRef(0);
  const timerRef = useRef<number | null>(null);
  const dragRef = useRef<{ pointerId: number; startX: number; startTime: number; captured: boolean } | null>(null);

  useEffect(() => {
    remainingRef.current = item.duration;
  }, [item.duration, item.id]);

  useEffect(() => {
    const onVisibility = () => setPageHidden(document.hidden);
    document.addEventListener("visibilitychange", onVisibility);
    return () => document.removeEventListener("visibilitychange", onVisibility);
  }, []);

  const paused = hovered || focused || pageHidden || dragging;

  useEffect(() => {
    if (!item.duration) return;
    if (paused) {
      if (timerRef.current !== null) {
        window.clearTimeout(timerRef.current);
        timerRef.current = null;
        if (startedAtRef.current > 0) {
          remainingRef.current = Math.max(0, remainingRef.current - (Date.now() - startedAtRef.current));
          startedAtRef.current = 0;
        }
      }
      return;
    }
    const wait = Math.max(200, remainingRef.current);
    startedAtRef.current = Date.now();
    timerRef.current = window.setTimeout(() => {
      timerRef.current = null;
      dismissToast(item.id);
    }, wait);
    return () => {
      if (timerRef.current !== null) {
        window.clearTimeout(timerRef.current);
        timerRef.current = null;
      }
    };
  }, [item.duration, item.id, paused]);

  const handlePointerDown = useCallback((event: ReactPointerEvent<HTMLDivElement>) => {
    if (event.button !== 0 && event.pointerType === "mouse") return;
    const target = event.target as HTMLElement | null;
    if (target?.closest("button, a, input, textarea, select")) return;
    dragRef.current = {
      pointerId: event.pointerId,
      startX: event.clientX,
      startTime: Date.now(),
      captured: false,
    };
    setDragging(true);
  }, []);

  const handlePointerMove = useCallback((event: ReactPointerEvent<HTMLDivElement>) => {
    const state = dragRef.current;
    if (!state || state.pointerId !== event.pointerId) return;
    const dx = event.clientX - state.startX;
    if (!state.captured && Math.abs(dx) > 4) {
      state.captured = true;
      try {
        event.currentTarget.setPointerCapture(event.pointerId);
      } catch {}
    }
    if (!state.captured) return;
    setDragOffset(dx > 0 ? dx : dx * 0.22);
  }, []);

  const finishDrag = useCallback((event: ReactPointerEvent<HTMLDivElement>, cancelled: boolean) => {
    const state = dragRef.current;
    if (!state || state.pointerId !== event.pointerId) return;
    dragRef.current = null;
    setDragging(false);
    if (state.captured) {
      try {
        event.currentTarget.releasePointerCapture(event.pointerId);
      } catch {}
    }
    if (cancelled) {
      setDragOffset(0);
      return;
    }
    const dx = event.clientX - state.startX;
    const dt = Math.max(1, Date.now() - state.startTime);
    const velocity = dx / dt;
    if (dx > SWIPE_DISMISS_DISTANCE || (dx > 24 && velocity > SWIPE_VELOCITY_THRESHOLD)) {
      dismissToast(item.id);
      return;
    }
    setDragOffset(0);
  }, [item.id]);

  const tone = TONE_ICON[item.tone];
  const dragOpacity = dragOffset > 0 ? Math.max(0.35, 1 - dragOffset / 220) : 1;

  return (
    <div
      role="status"
      data-slot="toast"
      data-tone={item.tone}
      data-swiping={dragging ? "true" : undefined}
      onPointerEnter={() => setHovered(true)}
      onPointerLeave={() => setHovered(false)}
      onFocusCapture={() => setFocused(true)}
      onBlurCapture={(event) => {
        if (!event.currentTarget.contains(event.relatedTarget as Node | null)) setFocused(false);
      }}
      onPointerDown={handlePointerDown}
      onPointerMove={handlePointerMove}
      onPointerUp={(event) => finishDrag(event, false)}
      onPointerCancel={(event) => finishDrag(event, true)}
      style={{
        transform: dragOffset !== 0 ? `translate3d(${dragOffset}px, 0, 0)` : undefined,
        opacity: dragOffset > 0 ? dragOpacity : undefined,
        transition: dragging || reduced ? "none" : "transform 200ms var(--ui-ease-out), opacity 200ms var(--ui-ease-out)",
      }}
      className="pointer-events-auto flex w-[340px] max-w-[calc(100vw-32px)] touch-pan-y select-none items-start gap-2.5 rounded-[12px] bg-cx-overlay px-3.5 py-3 shadow-cx-pop dark:shadow-[var(--ui-sheen),var(--cx-shadow-pop)]"
    >
      <Icon name={item.icon ?? tone.icon} size={16} className={cn("mt-[2px] shrink-0", tone.className)} />
      <div className="min-w-0 flex-1 select-text">
        <p className="text-cx-sm font-medium leading-5 text-cx-fg [overflow-wrap:anywhere]">{item.title}</p>
        {item.description ? <p className="mt-0.5 text-cx-xs leading-5 text-cx-fg-3 [overflow-wrap:anywhere]">{item.description}</p> : null}
      </div>
      {item.action ? (
        <button
          type="button"
          onClick={() => { item.action?.onClick(); dismissToast(item.id); }}
          className="cx-press shrink-0 rounded-[6px] px-2 py-0.5 text-cx-xs font-medium text-cx-accent hover:bg-cx-accent-soft focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--cx-focus)]"
        >
          {item.action.label}
        </button>
      ) : null}
      <button
        type="button"
        aria-label="关闭通知"
        onClick={() => dismissToast(item.id)}
        className="cx-press -mr-1 -mt-0.5 grid size-6 shrink-0 place-items-center rounded-md text-cx-fg-4 hover:bg-cx-hover hover:text-cx-fg focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-[var(--cx-focus)]"
      >
        <Icon name="x" size={12} />
      </button>
    </div>
  );
}

export function Toaster() {
  const [instanceId] = useState(() => ++toasterSeq);
  useEffect(() => {
    mountedToasters.add(instanceId);
    emitToasterOwners();
    return () => {
      mountedToasters.delete(instanceId);
      emitToasterOwners();
    };
  }, [instanceId]);
  const ownerId = useSyncExternalStore(
    (listener) => { toasterOwnerListeners.add(listener); return () => toasterOwnerListeners.delete(listener); },
    activeToasterId,
    () => null,
  );
  const list = useToasts();
  const reduced = useReducedMotion();
  if (ownerId !== instanceId) return null;
  return (
    <Portal unscoped>
      <div
        aria-live="polite"
        data-slot="toaster"
        className="pointer-events-none fixed bottom-[max(1rem,env(safe-area-inset-bottom,0px))] right-[max(1rem,env(safe-area-inset-right,0px))] z-(--z-toast) flex max-w-[calc(100vw-2rem-env(safe-area-inset-left,0px)-env(safe-area-inset-right,0px))] flex-col items-end gap-2"
      >
        <AnimatePresence initial={false}>
          {list.map((item) => (
            <motion.div
              key={item.id}
              initial={reduced ? { opacity: 0 } : { opacity: 0, transform: "translateY(100%) scale(0.96)" }}
              animate={
                reduced
                  ? { opacity: 1, transition: { duration: 0.14, ease: EASE_OUT } }
                  : { opacity: 1, transform: "translateY(0%) scale(1)", transition: { duration: 0.36, ease: EASE_OUT } }
              }
              exit={
                reduced
                  ? { opacity: 0, transition: { duration: 0.12 } }
                  : { opacity: 0, transform: "translateX(24px) scale(0.96)", transition: { duration: 0.18, ease: EASE_OUT } }
              }
            >
              <ToastCard item={item} reduced={reduced} />
            </motion.div>
          ))}
        </AnimatePresence>
      </div>
    </Portal>
  );
}
