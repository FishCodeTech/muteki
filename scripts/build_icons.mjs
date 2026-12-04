#!/usr/bin/env node
import { readFileSync, writeFileSync, existsSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { dirname, join } from 'node:path';

const ROOT = join(dirname(fileURLToPath(import.meta.url)), '..');
const SET = join(ROOT, 'packages/muteki-ui/src/icons/set');
const OUT = join(ROOT, 'packages/muteki-ui/src/icons/glyphs.generated.ts');
const checkMode = process.argv.includes('--check');

function fail(msg) {
  console.error(`build_icons: ${msg}`);
  process.exit(1);
}

const registry = JSON.parse(readFileSync(join(SET, 'registry.json'), 'utf8'));
const filledMap = JSON.parse(readFileSync(join(SET, 'filled.json'), 'utf8'));
const iconNamesSrc = readFileSync(join(ROOT, 'packages/muteki-ui/src/icons/iconNames.ts'), 'utf8');
const validNames = new Set([...iconNamesSrc.matchAll(/^\s*\|\s*"(\w+)"/gm)].map((m) => m[1]));
for (const m of iconNamesSrc.matchAll(/"(\w+)"/g)) validNames.add(m[1]);

const strokeMatch = readFileSync(join(ROOT, 'icons.yaml'), 'utf8').match(/^\s*stroke:\s*([\d.]+)/m);
if (!strokeMatch) fail('icons.yaml has no dna.stroke');
const ICON_STROKE_WIDTH = Number(strokeMatch[1]);

const TAGS = new Set(['path', 'circle', 'rect', 'line', 'polyline', 'polygon', 'ellipse']);
const SVG_ATTRS = new Set(['xmlns', 'width', 'height', 'viewBox', 'fill', 'stroke', 'stroke-width', 'stroke-linecap', 'stroke-linejoin']);

function parseGlyph(file) {
  const svg = readFileSync(file, 'utf8').trim();
  const open = svg.match(/^<svg([^>]*)>/);
  if (!svg.endsWith('</svg>') || !open) fail(`${file}: not a plain svg`);
  for (const a of open[1].matchAll(/\s([a-zA-Z-]+)="([^"]*)"/g)) {
    if (!SVG_ATTRS.has(a[1])) fail(`${file}: unexpected <svg> attribute ${a[1]}`);
    if (a[1] === 'stroke-width' && Number(a[2]) !== ICON_STROKE_WIDTH) {
      fail(`${file}: stroke-width ${a[2]} differs from ${ICON_STROKE_WIDTH}`);
    }
  }
  let inner = svg.slice(open[0].length, -'</svg>'.length).trim();
  let solid = false;
  const g = inner.match(/^<g fill="currentColor">(.*)<\/g>$/s);
  if (g) { solid = true; inner = g[1].trim(); }
  if (inner.includes('<g')) fail(`${file}: unsupported <g> wrapper (duotone tint layers are forbidden)`);
  if (inner.includes('<mask') || inner.includes('mask=')) fail(`${file}: mask not supported`);
  const nodes = parseNodes(file, inner);
  return { nodes, solid };
}

