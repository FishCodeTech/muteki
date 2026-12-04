export type QrEcLevel = "M" | "L";

export interface QrMatrix {
  version: number;
  ecLevel: QrEcLevel;
  size: number;
  mask: number;
  modules: boolean[][];
}

const ECC_CODEWORDS_PER_BLOCK: Record<QrEcLevel, readonly number[]> = {
  L: [7, 10, 15, 20, 26, 18, 20, 24, 30, 18, 20, 24, 26, 30, 22, 24, 28, 30, 28, 28],
  M: [10, 16, 26, 18, 24, 16, 18, 22, 22, 26, 30, 22, 22, 24, 24, 28, 28, 26, 26, 26],
};

const NUM_ERROR_CORRECTION_BLOCKS: Record<QrEcLevel, readonly number[]> = {
  L: [1, 1, 1, 1, 1, 2, 2, 2, 2, 4, 4, 4, 4, 4, 6, 6, 6, 6, 7, 8],
  M: [1, 1, 1, 2, 2, 4, 4, 4, 5, 5, 5, 8, 9, 9, 10, 10, 11, 13, 14, 16],
};

const EC_FORMAT_BITS: Record<QrEcLevel, number> = {
  L: 1,
  M: 0,
};

const MAX_VERSION = 20;

function rawModulesForVersion(version: number): number {
  let result = (16 * version + 128) * version + 64;
  if (version >= 2) {
    const numAlign = Math.floor(version / 7) + 2;
    result -= (25 * numAlign - 10) * numAlign - 55;
    if (version >= 7) result -= 36;
  }
  return result;
}

function dataCodewordsForVersion(version: number, ecLevel: QrEcLevel): number {
  const totalCodewords = Math.floor(rawModulesForVersion(version) / 8);
  const ecPerBlock = ECC_CODEWORDS_PER_BLOCK[ecLevel][version - 1];
  const numBlocks = NUM_ERROR_CORRECTION_BLOCKS[ecLevel][version - 1];
  return totalCodewords - ecPerBlock * numBlocks;
}

function alignmentPositions(version: number): number[] {
  if (version === 1) return [];
  const numAlign = Math.floor(version / 7) + 2;
  const step = Math.ceil((version * 4 + 4) / (numAlign * 2 - 2)) * 2;
  const result = [6];
  for (let pos = version * 4 + 10; result.length < numAlign; pos -= step) {
    result.splice(1, 0, pos);
  }
  return result;
}

function gfMultiply(x: number, y: number): number {
  let z = 0;
  for (let i = 7; i >= 0; i--) {
    z = (z << 1) ^ ((z >>> 7) * 0x11d);
    z ^= ((y >>> i) & 1) * x;
  }
  return z;
}

function rsGenerator(degree: number): Uint8Array {
  const result = new Uint8Array(degree);
  result[degree - 1] = 1;
  let root = 1;
  for (let i = 0; i < degree; i++) {
    for (let j = 0; j < degree; j++) {
      result[j] = gfMultiply(result[j], root);
      if (j + 1 < degree) result[j] ^= result[j + 1];
    }
    root = gfMultiply(root, 0x02);
  }
  return result;
}

function rsRemainder(data: Uint8Array, divisor: Uint8Array): Uint8Array {
  const result = new Uint8Array(divisor.length);
  for (let i = 0; i < data.length; i++) {
    const factor = data[i] ^ result[0];
    result.copyWithin(0, 1);
    result[result.length - 1] = 0;
    for (let j = 0; j < divisor.length; j++) {
      result[j] ^= gfMultiply(divisor[j], factor);
    }
  }
  return result;
}

function pushBits(bits: number[], value: number, count: number): void {
  for (let i = count - 1; i >= 0; i--) {
    bits.push((value >>> i) & 1);
  }
}

function encodeDataBytes(payload: Uint8Array, version: number, ecLevel: QrEcLevel): Uint8Array {
  const dataCapacity = dataCodewordsForVersion(version, ecLevel);
  const bitCapacity = dataCapacity * 8;
  const countBits = version <= 9 ? 8 : 16;
  const bits: number[] = [];
  pushBits(bits, 0b0100, 4);
  pushBits(bits, payload.length, countBits);
  for (let i = 0; i < payload.length; i++) {
    pushBits(bits, payload[i], 8);
  }
  const terminatorLen = Math.min(4, bitCapacity - bits.length);
  pushBits(bits, 0, terminatorLen);
  while (bits.length % 8 !== 0) bits.push(0);
  const codewords = new Uint8Array(dataCapacity);
  let byteIndex = 0;
  for (let i = 0; i < bits.length; i += 8) {
    let value = 0;
    for (let j = 0; j < 8; j++) value = (value << 1) | bits[i + j];
    codewords[byteIndex++] = value;
  }
  for (let pad = 0xec; byteIndex < dataCapacity; pad ^= 0xec ^ 0x11) {
    codewords[byteIndex++] = pad;
  }
  return codewords;
}

