type Point = { x: number; y: number };
type Bounds = Pick<DOMRect, "left" | "right" | "top" | "bottom">;

function movesTowardPopup(from: Point, to: Point, rect: Bounds): boolean {
  let enter = 1;
  let exit = Infinity;
  for (const [origin, delta, low, high] of [
    [from.x, to.x - from.x, rect.left, rect.right],
    [from.y, to.y - from.y, rect.top, rect.bottom],
  ]) {
    if (delta === 0) {
      if (origin < low || origin > high) return false;
    } else {
      const a = (low - origin) / delta;
      const b = (high - origin) / delta;
      enter = Math.max(enter, Math.min(a, b));
      exit = Math.min(exit, Math.max(a, b));
    }
  }
  return enter <= exit;
}

export function nextMenuAim(from: Point, sample: Point, rect: Bounds): Point | null {
  if (movesTowardPopup(from, sample, rect)) return sample;

  let closest: Point | null = null;
  const pixelDiagonalSquared = 2;
  let distanceSquared = pixelDiagonalSquared;
  for (const x of [rect.left, rect.right]) {
    for (const y of [rect.top, rect.bottom]) {
      const dx = x - from.x;
      const dy = y - from.y;
      const lengthSquared = dx * dx + dy * dy;
      if (!lengthSquared) continue;
      const fraction = ((sample.x - from.x) * dx + (sample.y - from.y) * dy) / lengthSquared;
      const t = Math.min(1, Math.max(0, fraction));
      const point = { x: from.x + dx * t, y: from.y + dy * t };
      const error = (sample.x - point.x) ** 2 + (sample.y - point.y) ** 2;
      if (error <= distanceSquared) {
        closest = point;
        distanceSquared = error;
      }
    }
  }
  return closest;
}

export interface MenuBranch {
  depth: number;
  trigger: { current: HTMLElement | null };
  panel: { current: HTMLElement | null };
  setOpen: (open: boolean) => void;
}

export class MenuPointer {
  private path: { branch: MenuBranch; fromPanel: boolean }[] = [];
  private previous?: Point;
  private deferred?: PointerEvent;
  private activateOnRest?: () => void;
  private timer?: number;

  open(branch: MenuBranch) {
    if (this.path[branch.depth]?.branch === branch) return;
    this.trim(branch.depth);
    if (!this.path.length) {
      document.addEventListener("pointermove", this.move, true);
      document.addEventListener("pointerdown", this.interrupt, true);
      document.addEventListener("keydown", this.interrupt, true);
      document.addEventListener("pointerout", this.leaveWindow);
      window.addEventListener("blur", this.reset);
    }
    this.path.push({ branch, fromPanel: false });
    branch.setOpen(true);
  }

  close(branch: MenuBranch) {
    if (this.path[branch.depth]?.branch === branch) this.trim(branch.depth);
  }

  private trim(depth: number) {
    if (depth >= this.path.length) return;
    this.cancel();
    for (const { branch } of this.path.splice(depth).reverse()) branch.setOpen(false);
    if (!this.path.length) {
      document.removeEventListener("pointermove", this.move, true);
      document.removeEventListener("pointerdown", this.interrupt, true);
      document.removeEventListener("keydown", this.interrupt, true);
      document.removeEventListener("pointerout", this.leaveWindow);
      window.removeEventListener("blur", this.reset);
    }
  }

  private interrupt = () => { this.cancel(); this.previous = undefined; };
  private reset = () => { this.trim(0); this.previous = undefined; };
  private leaveWindow = (event: PointerEvent) => {
    if (event.pointerType === "mouse" && !event.relatedTarget) this.reset();
  };

  private cancel = () => {
    window.clearTimeout(this.timer);
    this.deferred = undefined;
    this.activateOnRest = undefined;
  };

  focus(target: Element) {
    const depth = this.path.findLastIndex(({ branch }) =>
      branch.panel.current?.contains(target) || branch.trigger.current?.contains(target));
    this.trim(depth + 1);
  }

  hover(event: PointerEvent, item: HTMLElement, open?: () => void) {
    if (event.pointerType !== "mouse" || event.buttons) return;
    const activate = () => {
      item.focus({ preventScroll: true });
      open?.();
    };
    if (event === this.deferred) {
      this.activateOnRest = () => {
        const hit = document.elementFromPoint(event.clientX, event.clientY);
        if (hit && item.contains(hit)) activate();
      };
    } else {
      this.previous = { x: event.clientX, y: event.clientY };
      activate();
    }
  }

  private move = (event: PointerEvent) => {
    if (event.pointerType !== "mouse" || event.buttons || !(event.target instanceof Node)) return;
    const from = this.previous;
    const to = { x: event.clientX, y: event.clientY };
    this.previous = to;
    this.cancel();
    for (let i = this.path.length - 1; i >= 0; i--) {
      const entry = this.path[i];
      const { panel, trigger } = entry.branch;
      if (panel.current?.contains(event.target)) { entry.fromPanel = true; return; }
      if (trigger.current?.contains(event.target)) { entry.fromPanel = false; return; }
      const destination = entry.fromPanel ? trigger.current : panel.current;
      const aim = from && destination && nextMenuAim(from, to, destination.getBoundingClientRect());
      if (aim) {
        this.previous = aim;
        this.deferred = event;
        this.timer = window.setTimeout(() => {
          const activate = this.activateOnRest;
          const target = document.elementFromPoint(to.x, to.y);
          if (target) this.focus(target);
          else this.reset();
          activate?.();
        }, 50);
        return;
      }
      this.trim(i);
    }
  };
}
