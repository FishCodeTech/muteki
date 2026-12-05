import { resolveEaseOutWaapi } from "@muteki/ui";

export interface DragGhost {
  move: (x: number, y: number) => void;
  setBadge: (label: string | null) => void;
  drop: () => void;
  dropInto: (rect: { left: number; top: number; width: number; height: number } | null) => void;
  cancel: () => void;
}

const GHOST_MAX_HEIGHT = 216;
const GHOST_CLASS = [
  "pointer-events-none fixed left-0 top-0 z-(--z-tooltip) overflow-hidden rounded-[10px]",
  "bg-cx-overlay/90 shadow-cx-pop backdrop-blur-md",
].join(" ");

function portalHost(): HTMLElement {
  let layer = document.getElementById("cx-portal-root");
  if (!layer) {
    layer = document.createElement("div");
    layer.id = "cx-portal-root";
    layer.className = "cx-portal";
    document.body.appendChild(layer);
  }
  return layer;
}

function scrub(root: HTMLElement): void {
  for (const node of [root, ...Array.from(root.querySelectorAll<HTMLElement>("*"))]) {
    for (const name of node.getAttributeNames()) {
      if (
        name === "id" || name === "tabindex" || name === "data-menu-open"
        || name.startsWith("aria-") || name.startsWith("data-sidebar") || name.startsWith("data-cx-")
      ) {
        node.removeAttribute(name);
      }
    }
  }
}

export function createDragGhost(source: HTMLElement, pointerX: number, pointerY: number, reduced: boolean): DragGhost {
  const rect = source.getBoundingClientRect();
  const offsetX = pointerX - rect.left;
  const offsetY = pointerY - rect.top;

  const clone = source.cloneNode(true) as HTMLElement;
  scrub(clone);
  clone.style.opacity = "1";
  clone.style.transform = "none";

  const ghost = document.createElement("div");
  ghost.className = GHOST_CLASS;
  ghost.setAttribute("aria-hidden", "true");
  ghost.inert = true;
  ghost.style.width = `${rect.width}px`;
  ghost.style.maxHeight = `${GHOST_MAX_HEIGHT}px`;
  ghost.style.willChange = "transform";
  if (rect.height > GHOST_MAX_HEIGHT) {
    const mask = `linear-gradient(to bottom, #000 calc(100% - 48px), transparent)`;
    ghost.style.maskImage = mask;
    ghost.style.webkitMaskImage = mask;
  }
  ghost.appendChild(clone);

  let x = rect.left;
  let y = rect.top;
  const place = () => { ghost.style.transform = `translate3d(${x}px, ${y}px, 0)`; };
  place();
  portalHost().appendChild(ghost);
  if (!reduced) {
    ghost.animate(
      [{ opacity: 0.6, scale: "0.98" }, { opacity: 1, scale: "1.02" }],
      { duration: 140, easing: resolveEaseOutWaapi(), fill: "forwards" },
    );
  }

  let finished = false;
  const remove = () => ghost.remove();
  const finish = (keyframes: Keyframe[], duration: number) => {
    if (finished) return;
    finished = true;
    if (reduced) {
      remove();
      return;
    }
    ghost.getAnimations().forEach((animation) => animation.cancel());
    const animation = ghost.animate(keyframes, { duration, easing: resolveEaseOutWaapi(), fill: "forwards" });
    animation.onfinish = remove;
    animation.oncancel = remove;
    window.setTimeout(remove, duration + 100);
  };

  let badgeEl: HTMLSpanElement | null = null;
  let lastBadge: string | null = null;
  const ghostHeight = Math.min(rect.height, GHOST_MAX_HEIGHT);

  return {
    move: (nextX, nextY) => {
      if (finished) return;
      x = nextX - offsetX;
      y = nextY - offsetY;
      place();
    },
    setBadge: (label) => {
      if (finished || label === lastBadge) return;
      lastBadge = label;
      if (!label) {
        if (badgeEl) {
          badgeEl.style.opacity = "0";
          badgeEl.textContent = "";
        }
        return;
      }
      if (!badgeEl) {
        badgeEl = document.createElement("span");
        badgeEl.className = [
          "pointer-events-none absolute right-2 top-1/2 -translate-y-1/2 rounded-md",
          "bg-cx-elevated/95 px-1.5 py-0.5 text-cx-2xs font-medium text-cx-accent",
          "ring-1 ring-cx-accent/45 whitespace-nowrap transition-opacity duration-100",
        ].join(" ");
        ghost.appendChild(badgeEl);
      }
      badgeEl.textContent = label;
      badgeEl.style.opacity = "1";
    },
    drop: () => finish([{ opacity: 1, scale: "1.02" }, { opacity: 0, scale: "1" }], 120),
    dropInto: (targetRect) => {
      if (!targetRect || reduced) {
        finish([{ opacity: 1, scale: "1.02" }, { opacity: 0, scale: "1" }], 120);
        return;
      }
      const tx = targetRect.left + targetRect.width / 2 - rect.width / 2;
      const ty = targetRect.top + targetRect.height / 2 - ghostHeight / 2;
      finish([
        { transform: `translate3d(${x}px, ${y}px, 0)`, scale: "1.02", opacity: 1 },
        { transform: `translate3d(${tx}px, ${ty}px, 0)`, scale: "0.94", opacity: 0 },
      ], 180);
    },
    cancel: () => {
      const home = source.isConnected ? source.getBoundingClientRect() : null;
      if (!home) {
        finish([{ opacity: 1 }, { opacity: 0 }], 100);
        return;
      }
      finish([
        { transform: `translate3d(${x}px, ${y}px, 0)`, scale: "1.02", opacity: 1 },
        { transform: `translate3d(${home.left}px, ${home.top}px, 0)`, scale: "1", opacity: 0.35 },
      ], 180);
    },
  };
}