function interleaveCodewords(data: Uint8Array, version: number, ecLevel: QrEcLevel): Uint8Array {
  const totalCodewords = Math.floor(rawModulesForVersion(version) / 8);
  const ecPerBlock = ECC_CODEWORDS_PER_BLOCK[ecLevel][version - 1];
  const numBlocks = NUM_ERROR_CORRECTION_BLOCKS[ecLevel][version - 1];
  const numShortBlocks = numBlocks - (totalCodewords % numBlocks);
  const shortBlockLen = Math.floor(totalCodewords / numBlocks);
  const shortDataLen = shortBlockLen - ecPerBlock;
  const generator = rsGenerator(ecPerBlock);
  const dataBlocks: Uint8Array[] = [];
  const eccBlocks: Uint8Array[] = [];
  let offset = 0;
  for (let i = 0; i < numBlocks; i++) {
    const blockDataLen = shortDataLen + (i < numShortBlocks ? 0 : 1);
    const block = data.subarray(offset, offset + blockDataLen);
    offset += blockDataLen;
    dataBlocks.push(block);
    eccBlocks.push(rsRemainder(block, generator));
  }
  const out = new Uint8Array(totalCodewords);
  let write = 0;
  const maxDataLen = shortDataLen + (numShortBlocks < numBlocks ? 1 : 0);
  for (let i = 0; i < maxDataLen; i++) {
    for (let b = 0; b < numBlocks; b++) {
      if (i < dataBlocks[b].length) out[write++] = dataBlocks[b][i];
    }
  }
  for (let i = 0; i < ecPerBlock; i++) {
    for (let b = 0; b < numBlocks; b++) {
      out[write++] = eccBlocks[b][i];
    }
  }
  return out;
}

function createGrid(size: number): boolean[][] {
  return Array.from({ length: size }, () => Array<boolean>(size).fill(false));
}

function drawFunctionPatterns(version: number, modules: boolean[][], isFunction: boolean[][]): void {
  const size = modules.length;
  const setFn = (r: number, c: number, dark: boolean) => {
    modules[r][c] = dark;
    isFunction[r][c] = true;
  };
  for (let i = 0; i < size; i++) {
    setFn(6, i, i % 2 === 0);
    setFn(i, 6, i % 2 === 0);
  }
  const drawFinder = (cr: number, cc: number) => {
    for (let dr = -4; dr <= 4; dr++) {
      for (let dc = -4; dc <= 4; dc++) {
        const r = cr + dr;
        const c = cc + dc;
        if (r < 0 || r >= size || c < 0 || c >= size) continue;
        const dist = Math.max(Math.abs(dr), Math.abs(dc));
        setFn(r, c, dist !== 2 && dist !== 4);
      }
    }
  };
  drawFinder(3, 3);
  drawFinder(3, size - 4);
  drawFinder(size - 4, 3);
  const align = alignmentPositions(version);
  for (let i = 0; i < align.length; i++) {
    for (let j = 0; j < align.length; j++) {
      const isCorner = (i === 0 && j === 0)
        || (i === 0 && j === align.length - 1)
        || (i === align.length - 1 && j === 0);
      if (isCorner) continue;
      for (let dr = -2; dr <= 2; dr++) {
        for (let dc = -2; dc <= 2; dc++) {
          const dist = Math.max(Math.abs(dr), Math.abs(dc));
          setFn(align[i] + dr, align[j] + dc, dist !== 1);
        }
      }
    }
  }
  drawFormatBits(modules, isFunction, "M", 0);
  if (version >= 7) {
    let rem = version;
    for (let i = 0; i < 12; i++) rem = (rem << 1) ^ ((rem >>> 11) * 0x1f25);
    const bits = (version << 12) | rem;
    for (let i = 0; i < 18; i++) {
      const dark = ((bits >>> i) & 1) !== 0;
      const a = size - 11 + (i % 3);
      const b = Math.floor(i / 3);
      setFn(b, a, dark);
      setFn(a, b, dark);
    }
  }
}