function parseNodes(file, inner) {
  const nodes = [];
  const re = /<(path|circle|rect|line|polyline|polygon|ellipse)((?:\s+[a-zA-Z0-9-]+="[^"]*")*)\s*\/>/g;
  let rest = inner;
  for (const m of inner.matchAll(re)) {
    const tag = m[1];
    if (!TAGS.has(tag)) fail(`${file}: unknown element <${tag}>`);
    const attrs = {};
    for (const a of m[2].matchAll(/\s([a-zA-Z0-9-]+)="([^"]*)"/g)) attrs[a[1]] = a[2];
    for (const k of Object.keys(attrs)) {
      const ok = (tag === 'path' && k === 'd') || (tag === 'circle' && ['cx', 'cy', 'r'].includes(k))
        || (tag === 'ellipse' && ['cx', 'cy', 'rx', 'ry'].includes(k)) || (tag === 'rect' && ['x', 'y', 'width', 'height', 'rx', 'ry'].includes(k))
        || (tag === 'line' && ['x1', 'y1', 'x2', 'y2'].includes(k)) || ((tag === 'polyline' || tag === 'polygon') && k === 'points');
      if (!ok) fail(`${file}: unexpected attribute ${k} on <${tag}>`);
    }
    rest = rest.replace(m[0], '');
    let dot = false;
    if (tag === 'line' && Math.abs(Number(attrs.x2) - Number(attrs.x1)) <= 0.02 && Math.abs(Number(attrs.y2) - Number(attrs.y1)) <= 0.02) {
      dot = true;
    }
    if (tag === 'path' && /^M\s*[\d.\s,]+[hv]\s?0?\.?0?\d?$/i.test(attrs.d.trim())) dot = true;
    nodes.push(dot ? [tag, attrs, true] : [tag, attrs]);
  }
  if (rest.trim()) fail(`${file}: unparsed content: ${rest.trim().slice(0, 80)}`);
  if (!nodes.length) fail(`${file}: no nodes`);
  return nodes;
}

function glyphFor(source) {
  const file = join(SET, `${source}.svg`);
  if (!existsSync(file)) fail(`missing built svg for source ${source}`);
  return parseGlyph(file);
}

function emitNodes(list) {
  return `[${list.map(([tag, attrs, dot]) => {
    const entries = Object.entries(attrs).map(([k, v]) => `${JSON.stringify(k)}:${JSON.stringify(v)}`).join(',');
    return `[${JSON.stringify(tag)},{${entries}}${dot ? ',true' : ''}]`;
  }).join(',')}]`;
}

function emitGlyph(g) {
  return `{nodes:${emitNodes(g.nodes)}${g.solid ? ',solid:true' : ''}}`;
}

const entries = [];
const seen = new Set();
for (const [name, source] of Object.entries(registry)) {
  if (!validNames.has(name)) fail(`registry key "${name}" not in iconNames.ts`);
  seen.add(name);
  const parts = [`base:${emitGlyph(glyphFor(source))}`];
  if (existsSync(join(SET, `${source}@16.svg`))) parts.push(`small:${emitGlyph(glyphFor(source + '@16'))}`);
  const twin = filledMap[source];
  if (twin) {
    if (!existsSync(join(SET, `${twin}.svg`))) fail(`filled twin ${twin} for ${source} has no built svg`);
    parts.push(`filled:${emitGlyph(glyphFor(twin))}`);
  }
  entries.push(`${JSON.stringify(name)}:{${parts.join(',')}}`);
}
for (const n of validNames) {
  if (n === 'IconName') continue;
  if (!seen.has(n) && iconNamesSrc.includes(`"${n}"`) && !/^[A-Z]/.test(n)) {
    fail(`iconNames.ts member "${n}" missing from registry.json`);
  }
}

const body = `import type { IconName } from "./iconNames";
export type GlyphTag = "path" | "circle" | "rect" | "line" | "polyline" | "polygon" | "ellipse";
export type GlyphNode = readonly [tag: GlyphTag, attrs: Readonly<Record<string, string>>, dot?: true];
export interface Glyph { readonly nodes: readonly GlyphNode[]; readonly solid?: true }
export const ICON_STROKE_WIDTH = ${ICON_STROKE_WIDTH};
export interface IconGlyphs { readonly base: Glyph; readonly small?: Glyph; readonly filled?: Glyph }
export const GLYPHS: Readonly<Record<IconName, IconGlyphs>> = {
${entries.join(',\n')}
};
`;

if (checkMode) {
  const cur = existsSync(OUT) ? readFileSync(OUT, 'utf8') : '';
  if (cur !== body) {
    console.error('build_icons: glyphs.generated.ts is out of date — run node scripts/build_icons.mjs');
    process.exit(1);
  }
  console.log('build_icons: glyphs.generated.ts up to date');
} else {
  writeFileSync(OUT, body);
  console.log(`build_icons: wrote ${entries.length} icons → packages/muteki-ui/src/icons/glyphs.generated.ts`);
}
