#!/usr/bin/env node
import fs from 'node:fs';
import { execFileSync } from 'node:child_process';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const root = fileURLToPath(new URL('../', import.meta.url));
const violations = [];

function addViolation(rule, file, line, detail, fix) {
  violations.push({
    rule,
    file: path.relative(root, file),
    line,
    detail,
    fix,
  });
}

function walkFiles(dir, exts, skipDirs = new Set(['node_modules', '.next', '.next-dev', '.next-package', 'target', '.cache', '.git', 'dist', 'output', 'vendor'])) {
  const out = [];
  if (!fs.existsSync(dir)) return out;
  for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
    if (entry.isSymbolicLink()) continue;
    const full = path.join(dir, entry.name);
    if (entry.isDirectory()) {
      if (skipDirs.has(entry.name) || entry.name.startsWith('.next-')) continue;
      out.push(...walkFiles(full, exts, skipDirs));
    } else if (entry.isFile()) {
      if (!exts || exts.some((ext) => entry.name.endsWith(ext))) {
        out.push(full);
      }
    }
  }
  return out;
}

function checkNoPlaywright() {
  const pkgPath = path.join(root, 'apps/frontend/package.json');
  if (fs.existsSync(pkgPath)) {
    const pkg = JSON.parse(fs.readFileSync(pkgPath, 'utf8'));
    for (const section of ['dependencies', 'devDependencies', 'optionalDependencies', 'peerDependencies']) {
      const deps = pkg[section] || {};
      for (const name of Object.keys(deps)) {
        if (name === 'playwright' || name.startsWith('@playwright/') || name.startsWith('playwright-')) {
          addViolation(
            'no-playwright',
            pkgPath,
            1,
            `Forbidden Playwright dependency "${name}" in ${section}.`,
            'Remove Playwright dependency. Web E2E must use kimi-webbridge and Desktop E2E must use cua-driver (see .agents/skills/verify/SKILL.md).',
          );
        }
      }
    }
  }

  const codeFiles = [
    ...walkFiles(path.join(root, 'apps/frontend/app'), ['.ts', '.tsx', '.js', '.mjs', '.cjs']),
    ...walkFiles(path.join(root, 'apps/frontend/components'), ['.ts', '.tsx', '.js', '.mjs', '.cjs']),
    ...walkFiles(path.join(root, 'apps/frontend/lib'), ['.ts', '.tsx', '.js', '.mjs', '.cjs']),
    ...walkFiles(path.join(root, 'packages/muteki-ui/src'), ['.ts', '.tsx', '.js', '.mjs', '.cjs']),
    ...walkFiles(path.join(root, 'scripts'), ['.js', '.mjs', '.cjs', '.ts', '.py', '.sh']),
    ...walkFiles(path.join(root, 'crates/server/src'), ['.rs']),
    ...walkFiles(path.join(root, 'crates/desktop/src'), ['.rs']),
  ];

  const importOrCallRe =
    /(?:\bfrom\s+['"]@?playwright(?:\/[^'"]*)?['"]|\brequire\s*\(\s*['"]@?playwright(?:\/[^'"]*)?['"]\s*\)|\bimport\s*\(\s*['"]@?playwright(?:\/[^'"]*)?['"]\s*\)|npx\s+playwright\b|playwright-cli\b|from\s+playwright\.|import\s+playwright\b)/;

  for (const file of codeFiles) {
    const rel = path.relative(root, file);
    if (rel === 'scripts/lint_rules.mjs') continue;
    if (rel === 'scripts/verify_worker_image.sh') continue;
    const lines = fs.readFileSync(file, 'utf8').split(/\r?\n/);
    lines.forEach((line, idx) => {
      if (importOrCallRe.test(line)) {
        addViolation(
          'no-playwright',
          file,
          idx + 1,
          `Forbidden Playwright usage: ${line.trim()}`,
          'Use kimi-webbridge (http://127.0.0.1:10086) for Web E2E or cua-driver for Desktop E2E.',
        );
      }
    });
  }
}

