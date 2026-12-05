export type Hole = { x: number; y: number; width: number; height: number; radius: number };
export type BoxRect = { left: number; top: number; right: number; bottom: number };

export function sameHoles(a: Hole[], b: Hole[]): boolean {
  if (a.length !== b.length) return false;
  for (let i = 0; i < a.length; i += 1) {
    const x = a[i], y = b[i];
    if (x.x !== y.x || x.y !== y.y || x.width !== y.width || x.height !== y.height || x.radius !== y.radius) return false;
  }
  return true;
}

export function intersects(a: Hole, b: Hole): boolean {
  return a.x < b.x + b.width && b.x < a.x + a.width && a.y < b.y + b.height && b.y < a.y + a.height;
}

export function subtract(a: Hole, b: Hole): Hole[] {
  if (!intersects(a, b)) return [a];
  const out: Hole[] = [];
  const top = Math.max(a.y, b.y), bottom = Math.min(a.y + a.height, b.y + b.height);
  if (b.y > a.y) out.push({ x: a.x, y: a.y, width: a.width, height: b.y - a.y, radius: 0 });
  if (b.y + b.height < a.y + a.height) out.push({ x: a.x, y: bottom, width: a.width, height: a.y + a.height - bottom, radius: 0 });
  if (b.x > a.x) out.push({ x: a.x, y: top, width: b.x - a.x, height: bottom - top, radius: 0 });
  if (b.x + b.width < a.x + a.width) out.push({ x: b.x + b.width, y: top, width: a.x + a.width - b.x - b.width, height: bottom - top, radius: 0 });
  return out;
}

export function disjoint(holes: Hole[]): Hole[] {
  const out: Hole[] = [];
  for (const hole of holes) {
    const overlapping = holes.some((other) => other !== hole && intersects(hole, other));
    let pieces = [overlapping ? { ...hole, radius: 0 } : hole];
    for (const placed of out) pieces = pieces.flatMap((piece) => subtract(piece, placed));
    out.push(...pieces);
  }
  return out;
}

export function intersectBoxes(a: BoxRect, b: BoxRect): BoxRect | null {
  const left = Math.max(a.left, b.left);
  const top = Math.max(a.top, b.top);
  const right = Math.min(a.right, b.right);
  const bottom = Math.min(a.bottom, b.bottom);
  if (right - left < 1 || bottom - top < 1) return null;
  return { left, top, right, bottom };
}

export function isFullyCoveredByHoles(
  area: { left: number; top: number; width: number; height: number },
  holes: Hole[],
): boolean {
  let remaining: Hole[] = [{ x: area.left, y: area.top, width: area.width, height: area.height, radius: 0 }];
  for (const hole of holes) {
    remaining = remaining.flatMap((piece) => subtract(piece, hole));
    if (!remaining.length) return true;
  }
  return remaining.every((piece) => piece.width < 0.5 || piece.height < 0.5);
}
