export interface BoundedTextCacheLimits {
  maxEntries: number;
  maxTotalChars: number;
  maxEntryChars: number;
}

export interface BoundedTextCache<V> {
  get(key: string): V | undefined;
  set(key: string, value: V, chars: number): boolean;
  delete(key: string): boolean;
  clear(): void;
  readonly size: number;
  readonly totalChars: number;
  readonly limits: BoundedTextCacheLimits;
}

export const HAST_CACHE_LIMITS: BoundedTextCacheLimits = {
  maxEntries: 120,
  maxTotalChars: 2_000_000,
  maxEntryChars: 120_000,
};

export function createBoundedTextCache<V>(limits: BoundedTextCacheLimits): BoundedTextCache<V> {
  const entries = new Map<string, { value: V; chars: number }>();
  let totalChars = 0;

  return {
    get(key: string): V | undefined {
      const hit = entries.get(key);
      if (!hit) return undefined;
      entries.delete(key);
      entries.set(key, hit);
      return hit.value;
    },
    set(key: string, value: V, chars: number): boolean {
      const weight = Number.isFinite(chars) && chars > 0 ? Math.trunc(chars) : 0;
      if (weight > limits.maxEntryChars || weight > limits.maxTotalChars || limits.maxEntries <= 0) {
        return false;
      }
      const existing = entries.get(key);
      if (existing) {
        totalChars = Math.max(0, totalChars - existing.chars);
        entries.delete(key);
      }
      while (
        entries.size > 0
        && (entries.size >= limits.maxEntries || totalChars + weight > limits.maxTotalChars)
      ) {
        const oldestKey = entries.keys().next().value;
        if (oldestKey === undefined) break;
        const oldest = entries.get(oldestKey);
        entries.delete(oldestKey);
        if (oldest) totalChars = Math.max(0, totalChars - oldest.chars);
      }
      if (entries.size >= limits.maxEntries || totalChars + weight > limits.maxTotalChars) {
        return false;
      }
      entries.set(key, { value, chars: weight });
      totalChars += weight;
      return true;
    },
    delete(key: string): boolean {
      const existing = entries.get(key);
      if (!existing) return false;
      entries.delete(key);
      totalChars = Math.max(0, totalChars - existing.chars);
      return true;
    },
    clear(): void {
      entries.clear();
      totalChars = 0;
    },
    get size(): number {
      return entries.size;
    },
    get totalChars(): number {
      return totalChars;
    },
    limits,
  };
}
