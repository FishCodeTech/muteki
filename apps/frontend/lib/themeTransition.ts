export const THEME_SWITCHING_CLASS = "theme-switching";
export const THEME_REVEAL_CLASS = "theme-revealing";

const REVEAL_PROPERTIES = ["--theme-reveal-x", "--theme-reveal-y", "--theme-reveal-from", "--theme-reveal-to"] as const;
let activeReveal: ViewTransition | undefined;

export function revealThemeChange(apply: () => void, origin: Element): void {
  const doc = origin.ownerDocument;
  const win = doc.defaultView;
  const root = doc.documentElement;
  const reduced = root.dataset.motion === "reduce" || win?.matchMedia?.("(prefers-reduced-motion: reduce)").matches;
  if (!win || typeof doc.startViewTransition !== "function" || doc.visibilityState === "hidden" || reduced) {
    apply();
    return;
  }

  const rect = origin.getBoundingClientRect();
  const x = rect.left + rect.width / 2;
  const y = rect.top + rect.height / 2;
  const cover = Math.hypot(Math.max(x, win.innerWidth - x), Math.max(y, win.innerHeight - y));
  root.style.setProperty("--theme-reveal-x", `${x}px`);
  root.style.setProperty("--theme-reveal-y", `${y}px`);
  root.style.setProperty("--theme-reveal-from", `${Math.min(rect.width, rect.height) / 2}px`);
  root.style.setProperty("--theme-reveal-to", `${Math.ceil(cover)}px`);
  root.classList.add(THEME_REVEAL_CLASS);

  const transition = doc.startViewTransition(apply);
  activeReveal = transition;
  const cleanup = () => {
    if (activeReveal !== transition) return;
    activeReveal = undefined;
    root.classList.remove(THEME_REVEAL_CLASS);
    for (const property of REVEAL_PROPERTIES) root.style.removeProperty(property);
  };
  void transition.ready.catch((error: unknown) => {
    if (!(error instanceof DOMException && error.name === "AbortError")) throw error;
  });
  void transition.finished.then(cleanup, cleanup);
}

const pendingCleanups = new WeakMap<HTMLElement, () => void>();

export function runWithoutThemeTransitions(
  apply: () => void,
  root: HTMLElement = document.documentElement,
): void {
  const doc = root.ownerDocument;
  const win = doc?.defaultView;
  if (!doc || !win) {
    apply();
    return;
  }

  pendingCleanups.get(root)?.();
  root.classList.add(THEME_SWITCHING_CLASS);

  try {
    apply();
    void win.getComputedStyle(doc.body ?? root).opacity;
  } finally {
    let raf1 = 0;
    let raf2 = 0;
    let timer = 0;
    let settled = false;

    const cancel = () => {
      if (raf1 && typeof win.cancelAnimationFrame === "function") win.cancelAnimationFrame(raf1);
      if (raf2 && typeof win.cancelAnimationFrame === "function") win.cancelAnimationFrame(raf2);
      if (timer) win.clearTimeout(timer);
      raf1 = 0;
      raf2 = 0;
      timer = 0;
      if (pendingCleanups.get(root) === cancel) pendingCleanups.delete(root);
    };

    const finish = () => {
      if (settled) return;
      settled = true;
      cancel();
      void win.getComputedStyle(doc.body ?? root).opacity;
      root.classList.remove(THEME_SWITCHING_CLASS);
    };

    pendingCleanups.set(root, cancel);

    if (doc.visibilityState === "hidden" || typeof win.requestAnimationFrame !== "function") {
      timer = win.setTimeout(finish, 0);
    } else {
      raf1 = win.requestAnimationFrame(() => {
        raf1 = 0;
        raf2 = win.requestAnimationFrame(() => {
          raf2 = 0;
          finish();
        });
      });
      timer = win.setTimeout(finish, 250);
    }
  }
}
