# Muteki Icon System (`ICONS.md`)

## Origin

Pure hollow outline (`fill="none"`, zero duotone tint) icon set for Muteki's web and macOS desktop workbench. Geometry, spacing, and crispness follow [coolicons.cool](https://coolicons.cool/) Line style (Regular–Round hybrid), infused with Muteki's refined 二次元 (anime / kawaii-tech) personality and calibrated to PingFang SC 430 / Inter labels where icons predominantly render at 12–16px.

## Rules

- **Canvas:** `viewBox="0 0 24 24"`, live area `18 × 18` (`3..21`, padding `3`). Optical overshoot up to `2.5..21.5` is reserved strictly for sharp diagonal points (pushpin tip, star points, paper plane nose, sparkle tips).
- **Keyshapes:**
  - Circle: `r = 8.5` (`3.5..20.5`, optical diameter `17`)
  - Square: `16 × 16` (`4..20`)
  - Panel / landscape container: `17 × 16` (`3.5..20.5` × `4..20`) or `18 × 14` (`3..21` × `5..19`)
  - Portrait document: `14 × 18` (`5..19` × `3..21`)
- **View:** Straight-on orthographic (isometric only on `package` and `layers`).
- **Construction:** Pure hollow stroked paths (`fill="none"`, `stroke="currentColor"`). Never add a duotone fill or tinted silhouette `<g>` layer. Active/selected solid twins (`star-filled`, `square-filled`, `bolt-filled`, `dot-filled`) wrap solid geometry in `<g fill="currentColor">`.
- **Weight:** Uniform `stroke-width="1.8"` (`0.075W`). Never override `stroke-width` in CSS or props.
- **Ends and corners:** `stroke-linecap="round"`, `stroke-linejoin="round"`. Outer container corners `r = 2.5` (folders `2.3`, cards/panels `2.5`, cat-ear bottom `2.8`); medium/tab corners `r = 1.4–1.6`; small/inner corners `r = 1.0`.
- **Line quality:** Exact mathematical geometry (arcs, cubic/quadratic Beziers, rounded polygons). No hand-drawn jitter.
- **Tones and layers:** Single-tone `currentColor` only. Zero opacity layers, masks, clipPaths, or filters.
- **Negative space:** Minimum `2` viewBox units between adjacent parallel strokes so counters stay open at 14–16px. Slash variants (`pin-off`, `eye-off`, `strikethrough`) break the underlying contour cleanly around the crossing bar.
- **Detail and proportion:** Clean, breathable interior counters; optical dot marks (`more`, `more-vertical`, `grip-vertical`, `list`, exclamation/question dots) use `0.01`-length `<line>` strokes (`x2 = x1 + 0.01`) so `stroke-linecap="round"` renders crisp solid dots without pinholes.
- **Modifiers:** Centered inside containers (`file-plus`, `file-minus`, `file-code`, `folder-plus`) or bottom-right with a clean contour break (`file-search`).
- **Signature (二次元):**
  - Hollow cat-ear silhouettes on character/agent containers (`bot`, `terminal`, `user`)
  - Sweeping 4-point concave anime sparkles (`✦`) on `sparkles` and `shield`
  - Soft-pointed 5-point anime star (`star`), heraldic crest `shield`, flowing `flag`, rolled `scroll`, and open grimoire `book-open`

## Sizes

Rendered sizes in `Icon.tsx`: `12 | 14 | 16 | 20 | 24` (most UI usages are 12px and 14px). All icons draw on the `24 × 24` canvas at `stroke-width="1.8"`. Minimum gaps are tested at `14px` and `16px`.

Icons with simplified `@16` optical variants (automatically selected when `size <= 16`):
- `brain@16`, `chart-no-axes-combined@16`, `cpu@16`, `database@16`, `gear@16`, `keyboard@16`, `shield@16`, `sun@16`, `table@16`, `target@16`.

## Shared Parts

- **Document (`5..19` × `3.5..20.5`):**
  - Outline: `M14 3.5 H7.2 A2.2 2.2 0 0 0 5 5.7 V18.3 A2.2 2.2 0 0 0 7.2 20.5 H16.8 A2.2 2.2 0 0 0 19 18.3 V8.5 Z`
  - Fold: `M14 3.5 V7 A1.5 1.5 0 0 0 15.5 8.5 H19`
- **Folder (`3.5..20.5` × `5.2..18.8`):** `roundedPoly([[3.5,5.2],[9.2,5.2],[11.2,7.5],[20.5,7.5],[20.5,18.8],[3.5,18.8]], [2.3,1.4,1.4,2.3,2.3,2.3])`
- **Panel (`3.5..20.5` × `4..20`):** `<rect x="3.5" y="4" width="17" height="16" rx="2.5"/>`
- **Shield crest:** `M12 3.2 C14.6 4.4 17 4.9 18.8 5.2 C19.4 5.3 19.8 5.8 19.8 6.4 V11.2 C19.8 15.8 16.5 19.1 12.6 20.8 C12.2 21 11.8 21 11.4 20.8 C7.5 19.1 4.2 15.8 4.2 11.2 V6.4 C4.2 5.8 4.6 5.3 5.2 5.2 C7 4.9 9.4 4.4 12 3.2 Z`
- **Magnifier lens:** `<circle cx="10.8" cy="10.8" r="6.6"/>` + `<line x1="15.6" y1="15.6" x2="20" y2="20"/>`
- **Git node:** `<circle r="2.3"/>` (commit uses `r="3.2"`).
- **4-point anime sparkle (`sparkle4(cx, cy, R)`):** concave quadratic curves pulling `k = 0.24 * R` toward center.

## Pipeline

SVG files in `packages/muteki-ui/src/icons/set/*.svg` are the single source of truth, compiled by `node scripts/build_icons.mjs` into `packages/muteki-ui/src/icons/glyphs.generated.ts`.

```js
const STROKE = 1.8;
function buildSvg(nodes, solid = false) {
  const inner = solid ? `<g fill="currentColor">${nodes.join('')}</g>` : nodes.join('');
  return `<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="${STROKE}" stroke-linecap="round" stroke-linejoin="round">${inner}</svg>\n`;
}
```

## Decisions

- **No duotone tint:** Switched from duotone (`opacity="0.3"` fill layer) to pure hollow outline to maximize crispness at 12–16px and align with Coolicons' clean line clarity.
- **Real metaphors over misnamed shapes:** `pin` / `pin-off` depict a 45° pushpin/thumbtack (not a map location pin); `brain` / `brain@16` depict an anatomical-geometric two-hemisphere brain with open cerebral sulci; `wrench` depicts a 45° open-end wrench; `compass` depicts a 4-point diamond needle.
- **Formatting letterforms:** `bold`, `italic`, `heading`, `strikethrough`, `list-ordered` keep letterforms/digits because the glyph itself is the metaphor.
- **Solid active twins:** `star`, `square` (`stop`), `zap`, and `dot` keep solid twins (`filled.json`) for active/favorited/fast/stop states.
- **No `set/source/` mirror:** Legacy pre-compile duotone sources in `set/source/` were removed so `set/*.svg` is the sole authoritative vector source.

## Neighbors

Render every new or edited icon beside: `folder`, `pin`, `brain`, `bot`.
