import type { Image, Parent, Root, RootContent, Text } from "mdast";
import type { Point, Position } from "unist";
import type { Plugin } from "@muteki/ui/engines/markdown";

const SPACED_LOCAL_IMAGE = /!\[([^\[\]\n]*)\]\(((?:\/|~\/|file:\/\/)[^()<>\n]* [^()<>\n]*?)\)/g;

function pointAt(lineStarts: number[], offset: number): Point {
  let low = 0;
  let high = lineStarts.length - 1;
  while (low < high) {
    const mid = (low + high + 1) >> 1;
    if (lineStarts[mid] <= offset) low = mid;
    else high = mid - 1;
  }
  return { line: low + 1, column: offset - lineStarts[low] + 1, offset };
}

export const remarkSpacedImagePaths: Plugin<[], Root> = () => (tree, file) => {
  const source = String(file.value);
  let lineStarts: number[] | undefined;
  const positionOf = (start: number, end: number): Position => {
    if (!lineStarts) {
      lineStarts = [0];
      for (let index = 0; index < source.length; index++) if (source.charCodeAt(index) === 10) lineStarts.push(index + 1);
    }
    return { start: pointAt(lineStarts, start), end: pointAt(lineStarts, end) };
  };
  const split = (node: Text): RootContent[] | null => {
    const value = node.value;
    if (!value.includes("](")) return null;
    const matches = [...value.matchAll(SPACED_LOCAL_IMAGE)];
    if (!matches.length) return null;
    const base = node.position?.start.offset;
    const end = node.position?.end.offset;
    const mapped = base !== undefined && end !== undefined && source.slice(base, end) === value;
    const at = (from: number, to: number) => (mapped ? { position: positionOf(base + from, base + to) } : {});
    const out: RootContent[] = [];
    let cursor = 0;
    for (const match of matches) {
      const start = match.index;
      const stop = start + match[0].length;
      if (start > cursor) out.push({ type: "text", value: value.slice(cursor, start), ...at(cursor, start) });
      const url = match[2].trim();
      out.push({ type: "image", url, alt: match[1], title: null, ...at(start, stop) } satisfies Image);
      cursor = stop;
    }
    if (cursor < value.length) out.push({ type: "text", value: value.slice(cursor), ...at(cursor, value.length) });
    return out;
  };
  const walk = (parent: Parent) => {
    if (!parent.children.some((child) => child.type === "text" || "children" in child)) return;
    const next: RootContent[] = [];
    for (const child of parent.children) {
      if (child.type === "text") {
        const parts = split(child);
        if (parts) {
          next.push(...parts);
          continue;
        }
      } else if ("children" in child && child.type !== "link" && child.type !== "linkReference") {
        walk(child);
      }
      next.push(child);
    }
    parent.children = next;
  };
  walk(tree);
};