function drawFormatBits(modules: boolean[][], isFunction: boolean[][], ecLevel: QrEcLevel, mask: number): void {
  const size = modules.length;
  const data = (EC_FORMAT_BITS[ecLevel] << 3) | mask;
  let rem = data;
  for (let i = 0; i < 10; i++) rem = (rem << 1) ^ ((rem >>> 9) * 0x537);
  const bits = ((data << 10) | rem) ^ 0x5412;
  const setFn = (r: number, c: number, dark: boolean) => {
    modules[r][c] = dark;
    isFunction[r][c] = true;
  };
  for (let i = 0; i <= 5; i++) setFn(i, 8, ((bits >>> i) & 1) !== 0);
  setFn(7, 8, ((bits >>> 6) & 1) !== 0);
  setFn(8, 8, ((bits >>> 7) & 1) !== 0);
  setFn(8, 7, ((bits >>> 8) & 1) !== 0);
  for (let i = 9; i < 15; i++) setFn(8, 14 - i, ((bits >>> i) & 1) !== 0);
  for (let i = 0; i < 8; i++) setFn(8, size - 1 - i, ((bits >>> i) & 1) !== 0);
  for (let i = 8; i < 15; i++) setFn(size - 15 + i, 8, ((bits >>> i) & 1) !== 0);
  setFn(size - 8, 8, true);
}

function drawCodewords(modules: boolean[][], isFunction: boolean[][], codewords: Uint8Array): void {
  const size = modules.length;
  let bitIndex = 0;
  const totalBits = codewords.length * 8;
  for (let right = size - 1; right >= 1; right -= 2) {
    if (right === 6) right = 5;
    const upward = ((right + 1) & 2) === 0;
    for (let vert = 0; vert < size; vert++) {
      const r = upward ? size - 1 - vert : vert;
      for (let j = 0; j < 2; j++) {
        const c = right - j;
        if (isFunction[r][c]) continue;
        let dark = false;
        if (bitIndex < totalBits) {
          dark = ((codewords[bitIndex >>> 3] >>> (7 - (bitIndex & 7))) & 1) !== 0;
          bitIndex++;
        }
        modules[r][c] = dark;
      }
    }
  }
}

function shouldInvertMask(mask: number, r: number, c: number): boolean {
  switch (mask) {
    case 0: return (r + c) % 2 === 0;
    case 1: return r % 2 === 0;
    case 2: return c % 3 === 0;
    case 3: return (r + c) % 3 === 0;
    case 4: return (Math.floor(r / 2) + Math.floor(c / 3)) % 2 === 0;
    case 5: return ((r * c) % 2) + ((r * c) % 3) === 0;
    case 6: return (((r * c) % 2) + ((r * c) % 3)) % 2 === 0;
    case 7: return (((r + c) % 2) + ((r * c) % 3)) % 2 === 0;
    default: return false;
  }
}

function applyMask(modules: boolean[][], isFunction: boolean[][], mask: number): void {
  const size = modules.length;
  for (let r = 0; r < size; r++) {
    for (let c = 0; c < size; c++) {
      if (!isFunction[r][c] && shouldInvertMask(mask, r, c)) {
        modules[r][c] = !modules[r][c];
      }
    }
  }
}

function finderPenaltyCountPatterns(runHistory: number[]): number {
  const n = runHistory[1];
  const core = n > 0
    && runHistory[2] === n
    && runHistory[3] === n * 3
    && runHistory[4] === n
    && runHistory[5] === n;
  return (core && runHistory[0] >= n * 4 && runHistory[6] >= n ? 1 : 0)
    + (core && runHistory[6] >= n * 4 && runHistory[0] >= n ? 1 : 0);
}

function finderPenaltyAddHistory(currentRunLength: number, runHistory: number[], size: number): void {
  if (runHistory[0] === 0) currentRunLength += size;
  runHistory.pop();
  runHistory.unshift(currentRunLength);
}

