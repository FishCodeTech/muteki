export interface Pointer {
  x: number;
  y: number;
}

export interface FrameSubscriber {
  measure?: () => void;
  draw: (time: number, pointer: Pointer | null) => boolean | number;
}

const subscribers = new Set<FrameSubscriber>();
let frame = 0;
const due = new WeakMap<FrameSubscriber, number>();
let pointer: Pointer | null = null;
const startedAt = typeof performance !== 'undefined' ? performance.now() : 0;
let lifecycleListening = false;

export function isClockWindowActive(): boolean {
  if (typeof document === 'undefined') return true;
  if (document.hidden) return false;
  return typeof document.hasFocus === 'function' ? document.hasFocus() : true;
}

function stopFrame() {
  if (frame) {
    cancelAnimationFrame(frame);
    frame = 0;
  }
}

function onLifecycleChange() {
  if (isClockWindowActive()) {
    wake();
  } else {
    stopFrame();
  }
}

function ensureLifecycleListeners() {
  if (lifecycleListening || typeof window === 'undefined' || typeof document === 'undefined') return;
  lifecycleListening = true;
  window.addEventListener('focus', onLifecycleChange);
  window.addEventListener('blur', onLifecycleChange);
  document.addEventListener('visibilitychange', onLifecycleChange);
}

function releaseLifecycleListeners() {
  if (!lifecycleListening || typeof window === 'undefined' || typeof document === 'undefined') return;
  lifecycleListening = false;
  window.removeEventListener('focus', onLifecycleChange);
  window.removeEventListener('blur', onLifecycleChange);
  document.removeEventListener('visibilitychange', onLifecycleChange);
}

function tick(now: number) {
  frame = 0;
  const time = (now - startedAt) / 1000;
  let busy = false;
  const ready: FrameSubscriber[] = [];
  for (const s of subscribers) {
    const at = due.get(s);
    if (at !== undefined && at > time) busy = true;
    else ready.push(s);
  }
  for (const s of ready) s.measure?.();
  for (const s of ready) {
    const next = s.draw(time, pointer);
    if (typeof next === 'number') due.set(s, time + next);
    else due.delete(s);
    busy = next !== false || busy;
  }
  if (busy && isClockWindowActive()) wake();
}

function wake() {
  if (typeof document !== 'undefined' && document.hidden) return;
  if (!frame && subscribers.size > 0 && typeof requestAnimationFrame !== 'undefined') frame = requestAnimationFrame(tick);
}

export function subscribeFrames(subscriber: FrameSubscriber): () => void {
  subscribers.add(subscriber);
  ensureLifecycleListeners();
  wake();
  return () => {
    subscribers.delete(subscriber);
    if (subscribers.size === 0) {
      stopFrame();
      releaseLifecycleListeners();
    }
  };
}

export function setPointer(next: Pointer | null) {
  pointer = next;
  if (isClockWindowActive()) wake();
}

export function requestFrame() {
  wake();
}