function checkVerifyAntiCheating() {
  const skipFiles = [
    path.join(root, 'crates/server/src/bin/verify_props.rs'),
    ...walkFiles(path.join(root, 'scripts/verify'), ['.js', '.mjs', '.cjs', '.py', '.sh']),
    ...walkFiles(path.join(root, 'scripts'), ['.py']).filter((f) => path.basename(f).startsWith('verify_')),
  ].filter((f) => fs.existsSync(f));

  const sleepFiles = new Set([
    path.join(root, 'crates/server/src/bin/verify_props.rs'),
    ...walkFiles(path.join(root, 'scripts/verify'), ['.js', '.mjs', '.cjs', '.py', '.sh']),
  ]);

  const skipRe = /(?:#\[ignore\b|\.(?:skip|only)\s*\(|@unittest\.skip|pytest\.mark\.skip)/;
  const longSleepMsRe = /(?:setTimeout|delay)\s*\(\s*(\d[\d_]*)\s*\)/;
  const longSleepSecRe = /(?:time\.sleep|std::thread::sleep.*from_secs|tokio::time::sleep.*from_secs)\s*\(\s*(\d+)\s*\)/;

  for (const file of skipFiles) {
    const checkSleep = sleepFiles.has(file);
    const lines = fs.readFileSync(file, 'utf8').split(/\r?\n/);
    lines.forEach((line, idx) => {
      if (!line.includes('verify-allow-skip:') && skipRe.test(line)) {
        addViolation(
          'no-skipped-or-only-verify',
          file,
          idx + 1,
          `Skipped/focused check marker found: ${line.trim()}`,
          'Fix the root cause or remove the broken check with explanation; never leave #[ignore], .skip(), or .only() in verification suites.',
        );
      }
      if (checkSleep && !line.includes('verify-allow-sleep:')) {
        const msMatch = line.match(longSleepMsRe);
        if (msMatch && Number(msMatch[1].replaceAll('_', '')) >= 5000) {
          addViolation(
            'no-long-bare-sleep-in-verify',
            file,
            idx + 1,
            `Hardcoded sleep >= 5000ms found: ${line.trim()}`,
            'Poll an explicit readiness/state predicate with bounded timeout instead of sleeping >= 5s (or annotate with verify-allow-sleep: <reason>).',
          );
        }
        const secMatch = line.match(longSleepSecRe);
        if (secMatch && Number(secMatch[1]) >= 5) {
          addViolation(
            'no-long-bare-sleep-in-verify',
            file,
            idx + 1,
            `Hardcoded sleep >= 5s found: ${line.trim()}`,
            'Poll an explicit readiness/state predicate with bounded timeout instead of sleeping >= 5s (or annotate with verify-allow-sleep: <reason>).',
          );
        }
      }
    });
  }
}

function checkManifestAndSkill() {
  const manifestPath = path.join(root, 'scripts/verify/manifest.json');
  const skillPath = path.join(root, '.agents/skills/verify/SKILL.md');

  if (!fs.existsSync(manifestPath)) {
    addViolation(
      'verify-manifest-valid',
      manifestPath,
      1,
      'Missing scripts/verify/manifest.json.',
      'Restore scripts/verify/manifest.json on the repository.',
    );
  } else {
    try {
      const manifest = JSON.parse(fs.readFileSync(manifestPath, 'utf8'));
      if (!Array.isArray(manifest.triggers) || manifest.triggers.length === 0) {
        addViolation('verify-manifest-valid', manifestPath, 1, 'manifest.triggers must be a non-empty array.', 'Define diff-triggered verification rules in scripts/verify/manifest.json.');
      }
      if (!Array.isArray(manifest.docs_only_globs) || !Array.isArray(manifest.rules_files)) {
        addViolation('verify-manifest-valid', manifestPath, 1, 'manifest must define docs_only_globs and rules_files arrays.', 'Update scripts/verify/manifest.json schema.');
      }
      for (const trigger of manifest.triggers || []) {
        if (!trigger.id || !Array.isArray(trigger.patterns) || !Array.isArray(trigger.automated) || !Array.isArray(trigger.e2e_tracks)) {
          addViolation('verify-manifest-valid', manifestPath, 1, `Invalid trigger entry: ${JSON.stringify(trigger.id || trigger)}`, 'Each trigger requires id, patterns, automated, and e2e_tracks.');
        }
      }
    } catch (err) {
      addViolation('verify-manifest-valid', manifestPath, 1, `Invalid JSON in manifest.json: ${err.message}`, 'Fix JSON syntax in scripts/verify/manifest.json.');
    }
  }

  if (fs.existsSync(path.join(root, '.agents'))) {
    if (!fs.existsSync(skillPath)) {
      addViolation(
        'verify-manifest-valid',
        skillPath,
        1,
        'Missing project-local skill .agents/skills/verify/SKILL.md.',
        'Create .agents/skills/verify/SKILL.md inside the repository.',
      );
    } else {
      const raw = fs.readFileSync(skillPath, 'utf8');
      if (!raw.startsWith('---\n') || !raw.includes('\nname: verify\n')) {
        addViolation(
          'verify-manifest-valid',
          skillPath,
          1,
          '.agents/skills/verify/SKILL.md must start with YAML frontmatter containing "name: verify".',
          'Add valid YAML frontmatter with name: verify and description.',
        );
      }
    }
  }

  const forbiddenLegacy = /\b(pack:dev|apps\/web\/ui)\b/;
  const docAndVerifyFiles = [
    skillPath,
    ...walkFiles(path.join(root, 'scripts/verify'), ['.js', '.mjs', '.json', '.md']),
  ].filter((f) => fs.existsSync(f));

  for (const file of docAndVerifyFiles) {
    const lines = fs.readFileSync(file, 'utf8').split(/\r?\n/);
    lines.forEach((line, idx) => {
      if (forbiddenLegacy.test(line)) {
        addViolation(
          'no-legacy-electron-commands',
          file,
          idx + 1,
          `Legacy Electron/Python reference found: ${line.trim()}`,
          'Use current Rust/Next commands from docs/development.md (node scripts/dev.mjs, install-macos.mjs, package-web.mjs).',
        );
      }
    });
  }
}

function checkNoHeroUiOrLegacyUi() {
  const bannedPkgs = [
    'react-aria',
    'react-aria-components',
    'tailwind-variants',
    'tw-animate-css',
    'input-otp',
  ];
  const bannedPrefixes = [
    '@heroui/',
    '@react-aria/',
    '@react-stately/',
    '@react-types/',
    '@internationalized/',
    '@radix-ui/',
  ];
  for (const relPkg of ['apps/frontend/package.json', 'packages/muteki-ui/package.json']) {
    const pkgPath = path.join(root, relPkg);
    if (!fs.existsSync(pkgPath)) continue;
    const pkg = JSON.parse(fs.readFileSync(pkgPath, 'utf8'));
    for (const section of ['dependencies', 'devDependencies', 'optionalDependencies', 'peerDependencies']) {
      const deps = pkg[section] || {};
      for (const name of Object.keys(deps)) {
        if (bannedPkgs.includes(name) || bannedPrefixes.some((p) => name.startsWith(p))) {
          addViolation(
            'no-heroui-or-legacy-ui',
            pkgPath,
            1,
            `Forbidden legacy UI dependency "${name}" in ${section}.`,
            'Remove legacy HeroUI/React Aria/Radix dependency; use @muteki/ui built on @ui-sdk/*',
          );
        }
      }
    }
  }

  const mutekiUiFiles = walkFiles(path.join(root, 'packages/muteki-ui/src'), ['.ts', '.tsx']);
  const appCouplingRe = /(?:from\s+['"](?:@\/|apps\/frontend)|import\s*\(\s*['"](?:@\/|apps\/frontend))/;
  for (const file of mutekiUiFiles) {
    const lines = fs.readFileSync(file, 'utf8').split(/\r?\n/);
    lines.forEach((line, idx) => {
      if (appCouplingRe.test(line)) {
        addViolation(
          'no-heroui-or-legacy-ui',
          file,
          idx + 1,
          `@muteki/ui must stay app-agnostic; found app-coupled import: ${line.trim()}`,
          'Move app-specific helpers/adapters to apps/frontend and keep packages/muteki-ui pure.',
        );
      }
    });
  }
}

function splitTopLevel(value) {
  const out = [];
  let depth = 0;
  let cur = '';
  for (const ch of value) {
    if (ch === '(') depth += 1;
    if (ch === ')') depth -= 1;
    if (ch === ',' && depth === 0) {
      out.push(cur.trim());
      cur = '';
    } else {
      cur += ch;
    }
  }
  if (cur.trim()) out.push(cur.trim());
  return out;
}

function checkShadowCardsUseRing() {
  const cssFiles = [
    ...walkFiles(path.join(root, 'apps/frontend/app'), ['.css']),
    ...walkFiles(path.join(root, 'apps/frontend/components'), ['.css']),
    ...walkFiles(path.join(root, 'apps/frontend/styles'), ['.css']),
    ...walkFiles(path.join(root, 'packages/muteki-ui/src'), ['.css']),
  ];
  const sources = cssFiles.map((file) => [file, fs.readFileSync(file, 'utf8').replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, ' '))]);
  const vars = new Map();
  for (const [, src] of sources) {
    for (const m of src.matchAll(/(--[\w-]+)\s*:\s*([^;{}]+)/g)) {
      if (!vars.has(m[1])) vars.set(m[1], m[2].trim());
    }
  }
  const resolve = (value, depth = 0) => (depth > 6 ? value : value.replace(/var\((--[\w-]+)(?:\s*,\s*([^()]*))?\)/g, (m, name, fallback) => {
    if (/^--cx-ring/.test(name) || /^--[\w-]*-ring$/.test(name)) return 'RING';
    if (vars.has(name)) return resolve(vars.get(name), depth + 1);
    return fallback ? resolve(fallback, depth + 1) : m;
  }));
  const colorFn = /(?:rgba?|hsla?|color-mix|oklch|oklab|color)\((?:[^()]|\([^()]*\))*\)/g;
  const layers = (raw) => splitTopLevel(resolve(raw)).filter((layer) => !/\binset\b/.test(layer)).map((layer) => {
    const color = (layer.match(colorFn) || [])[0] || (layer.match(/#[0-9a-f]{3,8}\b|\bRING\b|\bvar\(--[\w-]+\)/i) || [])[0] || '';
    const nums = layer.replace(colorFn, ' ').match(/-?\d*\.?\d+(?:px|rem)?/g)?.map((n) => parseFloat(n)) ?? [];
    const [x = 0, y = 0, blur = 0, spread = 0] = nums;
    return { drop: nums.length >= 2 && (blur > 0 || x !== 0 || y !== 0), hairline: x === 0 && y === 0 && blur === 0 && spread > 0 && spread <= 1, color };
  });
  const opaqueHairline = (color) => /^#(?:[0-9a-f]{3}|[0-9a-f]{6})$/i.test(color) || /^var\(--(?:line|border|cx-border)/.test(color) || /^rgb\([^/]*\)$/.test(color);
  const hairlineBorder = (prop, value) => {
    const v = resolve(value).trim();
    if (/\b(?:none|hidden|transparent)\b/.test(v) || /^0(?:px)?$/.test(v)) return false;
    if (prop === 'border') return /(?:^|\s)1px\b/.test(v) && /\b(?:solid|dashed|dotted)\b/.test(v);
    if (prop === 'border-width') return /^1px$/.test(v);
    return false;
  };
  for (const [file, src] of sources) {
    for (const m of src.matchAll(/([^{}]+)\{([^{}]*)\}/g)) {
      const selector = m[1].trim();
      if (selector.startsWith('@') || /^(?:from|to|\d+%)/.test(selector)) continue;
      const decls = [...m[2].matchAll(/([\w-]+)\s*:\s*([^;]+)/g)].map((d) => [d[1].trim(), d[2].trim()]);
      const shadow = decls.find(([prop]) => prop === 'box-shadow');
      if (!shadow) continue;
      const shadowLayers = layers(shadow[1]);
      if (!shadowLayers.some((l) => l.drop)) continue;
      const line = src.slice(0, m.index + m[0].indexOf('{')).split('\n').length;
      if (decls.some(([prop, value]) => hairlineBorder(prop, value))) {
        addViolation('shadow-card-uses-ring', file, line, `"${selector.replace(/\s+/g, ' ').slice(0, 120)}" combines a 1px border with a drop shadow.`, 'Remove the border and put the edge in the shadow stack as `0 0 0 1px var(--cx-ring)` (tokens such as --shadow-pop and --cx-shadow-pop already include it).');
      }
      const ring = shadowLayers.find((l) => l.hairline && opaqueHairline(l.color));
      if (ring) {
        addViolation('shadow-card-uses-ring', file, line, `"${selector.replace(/\s+/g, ' ').slice(0, 120)}" pairs an opaque 1px ring (${ring.color}) with a drop shadow, which reads as a pale line over the shadow.`, 'Use var(--cx-ring) or var(--cx-ring-strong) so the edge darkens with the shadow.');
      }
    }
  }

  const tsxFiles = [
    ...walkFiles(path.join(root, 'apps/frontend/app'), ['.tsx', '.ts']),
    ...walkFiles(path.join(root, 'apps/frontend/components'), ['.tsx', '.ts']),
    ...walkFiles(path.join(root, 'packages/muteki-ui/src'), ['.tsx', '.ts']),
  ];
  const borderClass = /^(?:[\w-]+:)*border(?:-\[1px\]|-1)?$/;
  const dropShadowClass = /^(?:[\w-]+:)*shadow-(?:cx-(?:xs|sm|md|pop|composer)|xs|sm|md|lg|xl|2xl)$/;
  for (const file of tsxFiles) {
    const lines = fs.readFileSync(file, 'utf8').split(/\r?\n/);
    lines.forEach((text, idx) => {
      for (const literal of text.match(/(["'`])(?:(?!\1).)*\1/g) || []) {
        const tokens = literal.slice(1, -1).split(/\s+/);
        const variants = (t) => t.split(':').slice(0, -1).join(':');
        for (const b of tokens.filter((t) => borderClass.test(t))) {
          const s = tokens.find((t) => dropShadowClass.test(t) && variants(t) === variants(b));
          if (s) {
            addViolation('shadow-card-uses-ring', file, idx + 1, `"${b}" and "${s}" put a border and a drop shadow on the same element.`, 'Drop the border classes; use `ring-1 ring-cx-ring` with the shadow (shadow-cx-pop already includes the ring).');
          }
        }
      }
    });
  }
}
execFileSync('uv', [
  'run', '--no-project', '--python', '3.12',
  '--with-requirements', 'scripts/verify/comments-requirements.txt',
  'python', 'scripts/verify/comments.py',
  ...process.argv.slice(2),
], { cwd: root, stdio: 'inherit' });


function checkNoLucide() {
  const lucideImportRe = /(?:\bfrom\s+['"]lucide-react(?:\/[^'"]*)?['"]|\brequire\s*\(\s*['"]lucide-react|\bimport\s*\(\s*['"]lucide-react)/;
  for (const base of ['apps/frontend', 'packages/muteki-ui']) {
    const pkgPath = path.join(root, base, 'package.json');
    if (fs.existsSync(pkgPath)) {
      const pkg = JSON.parse(fs.readFileSync(pkgPath, 'utf8'));
      for (const section of ['dependencies', 'devDependencies', 'optionalDependencies', 'peerDependencies']) {
        for (const name of Object.keys(pkg[section] || {})) {
          if (name === 'lucide-react') {
            addViolation('no-lucide', pkgPath, 1, `lucide-react in ${section} of ${base}/package.json.`, 'Use <Icon name=… /> from @muteki/ui — the custom icon set lives in packages/muteki-ui/src/icons/set.');
          }
        }
      }
    }
  }
  const codeFiles = [
    ...walkFiles(path.join(root, 'apps/frontend/app'), ['.ts', '.tsx', '.js', '.mjs', '.cjs']),
    ...walkFiles(path.join(root, 'apps/frontend/components'), ['.ts', '.tsx', '.js', '.mjs', '.cjs']),
    ...walkFiles(path.join(root, 'apps/frontend/lib'), ['.ts', '.tsx', '.js', '.mjs', '.cjs']),
    ...walkFiles(path.join(root, 'packages/muteki-ui/src'), ['.ts', '.tsx', '.js', '.mjs', '.cjs']),
  ];
  for (const file of codeFiles) {
    const lines = fs.readFileSync(file, 'utf8').split(/\r?\n/);
    lines.forEach((line, idx) => {
      if (lucideImportRe.test(line)) {
        addViolation('no-lucide', file, idx + 1, 'lucide-react import.', 'Use <Icon name=… /> from @muteki/ui — the custom icon set lives in packages/muteki-ui/src/icons/set.');
      }
    });
  }
}

function checkGlyphsGenerated() {
  try {
    execFileSync(process.execPath, [path.join(root, 'scripts/build_icons.mjs'), '--check'], { cwd: root, stdio: 'pipe' });
  } catch (err) {
    const stderr = err && err.stderr ? String(err.stderr).trim() : '';
    const stdout = err && err.stdout ? String(err.stdout).trim() : '';
    const detail = ['glyphs.generated.ts is out of date with packages/muteki-ui/src/icons/set, or the generator failed.', stderr, stdout].filter(Boolean).join(' — ').slice(0, 600);
    addViolation('glyphs-generated-fresh', path.join(root, 'packages/muteki-ui/src/icons/glyphs.generated.ts'), 1, detail, 'Run node scripts/build_icons.mjs and commit the result.');
  }
}

function parseCssBlocks(source) {
  const text = source.replace(/\/\*[\s\S]*?\*\//g, (m) => m.replace(/[^\n]/g, ' '));
  const blocks = [];
  const stack = [];
  let buf = '';
  let quote = '';
  let line = 1;
  let bufLine = 1;
  for (let i = 0; i < text.length; i += 1) {
    const ch = text[i];
    if (ch === '\n') line += 1;
    if (!buf.trim()) bufLine = line;
    if (quote) {
      buf += ch;
      if (ch === quote && text[i - 1] !== '\\') quote = '';
      continue;
    }
    if (ch === '"' || ch === "'") {
      quote = ch;
      buf += ch;
    } else if (ch === '{') {
      stack.push({ prelude: buf.trim().replace(/\s+/g, ' '), own: '', line: bufLine, parents: stack.map((f) => f.prelude) });
      buf = '';
    } else if (ch === ';') {
      if (stack.length) stack[stack.length - 1].own += `${buf};`;
      buf = '';
    } else if (ch === '}') {
      const frame = stack.pop();
      if (frame) {
        frame.own += buf;
        frame.decls = frame.own.split(';').map((d) => d.trim()).filter(Boolean).map((d) => {
          const at = d.indexOf(':');
          return at < 0 ? null : [d.slice(0, at).trim().toLowerCase(), d.slice(at + 1).trim()];
        }).filter(Boolean);
        blocks.push(frame);
      }
      buf = '';
    } else {
      buf += ch;
    }
  }
  return blocks;
}

function selectorSubjects(selector) {
  return splitTopLevel(selector).map((part) => {
    let depth = 0;
    let cut = 0;
    for (let i = 0; i < part.length; i += 1) {
      const ch = part[i];
      if (ch === '(' || ch === '[') depth += 1;
      else if (ch === ')' || ch === ']') depth -= 1;
      else if (depth === 0 && /[\s>+~]/.test(ch)) cut = i + 1;
    }
    return part.slice(cut).trim();
  });
}

function checkStreamingMotionPreserved() {
  const rule = 'streaming-motion-preserved';
  const cssFiles = [
    ...walkFiles(path.join(root, 'apps/frontend/app'), ['.css']),
    ...walkFiles(path.join(root, 'apps/frontend/components'), ['.css']),
    ...walkFiles(path.join(root, 'apps/frontend/styles'), ['.css']),
    ...walkFiles(path.join(root, 'packages/muteki-ui/src'), ['.css']),
  ];
  const blocks = cssFiles.flatMap((file) => parseCssBlocks(fs.readFileSync(file, 'utf8')).map((block) => ({ ...block, file })));
  const gatedRe = /prefers-reduced-motion\s*:\s*reduce|data-motion\s*=\s*["']?reduce|data-instant|data-page-hidden|data-offscreen|theme-switching|^@media\s+print/;
  const gated = (block) => gatedRe.test(block.prelude) || block.parents.some((p) => gatedRe.test(p));
  const decl = (block, prop) => [...block.decls].reverse().find(([name]) => name === prop)?.[1];
  const keyframes = (name) => blocks.filter((b) => b.prelude === `@keyframes ${name}`);
  const stops = (name) => blocks.filter((b) => b.parents.at(-1) === `@keyframes ${name}`);
  const restoreHint = 'Streaming text motion is a product requirement: keep the word fade + theme-color arrival gradient (.cx-stream-word: cx-word-fade + blur-to-clear cx-row-sharpen over a window of >= 48 recent words, lingering until the fade settles; the newest STREAM_TAIL_WORDS words carry data-tail steps of --cx-tail-color through --cx-arrive-1/2/3), the row blur-to-clear (cx-row-sharpen) and the gradient sweep on ShimmerText (.muteki-text-shimmer). Restore them from b04da6a7 / f38b0378^. Address cost by pausing (html[data-page-hidden], [data-offscreen], reduced motion), never by deleting or replacing the effect.';
  const anchor = (relFile) => path.join(root, relFile);

  const ungatedRules = (match) => blocks.filter((b) => !b.prelude.startsWith('@') && !gated(b) && !b.parents.some((p) => p.startsWith('@keyframes')) && selectorSubjects(b.prelude).some(match));
  const hasClass = (subject, cls) => new RegExp(`\\.${cls}(?![\\w-])`).test(subject);
  const animationMs = (animation, name) => {
    const part = splitTopLevel(animation).find((item) => new RegExp(`(?:^|\\s)${name}(?![\\w-])`).test(item.trim()));
    const time = part && /(?:^|\s)(\d*\.?\d+)(ms|s)(?![\w-])/.exec(part);
    return time ? Number(time[1]) * (time[2] === 's' ? 1000 : 1) : 0;
  };
  const ownerMs = {};
  const protectedTargets = [
    {
      label: '.cx-stream-word',
      match: (s) => hasClass(s, 'cx-stream-word'),
      file: 'apps/frontend/app/styles/chat/timeline.css',
      animations: ['cx-word-fade', 'cx-row-sharpen'],
      blurVar: true,
      minMs: { 'cx-word-fade': 120, 'cx-row-sharpen': 160 },
    },
    {
      label: '.cx-enter[data-fresh]',
      match: (s) => hasClass(s, 'cx-enter') && /\[data-fresh\]/.test(s),
      file: 'apps/frontend/app/styles/chat/timeline.css',
      animations: ['cx-enter', 'cx-row-sharpen'],
      blurVar: true,
    },
    {
      label: '.cx-reveal',
      match: (s) => hasClass(s, 'cx-reveal'),
      file: 'apps/frontend/app/styles/chat/timeline.css',
      animations: ['cx-reveal-open', 'cx-reveal-clarity', 'cx-row-sharpen'],
      blurVar: true,
    },
    {
      label: '.muteki-text-shimmer',
      match: (s) => hasClass(s, 'muteki-text-shimmer') || /\[data-slot=["']?shimmer-text/.test(s),
      file: 'packages/muteki-ui/src/styles.css',
      animations: ['muteki-text-shimmer'],
      gradientText: true,
    },
  ];

  for (const target of protectedTargets) {
    const rules = ungatedRules(target.match);
    const satisfies = (b) => {
      const animation = decl(b, 'animation') || '';
      if (!target.animations.every((name) => new RegExp(`(?:^|[\\s,])${name}(?![\\w-])`).test(animation))) return false;
      if (target.blurVar && !/^[1-9]\d*(?:\.\d+)?px$/.test(decl(b, '--cx-arrival-blur') || '')) return false;
      if (target.minMs && Object.entries(target.minMs).some(([name, min]) => animationMs(animation, name) < min)) return false;
      if (target.gradientText) {
        if (!/\binfinite\b/.test(animation)) return false;
        if (!/linear-gradient\(/.test(decl(b, 'background-image') || decl(b, 'background') || '')) return false;
        if (decl(b, 'background-clip') !== 'text' || decl(b, '-webkit-background-clip') !== 'text') return false;
        if (decl(b, 'color') !== 'transparent') return false;
      }
      return true;
    };
    const owner = rules.find(satisfies);
    if (!owner) {
      addViolation(rule, anchor(target.file), 1, `No ungated ${target.label} rule runs [${target.animations.join(', ')}]${target.blurVar ? ' with a positive --cx-arrival-blur' : ''}${target.gradientText ? ' as a gradient sweep (linear-gradient + background-clip: text + color: transparent, infinite)' : ''}${target.minMs ? ` for at least ${Object.entries(target.minMs).map(([name, min]) => `${name} ${min}ms`).join(', ')}` : ''}.`, restoreHint);
      continue;
    }
    if (target.minMs) for (const name of Object.keys(target.minMs)) ownerMs[name] = animationMs(decl(owner, 'animation') || '', name);
    const watched = ['animation', 'animation-name', 'filter', 'background', 'background-image', 'background-clip', '-webkit-background-clip', 'color', 'opacity'];
    for (const b of rules) {
      if (b === owner) continue;
      const touched = b.decls.filter(([prop]) => watched.includes(prop) || prop.startsWith('animation'));
      const killsAnimation = touched.some(([prop, value]) => (prop === 'animation' || prop === 'animation-name') && !target.animations.every((name) => value.includes(name)));
      const killsGradient = target.gradientText && touched.some(([prop, value]) => ((prop === 'background' || prop === 'background-image') && !/linear-gradient\(/.test(value)) || (/background-clip$/.test(prop) && value !== 'text') || (prop === 'color' && value !== 'transparent'));
      if (killsAnimation || killsGradient) {
        addViolation(rule, b.file, b.line, `"${b.prelude.slice(0, 120)}" overrides the protected ${target.label} streaming motion outside a reduced-motion / page-hidden / offscreen gate.`, restoreHint);
      }
    }
  }

  const requireKeyframes = (name, file, test, what) => {
    const found = keyframes(name);
    if (!found.length) {
      addViolation(rule, anchor(file), 1, `Missing @keyframes ${name}.`, restoreHint);
      return;
    }
    if (!test(stops(name))) {
      addViolation(rule, found[0].file, found[0].line, `@keyframes ${name} no longer ${what}.`, restoreHint);
    }
  };
  requireKeyframes('cx-word-fade', 'apps/frontend/app/styles/chat/timeline.css', (s) => s.some((b) => decl(b, 'opacity') === '0'), 'fades words in from opacity 0');
  const tailBlocks = ungatedRules((s) => hasClass(s, 'cx-stream-word') && /\[data-tail/.test(s));
  if (!tailBlocks.some((b) => /var\(--cx-tail-color\)/.test(decl(b, 'color') || ''))) {
    addViolation(rule, anchor('apps/frontend/app/styles/chat/timeline.css'), 1, 'No ungated .cx-stream-word[data-tail] rule colors the newest words with var(--cx-tail-color), so the arrival gradient is gone.', restoreHint);
  }
  const tailStops = new Set(tailBlocks.flatMap((b) => (decl(b, '--cx-tail-color') || '').match(/--cx-arrive-[1-3]/g) || []));
  if (tailStops.size < 3) {
    addViolation(rule, anchor('apps/frontend/app/styles/chat/timeline.css'), 1, 'The .cx-stream-word[data-tail] steps no longer walk --cx-tail-color through --cx-arrive-1/2/3.', restoreHint);
  }
  requireKeyframes('cx-row-sharpen', 'apps/frontend/app/styles/chat/timeline.css', (s) => s.some((b) => /blur\(var\(--cx-arrival-blur\)\)/.test(decl(b, 'filter') || '')), 'starts from filter: blur(var(--cx-arrival-blur))');
  requireKeyframes('muteki-text-shimmer', 'packages/muteki-ui/src/styles.css', (s) => s.filter((b) => /background-position/.test(b.own)).length >= 2, 'sweeps background-position');

  const palette = blocks.find((b) => !b.parents.length && /\.cx-prose/.test(b.prelude) && /\[data-words\]/.test(b.prelude) && ['--cx-arrive-1', '--cx-arrive-2', '--cx-arrive-3'].every((v) => decl(b, v)));
  if (!palette) {
    addViolation(rule, anchor('apps/frontend/app/styles/chat/timeline.css'), 1, 'No top-level .cx-prose[data-words] rule defines --cx-arrive-1/2/3, so the arrival hue has no colors.', restoreHint);
  }

  const wiring = [
    ['apps/frontend/lib/rehypeStreamWords.ts', /className:\s*\[\s*["']cx-stream-word["']\s*\]/, 'rehypeStreamWords no longer wraps recent words in .cx-stream-word.'],
    ['apps/frontend/lib/rehypeStreamWords.ts', /\.dataTail\s*=/, 'rehypeStreamWords no longer marks the newest words with data-tail.'],
    ['apps/frontend/components/chat/markdown/ChatMarkdown.tsx', /\[\s*rehypeStreamWords\s*,\s*\{\s*tail:\s*true\s*\}\s*\]/, 'ChatMarkdown no longer enables the rehypeStreamWords tail gradient while streaming.'],
    ['apps/frontend/components/chat/markdown/ChatMarkdown.tsx', /\[[^\]]*\brehypeStreamWords\b[^\]]*\]/, 'ChatMarkdown no longer registers rehypeStreamWords in its streaming plugin list.'],
    ['apps/frontend/components/chat/markdown/ChatMarkdown.tsx', /data-words=\{/, 'ChatMarkdown no longer sets data-words on streaming prose.'],
    ['packages/muteki-ui/src/primitives/Feedback.tsx', /export function ShimmerText[\s\S]*?className=\{cn\(\s*["'][^"']*\bmuteki-text-shimmer\b/, 'ShimmerText no longer renders the .muteki-text-shimmer class.'],
  ];
  for (const [relFile, re, detail] of wiring) {
    const file = anchor(relFile);
    if (!fs.existsSync(file) || !re.test(fs.readFileSync(file, 'utf8'))) {
      addViolation(rule, file, 1, detail, restoreHint);
    }
  }

  const numericConst = (relFile, name) => {
    const file = anchor(relFile);
    const match = fs.existsSync(file) && new RegExp(`const ${name}\\s*=\\s*(\\d+)\\s*;`).exec(fs.readFileSync(file, 'utf8'));
    return { file, value: match ? Number(match[1]) : null };
  };
  const windowConst = numericConst('apps/frontend/lib/rehypeStreamWords.ts', 'STREAM_WORD_WINDOW');
  if (windowConst.value === null || windowConst.value < 48) {
    addViolation(rule, windowConst.file, 1, `STREAM_WORD_WINDOW is ${windowConst.value ?? 'missing'}; fewer than 48 recent words drop .cx-stream-word mid-fade when catch-up reveals several words per frame.`, restoreHint);
  }
  const tailConst = numericConst('apps/frontend/lib/rehypeStreamWords.ts', 'STREAM_TAIL_WORDS');
  if (tailConst.value === null || tailConst.value < 3 || tailConst.value > 12) {
    addViolation(rule, tailConst.file, 1, `STREAM_TAIL_WORDS is ${tailConst.value ?? 'missing'}; the arrival gradient must cover the newest 3-12 words, not vanish or spread across whole lines.`, restoreHint);
  }
  const lingerConst = numericConst('apps/frontend/components/chat/markdown/ChatMarkdown.tsx', 'WORD_REVEAL_LINGER_MS');
  const fadeMs = Math.max(ownerMs['cx-word-fade'] || 0, ownerMs['cx-row-sharpen'] || 0);
  if (lingerConst.value === null || lingerConst.value < fadeMs) {
    addViolation(rule, lingerConst.file, 1, `WORD_REVEAL_LINGER_MS is ${lingerConst.value ?? 'missing'} but cx-word-fade runs ${fadeMs}ms, so the last words pop in when streaming ends.`, restoreHint);
  }
}
function checkVerifyPropHygiene() {
  const propFile = path.join(root, 'crates/server/src/bin/verify_props.rs');
  if (!fs.existsSync(propFile)) return;
  const src = fs.readFileSync(propFile, 'utf8');
  const lines = src.split(/\r?\n/);

  const justUnitRe = /run_prop\s*\(\s*"[^"]+"\s*,\s*Just\s*\(\s*\(\s*\)\s*\)/g;
  for (const m of src.matchAll(justUnitRe)) {
    const line = src.slice(0, m.index).split('\n').length;
    addViolation(
      'no-just-unit-proptest',
      propFile,
      line,
      'run_prop(..., Just(()), ...) repeats a single deterministic integration check 128 identical times, multiplying disk WAL writes and FSEvents.',
      'Use run_once(name, || { ... }) for deterministic single-input invariants.',
    );
  }

  let tempdirCount = 0;
  let secondTempdirLine = 0;
  lines.forEach((line, idx) => {
    if (/\btempfile::tempdir\s*\(/.test(line)) {
      tempdirCount += 1;
      if (tempdirCount === 2) secondTempdirLine = idx + 1;
    }
  });
  if (tempdirCount > 1) {
    addViolation(
      'no-per-case-tempdir-in-verify-props',
      propFile,
      secondTempdirLine,
      `Found ${tempdirCount} tempfile::tempdir() calls in verify_props.rs; creating per-case random $TMPDIR directories floods macOS fseventsd with thousands of unique paths per run.`,
      'Allocate a single process-wide prop_root = tempfile::tempdir() in main() and reuse fixed per-suite slots via reset_case_dir() (or Store::open(":memory:") for DB-only properties).',
    );
  }
}

checkNoPlaywright();
checkNoLucide();
checkGlyphsGenerated();
checkVerifyAntiCheating();
checkVerifyPropHygiene();
checkManifestAndSkill();
checkNoHeroUiOrLegacyUi();
checkShadowCardsUseRing();
checkStreamingMotionPreserved();

if (violations.length > 0) {
  console.error(`LINT RULES FAILED (${violations.length} violation${violations.length === 1 ? '' : 's'}):`);
  for (const v of violations) {
    console.error(`\n[${v.rule}] ${v.file}:${v.line}`);
    console.error(`  Problem: ${v.detail}`);
    console.error(`  Fix:     ${v.fix}`);
  }
  process.exit(1);
}

console.log('LINT_RULES_OK: no-new-comments, no-playwright, no-skipped-or-only-verify, no-long-bare-sleep-in-verify, no-just-unit-proptest, no-per-case-tempdir-in-verify-props, verify-manifest-valid, no-legacy-electron-commands, shadow-card-uses-ring, no-lucide, glyphs-generated-fresh, streaming-motion-preserved');