function penaltyScore(modules: boolean[][]): number {
  const size = modules.length;
  let result = 0;
  for (let r = 0; r < size; r++) {
    let runColor = false;
    let runX = 0;
    const runHistory = [0, 0, 0, 0, 0, 0, 0];
    for (let c = 0; c < size; c++) {
      if (modules[r][c] === runColor) {
        runX++;
        if (runX === 5) result += 3;
        else if (runX > 5) result += 1;
      } else {
        finderPenaltyAddHistory(runX, runHistory, size);
        if (!runColor) result += finderPenaltyCountPatterns(runHistory) * 40;
        runColor = modules[r][c];
        runX = 1;
      }
    }
    if (runColor) {
      finderPenaltyAddHistory(runX, runHistory, size);
      runX = 0;
    }
    finderPenaltyAddHistory(runX + size, runHistory, size);
    result += finderPenaltyCountPatterns(runHistory) * 40;
  }
  for (let c = 0; c < size; c++) {
    let runColor = false;
    let runY = 0;
    const runHistory = [0, 0, 0, 0, 0, 0, 0];
    for (let r = 0; r < size; r++) {
      if (modules[r][c] === runColor) {
        runY++;
        if (runY === 5) result += 3;
        else if (runY > 5) result += 1;
      } else {
        finderPenaltyAddHistory(runY, runHistory, size);
        if (!runColor) result += finderPenaltyCountPatterns(runHistory) * 40;
        runColor = modules[r][c];
        runY = 1;
      }
    }
    if (runColor) {
      finderPenaltyAddHistory(runY, runHistory, size);
      runY = 0;
    }
    finderPenaltyAddHistory(runY + size, runHistory, size);
    result += finderPenaltyCountPatterns(runHistory) * 40;
  }
  for (let r = 0; r < size - 1; r++) {
    for (let c = 0; c < size - 1; c++) {
      const color = modules[r][c];
      if (color === modules[r][c + 1] && color === modules[r + 1][c] && color === modules[r + 1][c + 1]) {
        result += 3;
      }
    }
  }
  let dark = 0;
  for (let r = 0; r < size; r++) {
    for (let c = 0; c < size; c++) {
      if (modules[r][c]) dark++;
    }
  }
  const total = size * size;
  const k = Math.ceil(Math.abs(dark * 20 - total * 10) / total) - 1;
  result += Math.max(0, k) * 10;
  return result;
}

function selectVersionAndEc(byteLength: number, preferredEc: QrEcLevel): { version: number; ecLevel: QrEcLevel } {
  const levels: QrEcLevel[] = preferredEc === "M" ? ["M", "L"] : ["L"];
  for (const ecLevel of levels) {
    for (let version = 1; version <= MAX_VERSION; version++) {
      const countBits = version <= 9 ? 8 : 16;
      const neededBits = 4 + countBits + byteLength * 8;
      if (neededBits <= dataCodewordsForVersion(version, ecLevel) * 8) {
        return { version, ecLevel };
      }
    }
  }
  throw new Error(`qr.payload_too_long: ${byteLength} bytes exceeds QR v${MAX_VERSION} capacity`);
}

export function encodeQrMatrix(text: string, preferredEc: QrEcLevel = "M"): QrMatrix {
  const payload = new TextEncoder().encode(text);
  const { version, ecLevel } = selectVersionAndEc(payload.length, preferredEc);
  const size = 17 + 4 * version;
  const data = encodeDataBytes(payload, version, ecLevel);
  const codewords = interleaveCodewords(data, version, ecLevel);
  const modules = createGrid(size);
  const isFunction = createGrid(size);
  drawFunctionPatterns(version, modules, isFunction);
  drawCodewords(modules, isFunction, codewords);
  let bestMask = 0;
  let bestPenalty = Number.POSITIVE_INFINITY;
  for (let mask = 0; mask < 8; mask++) {
    applyMask(modules, isFunction, mask);
    drawFormatBits(modules, isFunction, ecLevel, mask);
    const penalty = penaltyScore(modules);
    if (penalty < bestPenalty) {
      bestPenalty = penalty;
      bestMask = mask;
    }
    applyMask(modules, isFunction, mask);
  }
  applyMask(modules, isFunction, bestMask);
  drawFormatBits(modules, isFunction, ecLevel, bestMask);
  return { version, ecLevel, size, mask: bestMask, modules };
}

export function qrMatrixToSvgPath(modules: boolean[][], quietZone = 4): string {
  const parts: string[] = [];
  for (let r = 0; r < modules.length; r++) {
    const row = modules[r];
    let c = 0;
    while (c < row.length) {
      if (!row[c]) {
        c++;
        continue;
      }
      const start = c;
      while (c < row.length && row[c]) c++;
      const width = c - start;
      parts.push(`M${start + quietZone},${r + quietZone}h${width}v1h-${width}z`);
    }
  }
  return parts.join("");
}
